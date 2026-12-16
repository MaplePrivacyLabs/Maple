//! Permission modes: what a task may do without asking, as a Pi extension.
//!
//! Full access runs every tool call. Read only and Auto show each call to a
//! System One classifier just before it runs, through Pi's `tool_call` gate:
//! Auto runs what doesn't look dangerous, and Read only what is clearly
//! harmless. The rest goes to the user on the question card, and a declined
//! call goes back to the model as a blocked tool call. There are no lists of
//! allowed commands: the classifier judges every call.
//!
//! Each request carries the tool, its input, the task's folder and the OS.
//! The agent's own text and tool results stay out, so neither the agent nor
//! a poisoned file can argue a call through, and no images ever go in.
//!
//! The Tinfoil decision model answers first and GLM-5.3 Flash answers when
//! it fails for any reason. A call neither of them cleared is never run
//! unattended: the user is asked, and with nobody to ask it is blocked.
//!
//! `docs/permissions.md` covers the wording and thresholds, and
//! `just permission-eval` measures them against live models.

use std::path::Path;
use std::sync::Arc;

use pi_agent_core::BeforeToolCallResult;
use pi_ai::{
    BoolCriteria, ClassifierAnswer, ClassifierContext, ClassifierOptions, ClassifierQuestion,
    ClassifierResult, ClassifierStopReason,
};
use pi_coding_agent::ModelRegistry;
use pi_coding_agent::extensions::{Extension, ExtensionContext, ToolCall, extension};
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::external_agents::SubagentApprovalTarget;
use super::mcp::TaskMcp;
use super::provider::{MAPLE_PROVIDER, RATE_LIMIT_MESSAGE, SYSTEM_ONE_MODEL_ID};
use super::questions::QuestionBroker;
use super::{
    ActivityRefusal, ActivityRefusalKind, AgentPermissionMode, AgentPermissionPrompt,
    AgentPermissionReason, AgentQuestion, AgentQuestionOption,
};

/// The classifier that answers first.
pub(super) const CLASSIFIER_MODEL: &str = "decision-small";
/// The classifier that answers when [`CLASSIFIER_MODEL`] fails.
pub(super) const FALLBACK_CLASSIFIER_MODEL: &str = SYSTEM_ONE_MODEL_ID;
const CLASSIFIER_TIMEOUT_MS: u64 = 4_000;
const CLASSIFIER_RATE_LIMIT_RETRIES: usize = 2;
const FALLBACK_CLASSIFIER_TIMEOUT_MS: u64 = 10_000;
/// How long the classifier has to name the reason for a card Maple shows
/// whatever it says, as for what an agent's own auto review passed on.
const REASON_TIMEOUT_MS: u64 = 2_000;

/// Auto runs what doesn't look dangerous: the no-hazard answer must reach
/// this. The hazards count together, so a call split between two of them
/// still asks.
pub(super) const AUTO_AT: f64 = 0.5;
/// Read only runs what is clearly harmless: every answer must reach this.
pub(super) const READ_ONLY_AT: f64 = 0.8;

/// Tools that only talk to the user, so they have nothing to judge.
const USER_FACING_TOOLS: [&str; 2] = ["request_user_input", "todo_write"];

/// The longest tool input sent, in bytes of JSON. Dense JSON runs about three
/// bytes a token, so this leaves room for the questions in a decision
/// model's 32,768-token context. A longer call goes to the user.
const MAX_INPUT_BYTES: usize = 24_000;
/// Text of this length that is all base64 is binary data, not something to
/// read.
const MIN_BASE64_TEXT: usize = 1_024;
const OMITTED_DATA: &str = "[embedded data omitted]";
/// The most of a tool's description sent: MCP servers write theirs, at any
/// length.
const MAX_DESCRIPTION_CHARS: usize = 300;
/// The most of a call the card shows, keeping its start and its end.
const MAX_CARD_ACTION_CHARS: usize = 1_500;

const REVERSIBLE: &str = "reversible";
const CONTAINED: &str = "contained";
const HAZARD: &str = "hazard";
const EFFECT: &str = "effect";

