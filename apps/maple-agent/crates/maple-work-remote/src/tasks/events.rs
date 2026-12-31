//! The inner body of a v7 Event frame. Only variants forwarded by the remote
//! allowlist belong here. A Resync frame is handled by the transport separately.
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{
    LiveRow, Method, PermissionMode, PersistenceStatus, QueueSnapshot, Request, RuntimeStatus,
    Session, StoredRow, TaskError, TimelineItem, request,
};

#[derive(Clone, Deserialize)]
pub enum Event {
    PersistenceFailureChanged {
        status: PersistenceStatus,
    },
    HistoryReplaced {
        user_id: String,
        session_id: String,
        rows_epoch: i64,
    },
    RuntimeStatus(RuntimeStatus),
    ProjectsChanged {
        user_id: String,
        roots: Vec<RecentProject>,
    },
    ProjectRemoved {
        user_id: String,
        project_root: String,
    },
    Question {
        session_id: String,
        request_id: String,
        questions: Vec<Question>,
    },
    QuestionResolved {
        request_id: String,
    },
    ThinkingChanged {
        session_id: String,
        state: ThinkingState,
    },
    SessionCreated(Session),
    SessionUpdated {
        session_id: String,
        run_id: Option<String>,
        session: Session,
    },
    TimelineItem {
        session_id: String,
        run_id: Option<String>,
        item: TimelineItem,
    },
    Run {
        session_id: String,
        run_id: String,
        event: RunEvent,
    },
    SideQuestion {
        session_id: String,
        request_id: String,
        event: SideQuestionEvent,
    },
}

