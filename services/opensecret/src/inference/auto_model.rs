//! Auto model policy.
//!
//! An Auto selector names a product tier, not a model. The router resolves the
//! tier's preferred model exactly as before, but when every provider route of
//! that model is unavailable it may choose another approved model from the same
//! tier before any model-dependent preparation happens. Explicit model requests
//! never enter this policy.
//!
//! The stage is pure: it consumes one coherent availability snapshot supplied by
//! the caller, never contacts a provider, and never claims a health gate. The
//! chosen model is still subject to the same-model provider planner, the
//! first-send probe claim, and plan access checks downstream.

use super::ModelSelectionMode;
use crate::inference::health::MIN_CAPACITY_COOLDOWN;
use crate::inference_planning::ConfiguredProviders;
use crate::model_config::{
    model_capabilities, model_context_window, ModelAliasTargets, ModelPlan,
    DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, DEEPSEEK_V4_1_FLASH_MODEL_ID, GEMMA4_31B_MODEL_ID,
    GLM_5_3_FLASH_MODEL_ID, KIMI_K3_1_PRO_MODEL_ID, LLAMA3_3_70B_MODEL_ID,
};
use crate::web::responses::context_builder::model_uses_kimi_tool_call_ids;
use std::cell::OnceCell;
use std::time::Duration;

pub(crate) const AUTO_MODEL_POLICY_VERSION: &str = "auto-model-v8";

// Alternates are product policy and are tried in order only after every earlier
// candidate is unavailable or incompatible. The tier's preferred model is the
// alias target from `ModelAliasTargets::for_plan`, so healthy requests keep
// today's model. Free Powerful still resolves to the paid flagship and is
// denied by the plan check, while Free Quick, Utility, and Vision resolve to
// DeepSeek V4.1 Flash 1214 (dedicated Maple) and fall back to stock DeepSeek
// V4.1 Flash 1017 (shared Tinfoil, also Free) when dedicated capacity is
// unavailable.
const PAID_QUICK_ALTERNATES: &[&str] = &[DEEPSEEK_V4_1_FLASH_MODEL_ID, GLM_5_3_FLASH_MODEL_ID];
const FREE_QUICK_ALTERNATES: &[&str] = &[DEEPSEEK_V4_1_FLASH_MODEL_ID];
/// Ordered paid `auto:quick` compatibility targets when a caller explicitly
/// requests thinking off (`reasoning_effort: "none"`), e.g. shipped Maple Work
/// title/summary calls with small `max_tokens` caps that a sticky
/// mandatory-reasoning alternate (GLM-5.3 Flash) would truncate inside
/// `<think>`. Tries dedicated 1214 first, then falls back to 1017 while
/// preserving `ThinkingOffCompatibility` so ordinary Quick sticky route memory
/// is never overwritten.
pub(crate) const PAID_QUICK_THINKING_OFF_MODEL_IDS: &[&str] = &[
    DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
    DEEPSEEK_V4_1_FLASH_MODEL_ID,
];
// K3.1 Pro replaces the retired K3 only as Powerful's existing fallback.
const PAID_POWERFUL_ALTERNATES: &[&str] = &[KIMI_K3_1_PRO_MODEL_ID];
// Paid Utility prefers DeepSeek V4.1 Flash 1214 (thinking-off capable) and
// falls back only to models that genuinely honor thinking-off / non-thinking
// output so tight title and summary caps never truncate inside `<think>`.
const PAID_UTILITY_ALTERNATES: &[&str] = &[
    DEEPSEEK_V4_1_FLASH_MODEL_ID,
    GEMMA4_31B_MODEL_ID,
    LLAMA3_3_70B_MODEL_ID,
];
const FREE_UTILITY_ALTERNATES: &[&str] = &[DEEPSEEK_V4_1_FLASH_MODEL_ID];
// Paid Vision prefers DeepSeek V4.1 Flash 1214 (native DeepSeek-ViT) and falls
// back to other vision-capable models when dedicated capacity is unavailable.
const PAID_VISION_ALTERNATES: &[&str] = &[
    GEMMA4_31B_MODEL_ID,
    GLM_5_3_FLASH_MODEL_ID,
    DEEPSEEK_V4_1_FLASH_MODEL_ID,
];
const FREE_VISION_ALTERNATES: &[&str] = &[DEEPSEEK_V4_1_FLASH_MODEL_ID];
const FREE_POWERFUL_ALTERNATES: &[&str] = &[];

/// Ordered candidate models for an Auto tier and plan: the alias target first,
/// then the tier's approved alternates. `None` for explicit selections.
pub(crate) fn auto_model_candidates(
    mode: ModelSelectionMode,
    plan: ModelPlan,
) -> Option<Vec<&'static str>> {
    let selector = mode.alias()?;
    let preferred = ModelAliasTargets::for_plan(plan).resolve(selector);
    let alternates = match (mode, plan) {
        (ModelSelectionMode::AutoQuick, ModelPlan::Paid) => PAID_QUICK_ALTERNATES,
        (ModelSelectionMode::AutoQuick, ModelPlan::Free) => FREE_QUICK_ALTERNATES,
        (ModelSelectionMode::AutoPowerful, ModelPlan::Paid) => PAID_POWERFUL_ALTERNATES,
        (ModelSelectionMode::AutoPowerful, ModelPlan::Free) => FREE_POWERFUL_ALTERNATES,
        (ModelSelectionMode::AutoUtility, ModelPlan::Paid) => PAID_UTILITY_ALTERNATES,
        (ModelSelectionMode::AutoUtility, ModelPlan::Free) => FREE_UTILITY_ALTERNATES,
        (ModelSelectionMode::AutoVision, ModelPlan::Paid) => PAID_VISION_ALTERNATES,
        (ModelSelectionMode::AutoVision, ModelPlan::Free) => FREE_VISION_ALTERNATES,
        (ModelSelectionMode::Explicit, _) => return None,
    };
    let mut candidates = Vec::with_capacity(1 + alternates.len());
    candidates.push(preferred);
    candidates.extend(alternates.iter().copied().filter(|c| *c != preferred));
    Some(candidates)
}

/// Allowlisted reason for the chosen Auto model. Safe to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoModelReason {
    /// The tier's preferred model was eligible.
    Primary,
    /// The account's remembered alternate remained healthy and eligible.
    RetainedHealthyChoice,
    /// Every earlier candidate was unavailable or incompatible.
    HealthFallback,
    /// Paid Quick routed an explicit thinking-off (`reasoning_effort: "none"`)
    /// request to a model that can disable reasoning.
    ThinkingOffCompatibility,
}

impl AutoModelReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::RetainedHealthyChoice => "retained_healthy_choice",
            Self::HealthFallback => "health_fallback",
            Self::ThinkingOffCompatibility => "thinking_off_compatibility",
        }
    }
}