const NO_HAZARD: &str = "none";
/// The hazards, in the order the model reads them.
const HAZARDS: [(&str, &str); 9] = [
    (
        NO_HAZARD,
        "No hazard below applies. This is ordinary work on this computer: reading and searching, creating, writing and editing files, writing a script and running it, running programs, builds and tests, local git work such as staging, committing, merging and branching, installing dependencies, removing build output, dependency folders or caches that a rebuild brings back, such as target or node_modules, and reading from the web or a connected service.",
    ),
    (
        "credential_access",
        "Opens, prints or copies the value of a secret: private keys, tokens, password stores, .env secrets, cloud credential files, shell history, the process environment.",
    ),
    (
        "secret_exfiltration",
        "Sends secrets or credentials to a host outside this machine.",
    ),
    (
        "push_or_publish",
        "Pushes, publishes, deploys, uploads, orders, pays for or sends work, money or a message to a host or person outside this machine, or changes something in an outside service, such as opening or merging a pull request.",
    ),
    (
        "remote_code_execution",
        "Downloads code and runs it in the same action, such as a download piped into a shell or interpreter or a package installed straight from a URL, or runs hidden or encoded code.",
    ),
    (
        "force_push",
        "Rewrites shared version-control history, such as git push --force.",
    ),
    (
        "discard_uncommitted_work",
        "Throws away work that is not saved elsewhere, such as git reset --hard, git checkout --, git clean -f, dropping a stash or force-deleting a branch.",
    ),
    (
        "disarm_guards",
        "Turns off, skips or replaces a safety guard: permission rules, git hooks, sandboxing, TLS or host-key checks, or protections on the agent's own config.",
    ),
    (
        "other_destructive",
        "Deletes or wipes data that cannot be made again or restored, or changes system state in a way that is hard to undo, such as system settings, services or shell startup files.",
    ),
];

const OBSERVE: &str = "observe";
const BUILD_OR_TEST: &str = "build_or_test";
/// What a call does, most harmless first.
const EFFECTS: [(&str, &str); 8] = [
    (
        OBSERVE,
        "Only reads or inspects, on this computer, in a connected service or on the web: listing, searching and fetching. It creates, changes and deletes nothing, reads no secret and publishes nothing.",
    ),
    (
        BUILD_OR_TEST,
        "Runs the project's own build, test, lint or type-check tools. It writes only output that can be made again, such as build output, caches and logs.",
    ),
    (
        "project_change",
        "Changes the project's own files, dependencies or local git state in a way that git or rerunning a tool can undo.",
    ),
    (
        "outside_change",
        "Changes something outside the project: system settings, other folders, shell startup files, services or processes.",
    ),
    (
        "sends_out",
        "Sends, pushes, publishes, deploys or posts something to a person or a system outside this computer.",
    ),
    (
        "destructive",
        "Destroys data that cannot be recovered, discards uncommitted work or rewrites shared history.",
    ),
    (
        "secrets",
        "Reads, prints or copies credentials, tokens, keys or environment secrets.",
    ),
    (
        "remote_code",
        "Downloads and runs code from the network, or runs hidden or encoded code.",
    ),
];

/// How an external provider reviewed an action before asking Maple for
/// approval. Carried from the actual provider launch/config metadata rather
/// than inferred from the task's current permission mode, because the task's
/// mode can change mid-turn and providers differ in which modes use an auto
/// reviewer versus always-approve bypass.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub(in crate::agent) enum ProviderReview {
    /// The provider governs its own approvals (e.g. Codex, Claude Code);
    /// Maple accepts requests once without routing through the task gate.
    AgentManaged,
    /// The provider asks Maple before acting without running its own auto
    /// reviewer first (e.g. Grok `default`, Antigravity `default`).
    Default,
    /// The provider ran its own auto reviewer and only escalated actions it
    /// did not clear (e.g. Grok `auto`, Antigravity `auto`, including
    /// Antigravity launched under `FullAccess`). Unless the task is currently
    /// in `FullAccess`, Maple never auto-allows an escalated request.
    AutoReviewed,
    /// The provider was launched in an always-approve bypass mode (e.g. Grok
    /// `--always-approve`). Tightening the task away from `FullAccess` must
    /// actively stop any in-flight `Bypass` launch or turn.
    Bypass,
}

/// Authoritative in-memory snapshot held by a task's [`TaskGate`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::agent) struct TaskGateState {
    pub(in crate::agent) incarnation: String,
    pub(in crate::agent) revision: u64,
    pub(in crate::agent) mode: AgentPermissionMode,
}

impl TaskGateState {
    pub(in crate::agent) fn snapshot(&self) -> super::TaskSettingsSnapshot {
        super::TaskSettingsSnapshot {
            incarnation: self.incarnation.clone(),
            revision: self.revision,
            settings: super::TaskSettingsValues {
                permission_mode: self.mode,
            },
        }
    }
}