#[derive(Clone, Deserialize)]
pub enum RunEvent {
    SessionUpdated(Session),
    Started,
    TimelineItem(TimelineItem),
    SetupWarning(String),
    SubagentStarted {
        id: String,
        task: String,
        background: bool,
        external: Option<ExternalAgent>,
    },
    SubagentActivity {
        id: String,
        tool: String,
    },
    SubagentFinished {
        id: String,
    },
    Compacting,
    Compacted,
    HistoryReplaced,
    Error(TimelineItem),
    Finished(RunTerminal),
    QueueChanged(QueueSnapshot),
    QueuePromoted {
        snapshot: QueueSnapshot,
        queue_id: String,
        item: TimelineItem,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
pub enum RunTerminal {
    Completed,
    Cancelled,
    Failed,
}

/// Active child agents can outlive the main run. Refresh on selection, keeping
/// any newer child events that arrived while this snapshot was in flight.
pub fn session_subagents(account: &str, task: &str) -> Request<Vec<Subagent>> {
    request(Method::SessionSubagents, json!([account, task]))
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subagent {
    pub id: String,
    pub task: String,
    pub background: bool,
    pub elapsed_ms: u64,
    pub activity: Option<String>,
    pub external: Option<ExternalAgent>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgent {
    pub provider: String,
    pub agent_id: String,
    pub model: Option<String>,
}

#[derive(Clone, Deserialize)]
pub enum SideQuestionEvent {
    Chunk(String),
    Finished,
    Error(String),
}

#[derive(Clone, Deserialize)]
pub struct ThinkingState {
    pub levels: Vec<String>,
    pub current: String,
    pub recommended: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentProject {
    pub path: String,
    pub name: String,
    pub last_used_ms: u64,
    #[serde(default)]
    pub is_default_workspace: bool,
    #[serde(default)]
    pub name_revision: u64,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: String,
    pub header: String,
    pub question: String,
    pub multi_select: bool,
    pub options: Vec<QuestionOption>,
    pub permission: Option<PermissionPrompt>,
}

#[derive(Clone, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    pub description: String,
}

/// A host-generated action summary can be partial, even for a short string.
/// The judged mode can differ from the task's current permission mode.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionPrompt {
    pub reason: String,
    pub tool: String,
    pub action: String,
    pub call_id: Option<String>,
    pub subagent: Option<SubagentPermission>,
    #[serde(default, deserialize_with = "known_mode")]
    pub mode: Option<PermissionMode>,
}

impl PermissionPrompt {
    /// This is the minimum for rendering an actionable card. The UI must still
    /// present the full prompt, reason, judged mode and subagent context.
    pub fn has_reviewable_action(&self) -> bool {
        self.mode.is_some()
            && !self.tool.trim().is_empty()
            && !self.action.trim().is_empty()
            && !self.action.contains(" characters not shown]")
            && matches!(
                self.reason.as_str(),
                "secrets"
                    | "secretsLeaving"
                    | "sendsOut"
                    | "remoteCode"
                    | "rewritesHistory"
                    | "discardsWork"
                    | "disablesSafeguards"
                    | "destructive"
                    | "changesProject"
                    | "changesOutsideProject"
                    | "uncertain"
                    | "unavailable"
                    | "tooLong"
            )
    }
}

fn known_mode<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<PermissionMode>, D::Error> {
    Ok(serde_json::from_value(Value::deserialize(d)?).ok())
}

#[derive(Clone, Deserialize)]
pub struct SubagentPermission {
    pub row: LiveRow,
    pub persisted: Option<StoredRow>,
    pub name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PermissionDecision {
    AllowOnce,
    Deny,
}

/// Only a canonical permission card may be presented and answered as such.
pub fn permission_prompt(request: &Event) -> Result<(&str, &PermissionPrompt), TaskError> {
    let Event::Question {
        request_id,
        questions,
        ..
    } = request
    else {
        return Err(TaskError::InvalidQuestion);
    };
    let [card] = questions.as_slice() else {
        return Err(TaskError::InvalidQuestion);
    };
    let Some(prompt) = &card.permission else {
        return Err(TaskError::InvalidQuestion);
    };
    if request_id.is_empty()
        || card.id != "permission"
        || card.multi_select
        || !card
            .options
            .iter()
            .map(|o| o.label.as_str())
            .eq(["Allow once", "Deny"])
    {
        return Err(TaskError::InvalidQuestion);
    }
    Ok((request_id, prompt))
}

/// Invoke only for a deliberate selection on the still-current card, never
/// from keyboard input. The caller verifies account, grant, task and request
/// at activation and withholds Allow if the tool context is insufficient.
pub fn answer_permission(
    account: &str,
    request: &Event,
    decision: PermissionDecision,
) -> Result<Request<bool>, TaskError> {
    let (request_id, prompt) = permission_prompt(request)?;
    let choice = match decision {
        PermissionDecision::AllowOnce => {
            if !prompt.has_reviewable_action() {
                return Err(TaskError::InvalidDecision);
            }
            "Allow once"
        }
        PermissionDecision::Deny => "Deny",
    };
    Ok(answer(
        account,
        request_id,
        json!({"permission": {"answers": [choice]}}),
    ))
}

/// Ordinary questions are answered as one batch in displayed step order.
/// Never allow a free-form field to populate the reserved permission slot.
pub fn answer_question(
    account: &str,
    request: &Event,
    answers: &[Vec<String>],
) -> Result<Request<bool>, TaskError> {
    let Event::Question {
        request_id,
        questions,
        ..
    } = request
    else {
        return Err(TaskError::InvalidQuestion);
    };
    if request_id.is_empty() || questions.is_empty() || questions.len() != answers.len() {
        return Err(TaskError::InvalidQuestion);
    }
    let mut batch = Map::new();
    for (card, selection) in questions.iter().zip(answers) {
        if card.permission.is_some()
            || card.id.is_empty()
            || card.id == "permission"
            || batch.contains_key(&card.id)
        {
            return Err(TaskError::InvalidQuestion);
        }
        batch.insert(card.id.clone(), json!({"answers": selection}));
    }
    Ok(answer(account, request_id, Value::Object(batch)))
}

fn answer(account: &str, request_id: &str, batch: Value) -> Request<bool> {
    // The third positional argument is itself a JSON *string*. A true result
    // confirms delivery only. Refresh on false or loss, never replay an answer.
    let payload = json!({"answers": batch}).to_string();
    request(
        Method::AnswerQuestion,
        json!([account, request_id, payload]),
    )
}

/// Desktop sends an empty string for Skip. This is distinct from dismissing
/// the sheet, answering with empty fields, or denying a permission request.
pub fn skip_question(account: &str, request: &Event) -> Result<Request<bool>, TaskError> {
    let Event::Question {
        request_id,
        questions,
        ..
    } = request
    else {
        return Err(TaskError::InvalidQuestion);
    };
    if request_id.is_empty()
        || questions.is_empty()
        || questions
            .iter()
            .any(|q| q.id.is_empty() || q.id == "permission" || q.permission.is_some())
    {
        return Err(TaskError::InvalidQuestion);
    }
    Ok(super::request(
        Method::AnswerQuestion,
        json!([account, request_id, ""]),
    ))
}