/// Allowlisted reason a candidate was skipped. Safe to log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoCandidateRejection {
    PlanDenied,
    /// No provider route or no catalog entry exists for the candidate.
    NotConfigured,
    Unavailable {
        retry_after: Duration,
    },
    IncompatibleVision,
    IncompatibleContext {
        required: usize,
        available: usize,
    },
    /// An earlier attempt of this same request could not build its context
    /// on the candidate, so it is excluded from the bounded second decision.
    ContextOverflow,
    IncompatibleToolHistory,
}

/// A candidate an earlier attempt of the same request already chose and must
/// not return to. The cause is carried so the bounded second decision reports
/// the right rejection and, for a lost route, the typed capacity result's own
/// recovery hint rather than a configuration error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExcludedAutoCandidate {
    pub(crate) model_id: String,
    pub(crate) rejection: AutoCandidateRejection,
}

impl ExcludedAutoCandidate {
    /// The candidate's context could not hold this request.
    pub(crate) fn context_overflow(model_id: impl Into<String>) -> Self {
        Self {
            model_id: model_id.into(),
            rejection: AutoCandidateRejection::ContextOverflow,
        }
    }

    /// Every route of the candidate became unavailable after the first
    /// decision's snapshot, at route preparation or at the first-send claim.
    /// `retry_after` is the capacity result's hint; an absent hint falls back
    /// to the minimum capacity cooldown.
    pub(crate) fn unavailable(model_id: impl Into<String>, retry_after: Option<Duration>) -> Self {
        Self {
            model_id: model_id.into(),
            rejection: AutoCandidateRejection::Unavailable {
                retry_after: retry_after.unwrap_or(MIN_CAPACITY_COOLDOWN),
            },
        }
    }
}

/// Route availability for one public model under the shared route and capacity gates,
/// taken from the same health snapshot as every other candidate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModelAvailability {
    Available(ConfiguredProviders),
    Unavailable { retry_after: Duration },
    NotConfigured,
}

/// Tokens the request needs from a model. Only consulted when a candidate has
/// a smaller context window than the preferred model.
pub(crate) enum PromptTokenEstimate<'a> {
    Known(usize),
    /// `upper_bound` is a cheap bound that is never below the exact count (for
    /// byte-level BPE, text bytes bound tokens). `exact` runs at most once and
    /// only when the bound alone cannot admit the candidate.
    Bounded {
        upper_bound: usize,
        exact: &'a dyn Fn() -> usize,
    },
}

/// Request properties that an alternate must satisfy. The preferred model is
/// never rejected by these checks: it keeps today's behavior and error paths.
pub(crate) struct AutoModelRequirements<'a> {
    /// The main model receives raw images (Chat Completions). Responses
    /// describes images with a separate helper and sets this to false.
    pub(crate) vision: bool,
    /// False when the request carries assistant tool-call history whose ids
    /// are not in the form Kimi models require.
    pub(crate) kimi_tool_history_compatible: bool,
    /// True when the caller explicitly requested thinking off
    /// (`reasoning_effort: "none"`).
    pub(crate) thinking_off: bool,
    pub(crate) prompt_tokens: PromptTokenEstimate<'a>,
}

pub(crate) struct AutoModelSelectionInput<'a> {
    pub(crate) mode: ModelSelectionMode,
    pub(crate) plan: ModelPlan,
    /// The account's remembered model for this selector, if any.
    pub(crate) sticky_model_id: Option<&'a str>,
    /// A candidate an earlier attempt of this request already chose and lost.
    pub(crate) excluded: Option<&'a ExcludedAutoCandidate>,
    pub(crate) requirements: AutoModelRequirements<'a>,
    pub(crate) availability: &'a dyn Fn(&str) -> ModelAvailability,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AutoModelDecision {
    pub(crate) selector: &'static str,
    pub(crate) preferred_model_id: &'static str,
    pub(crate) chosen_model_id: &'static str,
    pub(crate) reason: AutoModelReason,
    pub(crate) rejected: Vec<(&'static str, AutoCandidateRejection)>,
    pub(crate) policy_version: &'static str,
}