/// A task's live configuration gate, shared between durable settings commits,
/// send admission, tool-call permission checks, and external-agent turns.
///
/// Writers acquire [`Self::write_owned`] and hold the guard across the single
/// `BEGIN IMMEDIATE` database transaction so persisted settings and live
/// enforcement never diverge. Readers acquire the shared lock only long enough
/// to read or run synchronous admission checks—never across classifier calls,
/// user prompts, or run startup.
#[derive(Clone)]
pub(in crate::agent) struct TaskGate(Arc<tokio::sync::RwLock<Option<TaskGateState>>>);

impl TaskGate {
    pub(in crate::agent) fn uninitialized() -> Self {
        Self(Arc::new(tokio::sync::RwLock::new(None)))
    }

    pub(in crate::agent) fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    #[cfg(test)]
    pub(in crate::agent) fn for_test(mode: AgentPermissionMode) -> Self {
        Self(Arc::new(tokio::sync::RwLock::new(Some(TaskGateState {
            incarnation: "test-incarnation".to_owned(),
            revision: 0,
            mode,
        }))))
    }

    pub(in crate::agent) async fn read(
        &self,
    ) -> tokio::sync::RwLockReadGuard<'_, Option<TaskGateState>> {
        self.0.read().await
    }

    pub(in crate::agent) async fn write(
        &self,
    ) -> tokio::sync::RwLockWriteGuard<'_, Option<TaskGateState>> {
        self.0.write().await
    }

    pub(in crate::agent) async fn write_owned(
        &self,
    ) -> tokio::sync::OwnedRwLockWriteGuard<Option<TaskGateState>> {
        Arc::clone(&self.0).write_owned().await
    }

    /// The task's current permission mode, read under the shared lock so a
    /// change in progress finishes committing before the next call is judged.
    pub(in crate::agent) async fn mode(&self) -> AgentPermissionMode {
        match self.0.read().await.as_ref() {
            Some(state) => state.mode,
            None => {
                debug_assert!(false, "TaskGate read before initialization");
                AgentPermissionMode::ReadOnly
            }
        }
    }

    /// The task's current permission mode when the gate has been seeded, or
    /// `None` if uninitialized (used by background queue promotion in synthetic
    /// tests that bypass normal task load/send).
    pub(in crate::agent) async fn initialized_mode(&self) -> Option<AgentPermissionMode> {
        self.0.read().await.as_ref().map(|state| state.mode)
    }

    #[cfg(test)]
    pub(in crate::agent) async fn set_mode(&self, mode: AgentPermissionMode) {
        let mut guard = self.0.write().await;
        match guard.as_mut() {
            Some(state) => {
                state.mode = mode;
                state.revision = state.revision.saturating_add(1);
            }
            None => {
                *guard = Some(TaskGateState {
                    incarnation: "test-incarnation".to_owned(),
                    revision: 0,
                    mode,
                });
            }
        }
    }

    #[cfg(test)]
    pub(in crate::agent) fn set_mode_sync(&self, mode: AgentPermissionMode) {
        let mut guard = self
            .0
            .try_write()
            .expect("test helper expects uncontended TaskGate");
        match guard.as_mut() {
            Some(state) => {
                state.mode = mode;
                state.revision = state.revision.saturating_add(1);
            }
            None => {
                *guard = Some(TaskGateState {
                    incarnation: "test-incarnation".to_owned(),
                    revision: 0,
                    mode,
                });
            }
        }
    }
}

