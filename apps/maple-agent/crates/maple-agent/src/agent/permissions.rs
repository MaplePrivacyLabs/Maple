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

#[cfg(test)]
use maple_work_session::permissions::*;
use maple_work_session::permissions::{Review, Verdict, review, without_embedded_data};
use pi_agent_core::BeforeToolCallResult;
#[cfg(test)]
use pi_ai::{
    ClassifierAnswer, ClassifierContext, ClassifierOptions, ClassifierResult, ClassifierStopReason,
};
use pi_coding_agent::ModelRegistry;
use pi_coding_agent::extensions::{Extension, ExtensionContext, ToolCall, extension};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::external_agents::SubagentApprovalTarget;
use super::mcp::TaskMcp;
#[cfg(test)]
use super::provider::{MAPLE_PROVIDER, RATE_LIMIT_MESSAGE};
use super::questions::QuestionBroker;
use super::{
    ActivityRefusal, ActivityRefusalKind, AgentPermissionMode, AgentPermissionPrompt,
    AgentPermissionReason, AgentQuestion, AgentQuestionOption,
};

/// Tools that only talk to the user, so they have nothing to judge.
const USER_FACING_TOOLS: [&str; 2] = ["request_user_input", "todo_write"];

/// The most of a call the card shows, keeping its start and its end.
const MAX_CARD_ACTION_CHARS: usize = 1_500;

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

    #[cfg(all(test, unix))]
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
        let reason = match review(
            &self.models,
            mode,
            Review {
                tool,
                description,
                input,
                cwd,
            },
            reviewed,
            cancel,
        )
        .await
        {
            Verdict::Allow => return Ok(()),
            Verdict::Ask(reason) => reason,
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