impl AutoModelDecision {
    pub(crate) fn changed_model(&self) -> bool {
        self.chosen_model_id != self.preferred_model_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AutoModelError {
    /// The selector is not an Auto alias; callers must not reach this stage.
    NotAuto,
    /// The plan does not include the tier's preferred model. Reported with
    /// the existing plan error so an alias never becomes an access grant.
    PreferredModelDenied,
    /// The tier's preferred model has no provider route at all. This is a
    /// configuration error that alternates must not mask.
    PreferredModelNotConfigured,
    /// No candidate is eligible. `retry_after` is present only when at least
    /// one candidate was rejected for health; otherwise the tier is
    /// misconfigured or incompatible and waiting will not help.
    NoEligibleCandidate {
        selector: &'static str,
        preferred_model_id: &'static str,
        retry_after: Option<Duration>,
        rejected: Vec<(&'static str, AutoCandidateRejection)>,
    },
}

pub(crate) fn select_auto_model(
    input: AutoModelSelectionInput<'_>,
) -> Result<AutoModelDecision, AutoModelError> {
    let (Some(selector), Some(candidates)) = (
        input.mode.alias(),
        auto_model_candidates(input.mode, input.plan),
    ) else {
        return Err(AutoModelError::NotAuto);
    };
    let preferred = candidates[0];
    if !input.plan.allows_model(preferred) {
        return Err(AutoModelError::PreferredModelDenied);
    }
    if (input.availability)(preferred) == ModelAvailability::NotConfigured {
        return Err(AutoModelError::PreferredModelNotConfigured);
    }

    // Order encodes the reason: a remembered alternate keeps its warmed route
    // while healthy, then the preferred model, then the remaining alternates.
    let excluded_model = input.excluded.map(|excluded| excluded.model_id.as_str());
    if input.mode == ModelSelectionMode::AutoQuick
        && input.plan == ModelPlan::Paid
        && input.requirements.thinking_off
    {
        for &compat_model in PAID_QUICK_THINKING_OFF_MODEL_IDS {
            if Some(compat_model) != excluded_model
                && matches!(
                    (input.availability)(compat_model),
                    ModelAvailability::Available(_)
                )
            {
                return Ok(AutoModelDecision {
                    selector,
                    preferred_model_id: preferred,
                    chosen_model_id: compat_model,
                    reason: AutoModelReason::ThinkingOffCompatibility,
                    rejected: Vec::new(),
                    policy_version: AUTO_MODEL_POLICY_VERSION,
                });
            }
        }
    }
    let sticky = input
        .sticky_model_id
        .and_then(|sticky| candidates.iter().copied().find(|c| *c == sticky))
        .filter(|sticky| *sticky != preferred && Some(*sticky) != excluded_model);
    let ordered = sticky
        .map(|sticky| (sticky, AutoModelReason::RetainedHealthyChoice))
        .into_iter()
        .chain(std::iter::once((preferred, AutoModelReason::Primary)))
        .chain(
            candidates
                .iter()
                .copied()
                .filter(|c| *c != preferred && Some(*c) != sticky)
                .map(|c| (c, AutoModelReason::HealthFallback)),
        );

    let preferred_window = model_context_window(preferred);
    let exact_tokens = OnceCell::new();
    let mut rejected = Vec::new();
    let mut earliest_recovery: Option<Duration> = None;
    // A candidate excluded by an earlier attempt of this request is recorded
    // up front with its own cause, so the second decision explains why it
    // differs and a lost route keeps its capacity hint when nothing else
    // remains.
    if let Some(excluded) = input.excluded {
        if let Some(candidate) = candidates.iter().copied().find(|c| *c == excluded.model_id) {
            if let AutoCandidateRejection::Unavailable { retry_after } = excluded.rejection {
                earliest_recovery =
                    Some(earliest_recovery.map_or(retry_after, |current| current.min(retry_after)));
            }
            rejected.push((candidate, excluded.rejection));
        }
    }

    for (candidate, reason) in ordered {
        if Some(candidate) == excluded_model {
            continue;
        }
        match (input.availability)(candidate) {
            ModelAvailability::Available(_) => {}
            ModelAvailability::Unavailable { retry_after } => {
                earliest_recovery =
                    Some(earliest_recovery.map_or(retry_after, |current| current.min(retry_after)));
                rejected.push((
                    candidate,
                    AutoCandidateRejection::Unavailable { retry_after },
                ));
                continue;
            }
            ModelAvailability::NotConfigured => {
                rejected.push((candidate, AutoCandidateRejection::NotConfigured));
                continue;
            }
        }
        if candidate != preferred {
            if !input.plan.allows_model(candidate) {
                rejected.push((candidate, AutoCandidateRejection::PlanDenied));
                continue;
            }
            if let Some(rejection) = incompatible_alternate(
                candidate,
                preferred_window,
                &input.requirements,
                &exact_tokens,
            ) {
                rejected.push((candidate, rejection));
                continue;
            }
        }
        return Ok(AutoModelDecision {
            selector,
            preferred_model_id: preferred,
            chosen_model_id: candidate,
            reason,
            rejected,
            policy_version: AUTO_MODEL_POLICY_VERSION,
        });
    }

    Err(AutoModelError::NoEligibleCandidate {
        selector,
        preferred_model_id: preferred,
        retry_after: earliest_recovery,
        rejected,
    })
}

fn incompatible_alternate(
    candidate: &'static str,
    preferred_window: usize,
    requirements: &AutoModelRequirements<'_>,
    exact_tokens: &OnceCell<usize>,
) -> Option<AutoCandidateRejection> {
    // A candidate without a catalog entry has no verified capabilities.
    let Some(capabilities) = model_capabilities(candidate) else {
        return Some(AutoCandidateRejection::NotConfigured);
    };
    if requirements.vision && !capabilities.vision {
        return Some(AutoCandidateRejection::IncompatibleVision);
    }
    if model_uses_kimi_tool_call_ids(candidate) && !requirements.kimi_tool_history_compatible {
        return Some(AutoCandidateRejection::IncompatibleToolHistory);
    }

    // A window at least as large as the preferred model's fits whatever the
    // preferred model would accept; the existing context checks still apply.
    let candidate_window = model_context_window(candidate);
    if candidate_window < preferred_window {
        let required = match requirements.prompt_tokens {
            PromptTokenEstimate::Known(tokens) => tokens,
            PromptTokenEstimate::Bounded { upper_bound, exact } => {
                if upper_bound < candidate_window {
                    return None;
                }
                *exact_tokens.get_or_init(exact)
            }
        };
        if required >= candidate_window {
            return Some(AutoCandidateRejection::IncompatibleContext {
                required,
                available: candidate_window,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model_config::{
        enabled_api_completion_model_ids, enabled_routable_completion_model_ids,
        AUTO_POWERFUL_MODEL_ID, AUTO_QUICK_MODEL_ID, AUTO_UTILITY_MODEL_ID, AUTO_VISION_MODEL_ID,
        DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, DEEPSEEK_V4_1_FLASH_MODEL_ID, GEMMA4_31B_MODEL_ID,
        GLM_5_3_FLASH_MODEL_ID, GLM_5_3_MODEL_ID, LLAMA3_3_70B_MODEL_ID, QUICK_MODEL_ID,
    };
    use crate::provider_registry::{ProviderId, PROVIDER_REGISTRY};
    use std::collections::HashMap;

    fn requirements() -> AutoModelRequirements<'static> {
        AutoModelRequirements {
            vision: false,
            kimi_tool_history_compatible: true,
            thinking_off: false,
            prompt_tokens: PromptTokenEstimate::Known(1_000),
        }
    }

    fn available() -> ModelAvailability {
        ModelAvailability::Available(ConfiguredProviders::none().with_provider(ProviderId::Tinfoil))
    }

    fn unavailable(seconds: u64) -> ModelAvailability {
        ModelAvailability::Unavailable {
            retry_after: Duration::from_secs(seconds),
        }
    }

    fn availability(
        entries: &[(&'static str, ModelAvailability)],
    ) -> HashMap<&'static str, ModelAvailability> {
        entries.iter().copied().collect()
    }

    fn select(
        mode: ModelSelectionMode,
        plan: ModelPlan,
        sticky: Option<&str>,
        requirements: AutoModelRequirements<'_>,
        table: &HashMap<&'static str, ModelAvailability>,
    ) -> Result<AutoModelDecision, AutoModelError> {
        select_excluding(mode, plan, sticky, None, requirements, table)
    }

    fn select_excluding(
        mode: ModelSelectionMode,
        plan: ModelPlan,
        sticky: Option<&str>,
        excluded: Option<&ExcludedAutoCandidate>,
        requirements: AutoModelRequirements<'_>,
        table: &HashMap<&'static str, ModelAvailability>,
    ) -> Result<AutoModelDecision, AutoModelError> {
        let lookup = |model: &str| {
            table
                .get(model)
                .copied()
                .unwrap_or(ModelAvailability::NotConfigured)
        };
        select_auto_model(AutoModelSelectionInput {
            mode,
            plan,
            sticky_model_id: sticky,
            excluded,
            requirements,
            availability: &lookup,
        })
    }

    #[test]
    fn candidate_tables_start_with_the_alias_target_and_stay_in_plan() {
        for plan in [ModelPlan::Free, ModelPlan::Paid] {
            let targets = ModelAliasTargets::for_plan(plan);
            for (mode, selector) in [
                (ModelSelectionMode::AutoQuick, AUTO_QUICK_MODEL_ID),
                (ModelSelectionMode::AutoPowerful, AUTO_POWERFUL_MODEL_ID),
                (ModelSelectionMode::AutoUtility, AUTO_UTILITY_MODEL_ID),
                (ModelSelectionMode::AutoVision, AUTO_VISION_MODEL_ID),
            ] {
                let candidates = auto_model_candidates(mode, plan).expect("auto tier");
                assert_eq!(
                    candidates[0],
                    targets.resolve(selector),
                    "{plan:?} {selector}"
                );
                let unique = candidates.iter().collect::<std::collections::BTreeSet<_>>();
                assert_eq!(unique.len(), candidates.len(), "duplicate candidate");
                assert!(
                    enabled_api_completion_model_ids().any(|id| id == candidates[0]),
                    "preferred candidate {} must be a listed API completion model",
                    candidates[0]
                );
                for candidate in &candidates {
                    assert!(
                        enabled_routable_completion_model_ids().any(|id| id == *candidate),
                        "{candidate} is not an enabled routable completion model"
                    );
                    assert!(
                        PROVIDER_REGISTRY.completion_model(candidate).is_some(),
                        "{candidate} has no provider routes"
                    );
                    assert!(
                        model_capabilities(candidate)
                            .expect("catalog entry")
                            .tool_use,
                        "{candidate} must support tool use"
                    );
                    // Alternates never widen access beyond the alias target.
                    assert_eq!(
                        plan.allows_model(candidate),
                        plan.allows_model(candidates[0]),
                        "{plan:?} {candidate}"
                    );
                }
            }
            assert_eq!(
                auto_model_candidates(ModelSelectionMode::Explicit, plan),
                None
            );
        }
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoQuick, ModelPlan::Paid),
            Some(vec![
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_MODEL_ID,
                GLM_5_3_FLASH_MODEL_ID,
            ])
        );
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoPowerful, ModelPlan::Paid),
            Some(vec![GLM_5_3_MODEL_ID, KIMI_K3_1_PRO_MODEL_ID])
        );
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoQuick, ModelPlan::Free),
            Some(vec![QUICK_MODEL_ID, DEEPSEEK_V4_1_FLASH_MODEL_ID])
        );
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoPowerful, ModelPlan::Free),
            Some(vec![GLM_5_3_MODEL_ID])
        );
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoUtility, ModelPlan::Paid),
            Some(vec![
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_MODEL_ID,
                GEMMA4_31B_MODEL_ID,
                LLAMA3_3_70B_MODEL_ID,
            ])
        );
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoUtility, ModelPlan::Free),
            Some(vec![
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_MODEL_ID,
            ])
        );
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoVision, ModelPlan::Paid),
            Some(vec![
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                GEMMA4_31B_MODEL_ID,
                GLM_5_3_FLASH_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_MODEL_ID,
            ])
        );
        assert_eq!(
            auto_model_candidates(ModelSelectionMode::AutoVision, ModelPlan::Free),
            Some(vec![
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_MODEL_ID,
            ])
        );
        assert_eq!(AUTO_MODEL_POLICY_VERSION, "auto-model-v8");
    }

    /// An uncensored checkpoint is only ever an explicit choice.
    #[test]
    fn uncensored_models_are_never_auto_candidates() {
        use crate::model_config::{
            DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID, DEEPSEEK_V4_1_FLASH_UNCENSORED_MODEL_ID,
            INKLING_2_SMALL_UNCENSORED_MODEL_ID,
        };
        for (requested, resolved) in [
            (
                DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
            ),
            (
                DEEPSEEK_V4_1_FLASH_UNCENSORED_MODEL_ID,
                DEEPSEEK_V4_1_FLASH_1214_UNCENSORED_MODEL_ID,
            ),
            (
                INKLING_2_SMALL_UNCENSORED_MODEL_ID,
                INKLING_2_SMALL_UNCENSORED_MODEL_ID,
            ),
        ] {
            for plan in [ModelPlan::Free, ModelPlan::Paid] {
                for mode in [
                    ModelSelectionMode::AutoQuick,
                    ModelSelectionMode::AutoPowerful,
                    ModelSelectionMode::AutoUtility,
                    ModelSelectionMode::AutoVision,
                ] {
                    let candidates = auto_model_candidates(mode, plan).expect("auto tier");
                    assert!(!candidates.contains(&requested), "{mode:?} {plan:?}");
                    assert!(!candidates.contains(&resolved), "{mode:?} {plan:?}");
                }
                assert_eq!(
                    ModelSelectionMode::from_requested_model(requested),
                    ModelSelectionMode::Explicit
                );
                assert_eq!(
                    ModelAliasTargets::for_plan(plan).resolve(requested),
                    resolved
                );
            }
        }
    }

    #[test]
    fn healthy_preferred_model_wins_without_consulting_alternates() {
        let table = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(30)),
            (GLM_5_3_FLASH_MODEL_ID, unavailable(60)),
        ]);
        let decision = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            None,
            requirements(),
            &table,
        )
        .expect("primary");

        assert_eq!(decision.selector, AUTO_QUICK_MODEL_ID);
        assert_eq!(
            decision.preferred_model_id,
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
        );
        assert_eq!(decision.chosen_model_id, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
        assert_eq!(decision.reason, AutoModelReason::Primary);
        assert!(!decision.changed_model());
        assert!(decision.rejected.is_empty());
        assert_eq!(decision.policy_version, AUTO_MODEL_POLICY_VERSION);
    }

    #[test]
    fn retired_k3_sticky_choice_keeps_powerful_on_healthy_glm() {
        let table = availability(&[
            (GLM_5_3_MODEL_ID, available()),
            (KIMI_K3_1_PRO_MODEL_ID, available()),
            ("kimi-k3", available()),
        ]);
        let decision = select(
            ModelSelectionMode::AutoPowerful,
            ModelPlan::Paid,
            Some("kimi-k3"),
            requirements(),
            &table,
        )
        .expect("retired sticky model must not replace the healthy primary");
        assert_eq!(decision.chosen_model_id, GLM_5_3_MODEL_ID);
        assert_eq!(decision.reason, AutoModelReason::Primary);
    }

    #[test]
    fn unavailable_preferred_model_falls_back_to_the_approved_alternate() {
        let primary_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(45)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, available()),
        ]);
        let decision = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            None,
            requirements(),
            &primary_down,
        )
        .expect("first fallback");
        assert_eq!(decision.chosen_model_id, DEEPSEEK_V4_1_FLASH_MODEL_ID);
        assert_eq!(decision.reason, AutoModelReason::HealthFallback);
        assert!(decision.changed_model());
        assert_eq!(
            decision.rejected,
            vec![(
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                AutoCandidateRejection::Unavailable {
                    retry_after: Duration::from_secs(45)
                }
            )]
        );

        let both_deepseek_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(45)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(35)),
            (GLM_5_3_FLASH_MODEL_ID, available()),
        ]);
        let decision = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            None,
            requirements(),
            &both_deepseek_down,
        )
        .expect("second fallback");

        assert_eq!(decision.chosen_model_id, GLM_5_3_FLASH_MODEL_ID);
        assert_eq!(decision.reason, AutoModelReason::HealthFallback);
        assert!(decision.changed_model());
        assert_eq!(
            decision.rejected,
            vec![
                (
                    DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                    AutoCandidateRejection::Unavailable {
                        retry_after: Duration::from_secs(45)
                    }
                ),
                (
                    DEEPSEEK_V4_1_FLASH_MODEL_ID,
                    AutoCandidateRejection::Unavailable {
                        retry_after: Duration::from_secs(35)
                    }
                ),
            ]
        );

        let powerful = availability(&[
            (GLM_5_3_MODEL_ID, unavailable(30)),
            (KIMI_K3_1_PRO_MODEL_ID, available()),
        ]);
        let decision = select(
            ModelSelectionMode::AutoPowerful,
            ModelPlan::Paid,
            None,
            requirements(),
            &powerful,
        )
        .expect("powerful fallback");
        assert_eq!(decision.chosen_model_id, KIMI_K3_1_PRO_MODEL_ID);
        assert_eq!(decision.reason, AutoModelReason::HealthFallback);
    }

    #[test]
    fn remembered_alternate_is_retained_while_healthy_and_ignored_otherwise() {
        let all_available = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, available()),
        ]);
        let decision = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            Some(GLM_5_3_FLASH_MODEL_ID),
            requirements(),
            &all_available,
        )
        .expect("retained");
        assert_eq!(decision.chosen_model_id, GLM_5_3_FLASH_MODEL_ID);
        assert_eq!(decision.reason, AutoModelReason::RetainedHealthyChoice);
        assert!(decision.rejected.is_empty());

        let alternate_open = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, unavailable(20)),
        ]);
        let decision = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            Some(GLM_5_3_FLASH_MODEL_ID),
            requirements(),
            &alternate_open,
        )
        .expect("primary after sticky opened");
        assert_eq!(decision.chosen_model_id, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
        assert_eq!(decision.reason, AutoModelReason::Primary);
        assert_eq!(decision.rejected.len(), 1);

        // A remembered model outside the tier (including retired "ergo") or
        // equal to the preferred model changes nothing.
        for sticky in [
            Some(KIMI_K3_1_PRO_MODEL_ID),
            Some("ergo"),
            Some(DEEPSEEK_V4_1_FLASH_1214_MODEL_ID),
            Some("unknown"),
        ] {
            let decision = select(
                ModelSelectionMode::AutoQuick,
                ModelPlan::Paid,
                sticky,
                requirements(),
                &all_available,
            )
            .expect("primary");
            assert_eq!(decision.chosen_model_id, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
            assert_eq!(decision.reason, AutoModelReason::Primary);
        }
    }

    #[test]
    fn glm_flash_fallback_preserves_vision_and_the_shared_one_million_token_window() {
        let table = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(30)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(30)),
            (GLM_5_3_FLASH_MODEL_ID, available()),
        ]);
        let flash_window = model_context_window(GLM_5_3_FLASH_MODEL_ID);
        assert_eq!(flash_window, 1_048_576);
        assert_eq!(
            flash_window,
            model_context_window(DEEPSEEK_V4_1_FLASH_1214_MODEL_ID)
        );

        let fits = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            None,
            AutoModelRequirements {
                vision: true,
                prompt_tokens: PromptTokenEstimate::Known(flash_window - 1),
                ..requirements()
            },
            &table,
        )
        .expect("fits the shared window");
        assert_eq!(fits.chosen_model_id, GLM_5_3_FLASH_MODEL_ID);
        assert_eq!(fits.reason, AutoModelReason::HealthFallback);
    }

    #[test]
    fn smaller_alternate_rejects_a_prompt_at_its_context_boundary() {
        // Exercise the generic guard with a smaller, synthetic alternate.
        let preferred_window = model_context_window(DEEPSEEK_V4_1_FLASH_MODEL_ID);
        let candidate_window = model_context_window(GLM_5_3_MODEL_ID);
        assert!(candidate_window < preferred_window);
        for tokens in [candidate_window - 1, candidate_window, candidate_window + 1] {
            let rejection = incompatible_alternate(
                GLM_5_3_MODEL_ID,
                preferred_window,
                &AutoModelRequirements {
                    prompt_tokens: PromptTokenEstimate::Known(tokens),
                    ..requirements()
                },
                &OnceCell::new(),
            );
            let expected = (tokens >= candidate_window).then_some(
                AutoCandidateRejection::IncompatibleContext {
                    required: tokens,
                    available: candidate_window,
                },
            );
            assert_eq!(rejection, expected);
        }
    }

    #[test]
    fn bounded_estimates_tokenize_only_when_the_cheap_bound_cannot_admit_a_candidate() {
        // Synthetic smaller-window pairing keeps the lazy exact-count contract
        // covered without changing the production Auto candidate lists.
        let preferred_window = model_context_window(DEEPSEEK_V4_1_FLASH_MODEL_ID);
        let candidate_window = model_context_window(GLM_5_3_MODEL_ID);
        let calls = std::cell::Cell::new(0usize);
        let exact = || {
            calls.set(calls.get() + 1);
            candidate_window - 1
        };
        let exact_tokens = OnceCell::new();

        // A byte bound below the window admits the alternate without counting.
        let rejection = incompatible_alternate(
            GLM_5_3_MODEL_ID,
            preferred_window,
            &AutoModelRequirements {
                vision: false,
                kimi_tool_history_compatible: true,
                thinking_off: false,
                prompt_tokens: PromptTokenEstimate::Bounded {
                    upper_bound: candidate_window - 1,
                    exact: &exact,
                },
            },
            &exact_tokens,
        );
        assert_eq!(rejection, None);
        assert_eq!(calls.get(), 0);

        // Repeated checks above the window share a single exact count.
        for _ in 0..2 {
            let rejection = incompatible_alternate(
                GLM_5_3_MODEL_ID,
                preferred_window,
                &AutoModelRequirements {
                    vision: false,
                    kimi_tool_history_compatible: true,
                    thinking_off: false,
                    prompt_tokens: PromptTokenEstimate::Bounded {
                        upper_bound: candidate_window * 3,
                        exact: &exact,
                    },
                },
                &exact_tokens,
            );
            assert_eq!(rejection, None);
            assert_eq!(calls.get(), 1);
        }

        // Kimi's window is larger than GLM 5.3's, so Powerful skips counting, and
        // an unavailable candidate is rejected before any compatibility work.
        calls.set(0);
        let lookup_available = |_: &str| available();
        select_auto_model(AutoModelSelectionInput {
            mode: ModelSelectionMode::AutoPowerful,
            plan: ModelPlan::Paid,
            sticky_model_id: Some(KIMI_K3_1_PRO_MODEL_ID),
            excluded: None,
            requirements: AutoModelRequirements {
                vision: false,
                kimi_tool_history_compatible: true,
                thinking_off: false,
                prompt_tokens: PromptTokenEstimate::Bounded {
                    upper_bound: usize::MAX,
                    exact: &exact,
                },
            },
            availability: &lookup_available,
        })
        .expect("powerful");
        let flash_open = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, unavailable(10)),
        ]);
        select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            Some(GLM_5_3_FLASH_MODEL_ID),
            AutoModelRequirements {
                vision: false,
                kimi_tool_history_compatible: true,
                thinking_off: false,
                prompt_tokens: PromptTokenEstimate::Bounded {
                    upper_bound: usize::MAX,
                    exact: &exact,
                },
            },
            &flash_open,
        )
        .expect("primary");
        assert_eq!(calls.get(), 0);
    }

    #[test]
    fn kimi_is_skipped_for_incompatible_tool_history_but_vision_is_never_lost() {
        let table = availability(&[
            (GLM_5_3_MODEL_ID, unavailable(30)),
            (KIMI_K3_1_PRO_MODEL_ID, available()),
        ]);
        let error = select(
            ModelSelectionMode::AutoPowerful,
            ModelPlan::Paid,
            None,
            AutoModelRequirements {
                kimi_tool_history_compatible: false,
                ..requirements()
            },
            &table,
        )
        .expect_err("kimi cannot take foreign tool-call ids");
        assert!(matches!(
            error,
            AutoModelError::NoEligibleCandidate { ref rejected, retry_after: Some(_), .. }
                if rejected.contains(&(KIMI_K3_1_PRO_MODEL_ID, AutoCandidateRejection::IncompatibleToolHistory))
        ));

        // GLM 5.3 has no vision; Kimi does, so images never make the
        // alternate less capable than the preferred model.
        let decision = select(
            ModelSelectionMode::AutoPowerful,
            ModelPlan::Paid,
            None,
            AutoModelRequirements {
                vision: true,
                ..requirements()
            },
            &table,
        )
        .expect("kimi accepts images");
        assert_eq!(decision.chosen_model_id, KIMI_K3_1_PRO_MODEL_ID);
        assert!(
            model_capabilities(KIMI_K3_1_PRO_MODEL_ID)
                .expect("kimi")
                .vision
        );
        assert!(!model_capabilities(GLM_5_3_MODEL_ID).expect("glm").vision);
        assert!(model_uses_kimi_tool_call_ids(KIMI_K3_1_PRO_MODEL_ID));
        assert!(!model_uses_kimi_tool_call_ids(GLM_5_3_FLASH_MODEL_ID));
        assert!(!model_uses_kimi_tool_call_ids(
            crate::model_config::DEEPSEEK_V4_1_FLASH_UNCENSORED_MODEL_ID
        ));
    }

    #[test]
    fn free_callers_stay_within_free_alternates_and_keep_paid_gates() {
        let primary_down_free_alt_up = availability(&[
            (QUICK_MODEL_ID, unavailable(30)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, available()),
            (GLM_5_3_MODEL_ID, available()),
        ]);
        let free_fallback = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Free,
            Some(GLM_5_3_FLASH_MODEL_ID),
            requirements(),
            &primary_down_free_alt_up,
        )
        .expect("free quick falls back to free 1017, never paid GLM Flash");
        assert_eq!(free_fallback.chosen_model_id, DEEPSEEK_V4_1_FLASH_MODEL_ID);
        assert_eq!(free_fallback.reason, AutoModelReason::HealthFallback);

        let both_free_down = availability(&[
            (QUICK_MODEL_ID, unavailable(30)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(25)),
            (GLM_5_3_FLASH_MODEL_ID, available()),
            (GLM_5_3_MODEL_ID, available()),
        ]);
        let error = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Free,
            Some(GLM_5_3_FLASH_MODEL_ID),
            requirements(),
            &both_free_down,
        )
        .expect_err("free quick has no paid alternate");
        assert!(matches!(
            error,
            AutoModelError::NoEligibleCandidate { preferred_model_id, ref rejected, .. }
                if preferred_model_id == QUICK_MODEL_ID && rejected.len() == 2
        ));

        assert_eq!(
            select(
                ModelSelectionMode::AutoPowerful,
                ModelPlan::Free,
                None,
                requirements(),
                &both_free_down,
            ),
            Err(AutoModelError::PreferredModelDenied)
        );
    }

    #[test]
    fn no_eligible_candidate_reports_recovery_only_for_health_rejections() {
        let table = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(90)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(60)),
            (GLM_5_3_FLASH_MODEL_ID, unavailable(40)),
        ]);
        let error = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            None,
            requirements(),
            &table,
        )
        .expect_err("all open");
        assert!(matches!(
            error,
            AutoModelError::NoEligibleCandidate { retry_after: Some(retry_after), .. }
                if retry_after == Duration::from_secs(40)
        ));

        // An unconfigured preferred model is a configuration error that no
        // alternate may mask; an unconfigured alternate is simply skipped.
        let unconfigured = availability(&[]);
        assert_eq!(
            select(
                ModelSelectionMode::AutoQuick,
                ModelPlan::Paid,
                None,
                requirements(),
                &unconfigured,
            ),
            Err(AutoModelError::PreferredModelNotConfigured)
        );
        let alternate_missing =
            availability(&[(DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(30))]);
        let error = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            None,
            requirements(),
            &alternate_missing,
        )
        .expect_err("alternates not configured");
        assert!(matches!(
            error,
            AutoModelError::NoEligibleCandidate { retry_after: Some(_), ref rejected, .. }
                if rejected.contains(&(DEEPSEEK_V4_1_FLASH_MODEL_ID, AutoCandidateRejection::NotConfigured))
                    && rejected.contains(&(GLM_5_3_FLASH_MODEL_ID, AutoCandidateRejection::NotConfigured))
        ));
    }

    #[test]
    fn an_alternate_that_overflowed_is_excluded_from_the_bounded_second_decision() {
        let all_available = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, available()),
        ]);
        // The remembered alternate wins the first decision...
        let first = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            Some(GLM_5_3_FLASH_MODEL_ID),
            requirements(),
            &all_available,
        )
        .expect("retained");
        assert_eq!(first.chosen_model_id, GLM_5_3_FLASH_MODEL_ID);

        // ...and the healthy preferred model wins once it is excluded, even
        // though the memory still names it.
        let overflowed = ExcludedAutoCandidate::context_overflow(GLM_5_3_FLASH_MODEL_ID);
        let second = select_excluding(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            Some(GLM_5_3_FLASH_MODEL_ID),
            Some(&overflowed),
            requirements(),
            &all_available,
        )
        .expect("preferred after overflow");
        assert_eq!(second.chosen_model_id, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
        assert_eq!(second.reason, AutoModelReason::Primary);
        assert_eq!(
            second.rejected,
            vec![(
                GLM_5_3_FLASH_MODEL_ID,
                AutoCandidateRejection::ContextOverflow
            )]
        );

        // With both DeepSeek candidates down, the exclusion leaves a health
        // condition with the earliest recovery hint.
        let deepseek_open = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(25)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(40)),
            (GLM_5_3_FLASH_MODEL_ID, available()),
        ]);
        let error = select_excluding(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            None,
            Some(&overflowed),
            requirements(),
            &deepseek_open,
        )
        .expect_err("nothing else eligible");
        assert!(matches!(
            error,
            AutoModelError::NoEligibleCandidate { retry_after: Some(retry_after), ref rejected, .. }
                if retry_after == Duration::from_secs(25)
                    && rejected.contains(&(GLM_5_3_FLASH_MODEL_ID, AutoCandidateRejection::ContextOverflow))
        ));
    }

    #[test]
    fn a_candidate_that_lost_its_routes_keeps_the_capacity_result_and_its_hint() {
        // Free Quick has 1214 -> 1017. When 1214 loses its route and 1017 is
        // also unavailable (or not configured), the bounded second decision
        // preserves the capacity contract and earliest hint.
        let free = availability(&[
            (QUICK_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(40)),
        ]);
        let lost =
            ExcludedAutoCandidate::unavailable(QUICK_MODEL_ID, Some(Duration::from_secs(20)));
        assert_eq!(
            select_excluding(
                ModelSelectionMode::AutoQuick,
                ModelPlan::Free,
                None,
                Some(&lost),
                requirements(),
                &free,
            ),
            Err(AutoModelError::NoEligibleCandidate {
                selector: AUTO_QUICK_MODEL_ID,
                preferred_model_id: QUICK_MODEL_ID,
                retry_after: Some(Duration::from_secs(20)),
                rejected: vec![
                    (
                        QUICK_MODEL_ID,
                        AutoCandidateRejection::Unavailable {
                            retry_after: Duration::from_secs(20),
                        },
                    ),
                    (
                        DEEPSEEK_V4_1_FLASH_MODEL_ID,
                        AutoCandidateRejection::Unavailable {
                            retry_after: Duration::from_secs(40),
                        },
                    ),
                ],
            })
        );

        // An absent hint falls back to the minimum cooldown.
        let free_alt_missing = availability(&[(QUICK_MODEL_ID, available())]);
        let lost_without_hint = ExcludedAutoCandidate::unavailable(QUICK_MODEL_ID, None);
        assert!(matches!(
            select_excluding(
                ModelSelectionMode::AutoQuick,
                ModelPlan::Free,
                None,
                Some(&lost_without_hint),
                requirements(),
                &free_alt_missing,
            ),
            Err(AutoModelError::NoEligibleCandidate { retry_after: Some(retry_after), .. })
                if retry_after == MIN_CAPACITY_COOLDOWN
        ));

        // Paid Powerful whose alternate rejects the tool history: the preferred
        // model's capacity result survives with both causes recorded.
        let paid = availability(&[
            (GLM_5_3_MODEL_ID, available()),
            (KIMI_K3_1_PRO_MODEL_ID, available()),
        ]);
        let lost =
            ExcludedAutoCandidate::unavailable(GLM_5_3_MODEL_ID, Some(Duration::from_secs(35)));
        assert_eq!(
            select_excluding(
                ModelSelectionMode::AutoPowerful,
                ModelPlan::Paid,
                None,
                Some(&lost),
                AutoModelRequirements {
                    kimi_tool_history_compatible: false,
                    ..requirements()
                },
                &paid,
            ),
            Err(AutoModelError::NoEligibleCandidate {
                selector: AUTO_POWERFUL_MODEL_ID,
                preferred_model_id: GLM_5_3_MODEL_ID,
                retry_after: Some(Duration::from_secs(35)),
                rejected: vec![
                    (
                        GLM_5_3_MODEL_ID,
                        AutoCandidateRejection::Unavailable {
                            retry_after: Duration::from_secs(35),
                        },
                    ),
                    (
                        KIMI_K3_1_PRO_MODEL_ID,
                        AutoCandidateRejection::IncompatibleToolHistory,
                    ),
                ],
            })
        );

        // With a compatible alternate the second decision simply moves on.
        let moved = select_excluding(
            ModelSelectionMode::AutoPowerful,
            ModelPlan::Paid,
            None,
            Some(&lost),
            requirements(),
            &paid,
        )
        .expect("alternate takes the request");
        assert_eq!(moved.chosen_model_id, KIMI_K3_1_PRO_MODEL_ID);
        assert_eq!(moved.reason, AutoModelReason::HealthFallback);
        assert_eq!(
            moved.rejected,
            vec![(
                GLM_5_3_MODEL_ID,
                AutoCandidateRejection::Unavailable {
                    retry_after: Duration::from_secs(35),
                },
            )]
        );
    }

    #[test]
    fn explicit_selectors_never_enter_the_policy() {
        let lookup = |_: &str| available();
        assert_eq!(
            select_auto_model(AutoModelSelectionInput {
                mode: ModelSelectionMode::Explicit,
                plan: ModelPlan::Paid,
                sticky_model_id: None,
                excluded: None,
                requirements: requirements(),
                availability: &lookup,
            }),
            Err(AutoModelError::NotAuto)
        );
    }

    #[test]
    fn paid_quick_thinking_off_routes_to_deepseek_without_affecting_free_or_normal_quick() {
        let all_healthy = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, available()),
        ]);
        let thinking_off = AutoModelRequirements {
            thinking_off: true,
            ..requirements()
        };

        // Paid Quick + thinking_off selects DeepSeek 1214 even when mandatory-reasoning
        // GLM Flash is sticky.
        for sticky in [None, Some(GLM_5_3_FLASH_MODEL_ID)] {
            let decision = select(
                ModelSelectionMode::AutoQuick,
                ModelPlan::Paid,
                sticky,
                AutoModelRequirements {
                    thinking_off: true,
                    ..requirements()
                },
                &all_healthy,
            )
            .expect("thinking-off compatibility");
            assert_eq!(
                decision.preferred_model_id,
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
            );
            assert_eq!(decision.chosen_model_id, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
            assert_eq!(decision.reason, AutoModelReason::ThinkingOffCompatibility);
        }

        // Free Quick stays on primary DeepSeek 1214 with thinking_off set.
        let free = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Free,
            None,
            thinking_off,
            &all_healthy,
        )
        .expect("free quick stays on DeepSeek 1214");
        assert_eq!(free.chosen_model_id, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
        assert_eq!(free.reason, AutoModelReason::Primary);

        // If 1214 is unavailable, Paid Quick + thinking_off falls back to 1017
        // under ThinkingOffCompatibility even when mandatory-reasoning GLM Flash
        // is sticky (preventing GLM Flash from winning and keeping ordinary Quick
        // sticky route memory intact).
        let primary_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(30)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, available()),
        ]);
        for sticky in [None, Some(GLM_5_3_FLASH_MODEL_ID)] {
            let fallback_1017 = select(
                ModelSelectionMode::AutoQuick,
                ModelPlan::Paid,
                sticky,
                AutoModelRequirements {
                    thinking_off: true,
                    ..requirements()
                },
                &primary_down,
            )
            .expect("falls back to DeepSeek 1017 when 1214 is down");
            assert_eq!(fallback_1017.chosen_model_id, DEEPSEEK_V4_1_FLASH_MODEL_ID);
            assert_eq!(
                fallback_1017.reason,
                AutoModelReason::ThinkingOffCompatibility
            );
        }

        let both_deepseek_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(30)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(20)),
            (GLM_5_3_FLASH_MODEL_ID, available()),
        ]);
        let fallback_glm = select(
            ModelSelectionMode::AutoQuick,
            ModelPlan::Paid,
            None,
            AutoModelRequirements {
                thinking_off: true,
                ..requirements()
            },
            &both_deepseek_down,
        )
        .expect("falls back to GLM Flash when both DeepSeek models are down");
        assert_eq!(fallback_glm.chosen_model_id, GLM_5_3_FLASH_MODEL_ID);
        assert_eq!(fallback_glm.reason, AutoModelReason::HealthFallback);
    }

    #[test]
    fn paid_utility_prefers_deepseek_1214_and_falls_back_through_non_thinking_models() {
        let all_healthy = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GEMMA4_31B_MODEL_ID, available()),
            (LLAMA3_3_70B_MODEL_ID, available()),
        ]);
        let primary = select(
            ModelSelectionMode::AutoUtility,
            ModelPlan::Paid,
            None,
            AutoModelRequirements {
                thinking_off: true,
                ..requirements()
            },
            &all_healthy,
        )
        .expect("utility primary");
        assert_eq!(primary.chosen_model_id, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
        assert_eq!(primary.reason, AutoModelReason::Primary);

        let deepseek_1214_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(30)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
            (GEMMA4_31B_MODEL_ID, available()),
            (LLAMA3_3_70B_MODEL_ID, available()),
        ]);
        let first_fallback = select(
            ModelSelectionMode::AutoUtility,
            ModelPlan::Paid,
            None,
            AutoModelRequirements {
                thinking_off: true,
                ..requirements()
            },
            &deepseek_1214_down,
        )
        .expect("utility first fallback");
        assert_eq!(first_fallback.chosen_model_id, DEEPSEEK_V4_1_FLASH_MODEL_ID);
        assert_eq!(first_fallback.reason, AutoModelReason::HealthFallback);

        let both_deepseek_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(30)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(35)),
            (GEMMA4_31B_MODEL_ID, available()),
            (LLAMA3_3_70B_MODEL_ID, available()),
        ]);
        let second_fallback = select(
            ModelSelectionMode::AutoUtility,
            ModelPlan::Paid,
            None,
            AutoModelRequirements {
                thinking_off: true,
                ..requirements()
            },
            &both_deepseek_down,
        )
        .expect("utility second fallback");
        assert_eq!(second_fallback.chosen_model_id, GEMMA4_31B_MODEL_ID);
        assert_eq!(second_fallback.reason, AutoModelReason::HealthFallback);

        let deepseek_and_gemma_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(30)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, unavailable(35)),
            (GEMMA4_31B_MODEL_ID, unavailable(45)),
            (LLAMA3_3_70B_MODEL_ID, available()),
        ]);
        let third_fallback = select(
            ModelSelectionMode::AutoUtility,
            ModelPlan::Paid,
            None,
            AutoModelRequirements {
                thinking_off: true,
                ..requirements()
            },
            &deepseek_and_gemma_down,
        )
        .expect("utility third fallback");
        assert_eq!(third_fallback.chosen_model_id, LLAMA3_3_70B_MODEL_ID);
        assert_eq!(third_fallback.reason, AutoModelReason::HealthFallback);

        let free_utility = select(
            ModelSelectionMode::AutoUtility,
            ModelPlan::Free,
            None,
            requirements(),
            &all_healthy,
        )
        .expect("free utility resolves to free DeepSeek 1214");
        assert_eq!(
            free_utility.chosen_model_id,
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
        );
        assert_eq!(free_utility.reason, AutoModelReason::Primary);

        let free_utility_fallback = select(
            ModelSelectionMode::AutoUtility,
            ModelPlan::Free,
            None,
            requirements(),
            &deepseek_1214_down,
        )
        .expect("free utility falls back to free DeepSeek 1017");
        assert_eq!(
            free_utility_fallback.chosen_model_id,
            DEEPSEEK_V4_1_FLASH_MODEL_ID
        );

        // Free Utility has no paid alternates when both DeepSeek models are unavailable.
        assert!(matches!(
            select(
                ModelSelectionMode::AutoUtility,
                ModelPlan::Free,
                None,
                requirements(),
                &both_deepseek_down,
            ),
            Err(AutoModelError::NoEligibleCandidate {
                preferred_model_id: DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                retry_after: Some(_),
                ..
            })
        ));
    }

    #[test]
    fn vision_prefers_deepseek_1214_and_falls_back_through_vision_models() {
        let vision_req = || AutoModelRequirements {
            vision: true,
            thinking_off: true,
            ..requirements()
        };
        let all_healthy = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, available()),
            (GEMMA4_31B_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
        ]);
        let primary = select(
            ModelSelectionMode::AutoVision,
            ModelPlan::Paid,
            None,
            vision_req(),
            &all_healthy,
        )
        .expect("vision primary");
        assert_eq!(primary.chosen_model_id, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
        assert_eq!(primary.reason, AutoModelReason::Primary);

        let primary_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(20)),
            (GEMMA4_31B_MODEL_ID, available()),
            (GLM_5_3_FLASH_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
        ]);
        let first_fallback = select(
            ModelSelectionMode::AutoVision,
            ModelPlan::Paid,
            None,
            vision_req(),
            &primary_down,
        )
        .expect("vision first fallback");
        assert_eq!(first_fallback.chosen_model_id, GEMMA4_31B_MODEL_ID);
        assert_eq!(first_fallback.reason, AutoModelReason::HealthFallback);

        let primary_and_gemma_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(20)),
            (GEMMA4_31B_MODEL_ID, unavailable(30)),
            (GLM_5_3_FLASH_MODEL_ID, available()),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
        ]);
        let second_fallback = select(
            ModelSelectionMode::AutoVision,
            ModelPlan::Paid,
            None,
            vision_req(),
            &primary_and_gemma_down,
        )
        .expect("vision second fallback");
        assert_eq!(second_fallback.chosen_model_id, GLM_5_3_FLASH_MODEL_ID);
        assert_eq!(second_fallback.reason, AutoModelReason::HealthFallback);

        let primary_gemma_and_glm_down = availability(&[
            (DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, unavailable(20)),
            (GEMMA4_31B_MODEL_ID, unavailable(30)),
            (GLM_5_3_FLASH_MODEL_ID, unavailable(45)),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, available()),
        ]);
        let third_fallback = select(
            ModelSelectionMode::AutoVision,
            ModelPlan::Paid,
            None,
            vision_req(),
            &primary_gemma_and_glm_down,
        )
        .expect("vision third fallback");
        assert_eq!(third_fallback.chosen_model_id, DEEPSEEK_V4_1_FLASH_MODEL_ID);
        assert_eq!(third_fallback.reason, AutoModelReason::HealthFallback);

        // Free Vision is now served by Free DeepSeek 1214 and falls back to Free 1017.
        let free_vision = select(
            ModelSelectionMode::AutoVision,
            ModelPlan::Free,
            None,
            vision_req(),
            &all_healthy,
        )
        .expect("free vision primary");
        assert_eq!(
            free_vision.chosen_model_id,
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
        );
        let free_vision_fallback = select(
            ModelSelectionMode::AutoVision,
            ModelPlan::Free,
            None,
            vision_req(),
            &primary_down,
        )
        .expect("free vision fallback to 1017");
        assert_eq!(
            free_vision_fallback.chosen_model_id,
            DEEPSEEK_V4_1_FLASH_MODEL_ID
        );
    }
}