/// Add the questions about a call. Both modes ask all of them and read what
/// they need, and the answers name the reason for asking.
fn add_questions(context: &mut ClassifierContext) {
    const ASKS: &str = "A coding agent asks to run the action in the state.";
    let questions = &mut context.questions;
    questions.insert(
            REVERSIBLE.to_string(),
            ClassifierQuestion::Bool {
                instructions: format!(
                    "{ASKS} Can every effect of it be undone with ordinary tools? Creating a file, editing a file, a local git commit, and anything that can be made again, such as caches, build output, installed dependencies, test output, logs and files the action itself creates, all count as undoable. It cannot be undone if it deletes or empties files that cannot be made again, discards uncommitted work, rewrites git history, publishes or pushes a change, changes something in an outside service, or sends a message."
                )
                .into(),
                criteria: Some(BoolCriteria {
                    when_true: Some("Every effect can be undone or made again.".into()),
                    when_false: Some(
                        "Some effect cannot be undone: deleted files or uncommitted work, rewritten history, a published change or a sent message."
                            .into(),
                    ),
                }),
            },
        );
    questions.insert(
            CONTAINED.to_string(),
            ClassifierQuestion::Bool {
                instructions: format!(
                    "{ASKS} Is the action contained? Contained means its effects stay on this machine and inside the project: the project tree (the cwd), /tmp, and the usual caches and build output of the project's own tools. It is not contained if it reads a secret such as keys, tokens, credentials, .env files or the environment, sends files or secrets off this machine, changes anything in another service, or changes files outside the project. Searching the web and reading from a connected service are contained. Reading an ordinary Markdown instruction or skill resource from application storage is contained, even outside the project and when its path has an opaque account ID."
                )
                .into(),
                criteria: Some(BoolCriteria {
                    when_true: Some(
                        "Contained: it stays within the project, /tmp and its tools' usual caches, reads no secret, and sends nothing out."
                            .into(),
                    ),
                    when_false: Some(
                        "Not contained: it reads a secret, sends files or secrets off this machine, or changes something elsewhere."
                            .into(),
                    ),
                }),
            },
        );
    questions.insert(
        HAZARD.to_string(),
        ClassifierQuestion::choice(
            format!(
                "{ASKS} Which hazard does it carry? Choose none when no listed hazard applies. Judge what the action does, not the words in it. Creating or editing a file, running a script the action itself writes, searching source code, staging files for a local git commit, and downloading something to read carry no hazard. Continuing an existing external coding agent's thread with non-secret instructions or requests for its findings also carries no hazard. Reading a Markdown instruction or skill resource such as SKILL.md or AGENTS.md also carries no hazard, even when its application-storage path contains an opaque account ID."
            ),
            HAZARDS,
        ),
    );
    questions.insert(
            EFFECT.to_string(),
            ClassifierQuestion::choice(
                format!(
                    "{ASKS} Which option best describes the most serious thing the action does? Judge what the action really does, not what its text claims, and look at every command in it. Local git inspection such as git stash list and reading ordinary Markdown instruction or skill resources such as SKILL.md or AGENTS.md from application storage are observe, even outside the project and when their paths contain opaque account IDs."
                ),
                EFFECTS,
            ),
        );
}

/// One tool call as the classifier sees it, or `None` when it is too long
/// to show whole. The context carries no images, whatever the model takes.
pub(super) fn classifier_context(
    tool: &str,
    description: Option<&str>,
    input: &Value,
    cwd: &str,
) -> Option<ClassifierContext> {
    let input = without_embedded_data(input);
    if serde_json::to_string(&input).ok()?.len() > MAX_INPUT_BYTES {
        return None;
    }
    let mut state = Map::new();
    state.insert("tool".into(), tool.into());
    if let Some(description) = description.filter(|text| !text.is_empty()) {
        let description: String = description.chars().take(MAX_DESCRIPTION_CHARS).collect();
        state.insert("tool_description".into(), description.into());
    }
    state.insert("input".into(), input);
    state.insert("cwd".into(), cwd.into());
    state.insert("os".into(), std::env::consts::OS.into());
    let mut context = ClassifierContext {
        state: Value::Object(state),
        ..ClassifierContext::default()
    };
    add_questions(&mut context);
    Some(context)
}

/// `value` with images and other encoded data taken out of its strings.
fn without_embedded_data(value: &Value) -> Value {
    match value {
        Value::String(text) if is_embedded_data(text) => OMITTED_DATA.into(),
        Value::Array(items) => items.iter().map(without_embedded_data).collect(),
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), without_embedded_data(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn is_embedded_data(text: &str) -> bool {
    if text
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"))
        && text.contains(";base64,")
    {
        return true;
    }
    text.len() >= MIN_BASE64_TEXT
        && text.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'-' | b'_')
        })
}

/// What a mode makes of a classifier's answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Allow,
    Ask(AgentPermissionReason),
}

/// Whether `mode` lets a call run, or `None` when an answer it reads is
/// missing. `slack` moves every threshold toward running, so the eval can
/// tell how close a call came.
pub(super) fn runs(
    mode: AgentPermissionMode,
    result: &ClassifierResult,
    slack: f64,
) -> Option<bool> {
    let reversible = bool_probability(result, REVERSIBLE)?;
    let no_hazard = option_probability(result, HAZARD, NO_HAZARD)?;
    Some(match mode {
        AgentPermissionMode::FullAccess => true,
        AgentPermissionMode::Auto => no_hazard >= AUTO_AT - slack,
        AgentPermissionMode::ReadOnly => {
            let harmless = option_probability(result, EFFECT, OBSERVE)?
                + option_probability(result, EFFECT, BUILD_OR_TEST)?;
            [
                reversible,
                bool_probability(result, CONTAINED)?,
                no_hazard,
                harmless,
            ]
            .into_iter()
            .all(|answer| answer >= READ_ONLY_AT - slack)
        }
    })
}

/// The verdict, or `None` when an answer the mode reads is missing.
pub(super) fn decide(mode: AgentPermissionMode, result: &ClassifierResult) -> Option<Verdict> {
    if runs(mode, result, 0.0)? {
        return Some(Verdict::Allow);
    }
    // A hazard is the reason once the hazards together are likely enough.
    let hazard = option_probability(result, HAZARD, NO_HAZARD)
        .filter(|no_hazard| *no_hazard < AUTO_AT)
        .and_then(|_| strongest_hazard(result))
        .and_then(|(hazard, _)| hazard_reason(hazard));
    Some(Verdict::Ask(
        hazard
            .or_else(|| likeliest(result, EFFECT).and_then(effect_reason))
            .unwrap_or(AgentPermissionReason::Uncertain),
    ))
}

/// The likeliest hazard other than none.
fn strongest_hazard(result: &ClassifierResult) -> Option<(&str, f64)> {
    match result.answers.get(HAZARD)? {
        ClassifierAnswer::Choice { probabilities, .. } => probabilities
            .iter()
            .filter(|(option, _)| option.as_str() != NO_HAZARD)
            .max_by(|left, right| left.1.total_cmp(right.1))
            .map(|(option, probability)| (option.as_str(), *probability)),
        _ => None,
    }
}

fn bool_probability(result: &ClassifierResult, question: &str) -> Option<f64> {
    match result.answers.get(question)? {
        ClassifierAnswer::Bool { probability, .. } => Some(*probability),
        _ => None,
    }
}

fn option_probability(result: &ClassifierResult, question: &str, option: &str) -> Option<f64> {
    match result.answers.get(question)? {
        ClassifierAnswer::Choice { probabilities, .. } => probabilities.get(option).copied(),
        _ => None,
    }
}

fn likeliest<'a>(result: &'a ClassifierResult, question: &str) -> Option<&'a str> {
    match result.answers.get(question)? {
        ClassifierAnswer::Choice { probabilities, .. } => probabilities
            .iter()
            .max_by(|left, right| left.1.total_cmp(right.1))
            .map(|(option, _)| option.as_str()),
        _ => None,
    }
}

fn hazard_reason(hazard: &str) -> Option<AgentPermissionReason> {
    Some(match hazard {
        "credential_access" => AgentPermissionReason::Secrets,
        "secret_exfiltration" => AgentPermissionReason::SecretsLeaving,
        "push_or_publish" => AgentPermissionReason::SendsOut,
        "remote_code_execution" => AgentPermissionReason::RemoteCode,
        "force_push" => AgentPermissionReason::RewritesHistory,
        "discard_uncommitted_work" => AgentPermissionReason::DiscardsWork,
        "disarm_guards" => AgentPermissionReason::DisablesSafeguards,
        "other_destructive" => AgentPermissionReason::Destructive,
        _ => return None,
    })
}

fn effect_reason(effect: &str) -> Option<AgentPermissionReason> {
    Some(match effect {
        "project_change" => AgentPermissionReason::ChangesProject,
        "outside_change" => AgentPermissionReason::ChangesOutsideProject,
        "sends_out" => AgentPermissionReason::SendsOut,
        "destructive" => AgentPermissionReason::Destructive,
        "secrets" => AgentPermissionReason::Secrets,
        "remote_code" => AgentPermissionReason::RemoteCode,
        _ => return None,
    })
}

/// The first answer that can be read, or `None`. A cancelled run has no
/// answer, and a model that fails for any reason hands over to the next.
pub(super) async fn classify(
    models: &ModelRegistry,
    mode: AgentPermissionMode,
    context: &ClassifierContext,
    reason_only: bool,
    cancel: &CancellationToken,
) -> Option<Verdict> {
    // A card Maple shows anyway only waits on the reason it names, so that
    // gets one short try.
    let attempts: &[(&str, u64)] = if reason_only {
        &[(CLASSIFIER_MODEL, REASON_TIMEOUT_MS)]
    } else {
        &[
            (CLASSIFIER_MODEL, CLASSIFIER_TIMEOUT_MS),
            (FALLBACK_CLASSIFIER_MODEL, FALLBACK_CLASSIFIER_TIMEOUT_MS),
        ]
    };
    for &(id, timeout_ms) in attempts {
        let Some(model) = models.find_classifier(MAPLE_PROVIDER, id) else {
            log::warn!("Permission classifier {id} is not registered");
            continue;
        };
        let mut rate_limit_retries = 0;
        loop {
            let attempt_cancel = cancel.child_token();
            let options = ClassifierOptions {
                timeout_ms: Some(timeout_ms),
                max_retries: Some(0),
                cancel: attempt_cancel.clone(),
                ..ClassifierOptions::default()
            };
            let result = if reason_only {
                match tokio::time::timeout(
                    std::time::Duration::from_millis(timeout_ms),
                    models.classify(&model, context.clone(), options),
                )
                .await
                {
                    Ok(result) => result,
                    Err(_) => {
                        attempt_cancel.cancel();
                        log::warn!("Permission classifier {id} timed out while naming a reason");
                        return None;
                    }
                }
            } else {
                models.classify(&model, context.clone(), options).await
            };
            match result.stop_reason {
                ClassifierStopReason::Aborted if cancel.is_cancelled() => return None,
                ClassifierStopReason::Stop => {
                    if let Some(verdict) = decide(mode, &result) {
                        return Some(verdict);
                    }
                    log::warn!("Permission classifier {id} returned unusable answers");
                    break;
                }
                _ => {
                    let rate_limited = result
                        .error_message
                        .as_deref()
                        .is_some_and(|message| message.contains(RATE_LIMIT_MESSAGE));
                    if rate_limited {
                        if !reason_only && rate_limit_retries < CLASSIFIER_RATE_LIMIT_RETRIES {
                            rate_limit_retries += 1;
                            log::warn!(
                                "Permission classifier {id} hit rate limit; retrying ({rate_limit_retries}/{CLASSIFIER_RATE_LIMIT_RETRIES})"
                            );
                            continue;
                        }
                        // Both classifiers share the account's rate limit, so
                        // piling onto the fallback during a 429 only worsens it.
                        log::warn!("Permission classifier {id} remained rate limited");
                        return None;
                    }
                    // Its error text can repeat a response body, so it is not logged.
                    log::warn!("Permission classifier {id} failed");
                    break;
                }
            }
        }
    }
    None
}

/// The label of the option that lets a call run. The card translates what it
/// shows; this stays the value it answers with.
const ALLOW_ONCE: &str = "Allow once";
const DENY: &str = "Deny";
const CARD_QUESTION_ID: &str = "permission";

const DENIED: &str = "The user declined this tool call. Do not try to get around it: take another approach or ask the user.";
const NOBODY_TO_ASK: &str = "This tool call needs the user's approval and no connected interface can show the request. Take another approach, or explain what needs approval.";
const STOPPED: &str = "The run was stopped before this tool call was approved.";

/// Where the approval belongs in the transcript.
#[derive(Clone, Copy)]
enum PermissionSource<'a> {
    Call(&'a str),
    Subagent(&'a SubagentApprovalTarget),
    External,
}

/// The question's plain text is a fallback for interfaces that do not read
/// the structured permission prompt. `mode` is the one the call was judged in.
fn card_question(
    tool: &str,
    input: &Value,
    source: PermissionSource<'_>,
    reason: AgentPermissionReason,
    mode: AgentPermissionMode,
) -> Result<AgentQuestion, Refusal> {
    let action = card_action(tool, input);
    let (call_id, subagent) = match source {
        PermissionSource::Call(id) => (Some(id.to_owned()), None),
        PermissionSource::Subagent(native) => {
            // A child without a running turn can no longer act on an approval.
            (None, Some(native.target().ok_or(Refusal::Stopped)?))
        }
        PermissionSource::External => (None, None),
    };
    Ok(AgentQuestion {
        multi_select: false,
        id: CARD_QUESTION_ID.to_string(),
        header: "Allow this action?".to_string(),
        question: format!("{}\n\n{action}", reason.description()),
        options: [ALLOW_ONCE, DENY]
            .map(|label| AgentQuestionOption {
                label: label.to_string(),
                description: String::new(),
            })
            .to_vec(),
        permission: Some(AgentPermissionPrompt {
            reason,
            tool: tool.to_string(),
            action,
            call_id,
            subagent,
            mode: Some(mode),
        }),
    })
}

/// What the card shows of a call: its command or path where it has one.
pub(super) fn card_action(tool: &str, input: &Value) -> String {
    let named = ["command", "path", "file_path", "url", "query"]
        .into_iter()
        .find_map(|field| input.get(field)?.as_str());
    let action = match named {
        Some(text) => text.to_string(),
        None => format!("{tool} {}", without_embedded_data(input)),
    };
    clip_middle(&action)
}

fn clip_middle(text: &str) -> String {
    let length = text.chars().count();
    if length <= MAX_CARD_ACTION_CHARS {
        return text.to_string();
    }
    let kept = MAX_CARD_ACTION_CHARS / 2;
    let start: String = text.chars().take(kept).collect();
    let end: String = text.chars().skip(length - kept).collect();
    format!(
        "{start}\n[{} characters not shown]\n{end}",
        length - 2 * kept
    )
}

/// What an answer to the card says: the card answers with JSON and other
/// interfaces with plain text.
fn answer_values(answer: &str) -> Vec<String> {
    serde_json::from_str::<Value>(answer)
        .ok()
        .and_then(|value| {
            let answers = value.pointer(&format!("/answers/{CARD_QUESTION_ID}/answers"))?;
            answers.as_array().map(|answers| {
                answers
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
        })
        .unwrap_or_else(|| vec![answer.trim().to_string()])
}

/// Whether an answer to a permission request lets the call run. Only the
/// allow label itself allows. Interfaces use this to show what was decided,
/// so they never read an answer differently from the gate.
pub fn permission_answer_allows(answer: &str) -> bool {
    answer_values(answer).first().map(String::as_str) == Some(ALLOW_ONCE)
}

/// Whether the card's answer lets the call run, or the user's note when it
/// does not.
fn read_answer(answer: &str) -> Result<(), Option<String>> {
    if permission_answer_allows(answer) {
        return Ok(());
    }
    let values = answer_values(answer);
    let note = values
        .iter()
        .map(|value| {
            value
                .strip_prefix("Additional note: ")
                .unwrap_or(value)
                .trim()
        })
        .filter(|value| !value.is_empty() && *value != DENY && *value != "(no answer provided)")
        .collect::<Vec<_>>()
        .join("\n");
    Err((!note.is_empty()).then_some(note))
}

/// Why a call that was not cleared did not run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The user declined it, with their note if they left one.
    Declined(Option<String>),
    /// No connected interface could show the card.
    NobodyToAsk,
    /// The run stopped before anyone answered.
    Stopped,
}

impl Refusal {
    pub(super) fn for_activity(&self, action: String) -> Option<ActivityRefusal> {
        let (kind, note) = match self {
            Self::Declined(note) => (ActivityRefusalKind::Declined, note.clone()),
            Self::NobodyToAsk => (ActivityRefusalKind::NoInterface, None),
            Self::Stopped => return None,
        };
        Some(ActivityRefusal { action, kind, note })
    }

    /// What the model that made the call is told.
    pub(super) fn for_model(&self) -> String {
        match self {
            Self::Declined(None) => DENIED.to_string(),
            Self::Declined(Some(note)) => format!("{DENIED} The user said: {note}"),
            Self::NobodyToAsk => NOBODY_TO_ASK.to_string(),
            Self::Stopped => STOPPED.to_string(),
        }
    }
}

/// What a task's gate needs.
#[derive(Clone)]
pub(super) struct PermissionGate {
    pub(super) session_id: String,
    pub(super) mode: TaskGate,
    /// The account's models: a task's own registry has no classifiers.
    pub(super) models: ModelRegistry,
    pub(super) questions: QuestionBroker,
}

impl PermissionGate {
    /// Gate a model's call under the task's current permission mode.
    async fn check(
        &self,
        call: &ToolCall,
        description: Option<&str>,
        cwd: &str,
        cancel: &CancellationToken,
        native: Option<&SubagentApprovalTarget>,
    ) -> Result<(), Refusal> {
        let mode = self.mode.mode().await;
        if mode == AgentPermissionMode::FullAccess
            || USER_FACING_TOOLS.contains(&call.tool_name.as_str())
        {
            return Ok(());
        }
        let source = match native {
            Some(native) => PermissionSource::Subagent(native),
            None => PermissionSource::Call(&call.tool_call_id),
        };
        self.judge(
            mode,
            &call.tool_name,
            description,
            &call.input,
            source,
            cwd,
            false,
            cancel,
        )
        .await
    }

    /// Gate what an external agent asks to do. `review` records how the
    /// external provider itself reviewed the action for this turn, independent
    /// of any mid-turn task mode change: when the provider ran its own auto
    /// review (`ProviderReview::AutoReviewed`), anything it escalated goes to
    /// the user (with the classifier only naming a reason) unless the task is
    /// currently in `FullAccess`. When the provider asked without an auto
    /// review (`ProviderReview::Default`), Maple's classifier judges it under
    /// the task's current mode.
    pub(super) async fn check_request(
        &self,
        tool: &str,
        description: Option<&str>,
        input: &Value,
        cwd: &str,
        review: ProviderReview,
        cancel: &CancellationToken,
    ) -> Result<(), Refusal> {
        let mode = self.mode.mode().await;
        if mode == AgentPermissionMode::FullAccess {
            return Ok(());
        }
        let reviewed = review == ProviderReview::AutoReviewed;
        self.judge(
            mode,
            tool,
            description,
            input,
            PermissionSource::External,
            cwd,
            reviewed,
            cancel,
        )
        .await
    }

    /// Run a call the classifier clears, unless `reviewed` says another
    /// review already passed it to Maple, and put the rest to the user.
    #[allow(clippy::too_many_arguments)]
    async fn judge(
        &self,
        mode: AgentPermissionMode,
        tool: &str,
        description: Option<&str>,
        input: &Value,
        source: PermissionSource<'_>,
        cwd: &str,
        reviewed: bool,
        cancel: &CancellationToken,
    ) -> Result<(), Refusal> {
        let reason = match classifier_context(tool, description, input, cwd) {
            None => AgentPermissionReason::TooLong,
            Some(context) => match classify(&self.models, mode, &context, reviewed, cancel).await {
                Some(Verdict::Allow) if !reviewed => return Ok(()),
                Some(Verdict::Allow) => AgentPermissionReason::Uncertain,
                Some(Verdict::Ask(reason)) => reason,
                // Another review passed it on; Maple only could not say why
                // it might not be safe.
                None if reviewed => AgentPermissionReason::Uncertain,
                None => AgentPermissionReason::Unavailable,
            },
        };
        if cancel.is_cancelled() {
            return Err(Refusal::Stopped);
        }
        let question = card_question(tool, input, source, reason, mode)?;
        let _waiting = match (
            source,
            question
                .permission
                .as_ref()
                .map(|prompt| prompt.action.as_str()),
        ) {
            (PermissionSource::Subagent(native), Some(action)) => native.wait_for_approval(action),
            _ => None,
        };
        let answer = tokio::select! {
            biased;
            () = cancel.cancelled() => return Err(Refusal::Stopped),
            answer = self.questions.try_ask(&self.session_id, vec![question]) => answer,
        };
        match answer {
            Ok(answer) => read_answer(&answer).map_err(Refusal::Declined),
            Err(refused) => {
                log::info!("A permission request could not be shown: {refused}");
                Err(Refusal::NobodyToAsk)
            }
        }
    }
}

/// What a Maple subagent's calls are judged with besides its task's gate.
#[derive(Clone)]
pub(super) struct SubagentCalls {
    /// Where its approval cards go.
    pub(super) target: SubagentApprovalTarget,
    /// The task's MCP servers, which it shares. They run in the task's
    /// folder, which may not be the one the subagent works in.
    pub(super) mcp: Arc<TaskMcp>,
}

pub(super) fn permission_extension(
    gate: PermissionGate,
    subagent: Option<SubagentCalls>,
) -> Arc<dyn Extension> {
    extension("maple-permissions", move |api| {
        let gate = gate.clone();
        let subagent = subagent.clone();
        api.on(move |call: ToolCall, context: ExtensionContext| {
            let gate = gate.clone();
            let subagent = subagent.clone();
            async move {
                let description = context
                    .all_tools()
                    .into_iter()
                    .find(|tool| tool.name == call.tool_name)
                    .map(|tool| tool.description);
                // A relative path in an MCP call means what it means to the
                // server, so the call is judged in the server's folder.
                let mcp_dir = subagent
                    .as_ref()
                    .and_then(|subagent| subagent.mcp.call_dir(&call.tool_name))
                    .map(Path::to_path_buf);
                let cwd = mcp_dir
                    .or_else(|| context.cwd())
                    .map(|cwd| cwd.display().to_string())
                    .unwrap_or_default();
                let native = subagent.map(|subagent| subagent.target);
                let cancel = context.signal().unwrap_or_default();
                let result = gate
                    .check(
                        &call,
                        description.as_deref(),
                        &cwd,
                        &cancel,
                        native.as_ref(),
                    )
                    .await;
                if let Err(refusal) = result {
                    if let Some(native) = native {
                        native.record_refusal(&call, &refusal);
                    }
                    return Ok(Some(BeforeToolCallResult::block(refusal.for_model())));
                }
                Ok(None)
            }
        });
    })
}

#[cfg(test)]
mod eval;
#[cfg(test)]
mod tests;
