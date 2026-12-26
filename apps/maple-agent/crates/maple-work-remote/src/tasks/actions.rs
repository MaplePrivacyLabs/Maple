//! Account-bound v7 mutations. All synchronous failures here occur before
//! dispatch. A transport failure after dispatch has different recovery rules.
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    CatalogEntry, McpError, Method, PeerInfo, QueueSnapshot, Request, Session, TaskDetail,
    TimelineItem, request,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskError {
    UnsupportedSettings,
    MissingSettings,
    MissingModel,
    EmptyMessage,
    UnsupportedCommand,
    InvalidQuestion,
    InvalidDecision,
    InvalidTarget,
}

impl std::fmt::Display for TaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::UnsupportedSettings => "The computer does not confirm support for task settings.",
            Self::MissingSettings => "Refresh this task to confirm its settings.",
            Self::MissingModel => "This task has no confirmed model.",
            Self::EmptyMessage => "Enter a message.",
            Self::UnsupportedCommand => "Open this task on desktop to run a slash command.",
            Self::InvalidQuestion => "Refresh this task to check the question.",
            Self::InvalidTarget => "Refresh this task to check the current run and queue.",
            Self::InvalidDecision => "Review this action on the execution computer.",
        })
    }
}

impl std::error::Error for TaskError {}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum PermissionMode {
    ReadOnly,
    Auto,
    FullAccess,
}

#[derive(Clone, Deserialize)]
pub struct SettingsSnapshot {
    pub incarnation: String,
    pub revision: u64,
    pub settings: Settings,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    pub permission_mode: PermissionMode,
}

fn require_settings(peer: &PeerInfo) -> Result<(), TaskError> {
    if peer.supports_task_settings() {
        Ok(())
    } else {
        Err(TaskError::UnsupportedSettings)
    }
}

fn version<'a>(peer: &PeerInfo, task: &'a TaskDetail) -> Result<(&'a str, u64), TaskError> {
    require_settings(peer)?;
    task.store_incarnation
        .as_deref()
        .filter(|s| !s.is_empty())
        .zip(task.session.config_revision)
        .ok_or(TaskError::MissingSettings)
}

/// Intent is fixed at the tap. Steering never targets an unspecified run.
/// A queued steering operation moves the host's existing message by ID
/// without replacing its text, even if somebody has since edited it.
#[derive(Clone, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum MessageAction {
    Send,
    Enqueue,
    Steer { run_id: String },
    EditQueued { queue_id: String },
    SteerQueued { run_id: String, queue_id: String },
}

fn queued(detail: &TaskDetail, id: &str) -> bool {
    !id.is_empty()
        && detail
            .queue
            .items
            .iter()
            .any(|item| item.session_id == detail.session.id && item.queue_id == id)
}

/// Desktop queue holds are scoped to a single chip and pause automatic
/// promotion. Keep the original target even if a later snapshot changes.
pub struct QueueHold {
    account: String,
    task: String,
    id: String,
    message: String,
    revision: u64,
}

impl QueueHold {
    pub fn new(account: &str, detail: &TaskDetail, id: &str) -> Result<Self, TaskError> {
        let item = detail
            .queue
            .items
            .iter()
            .find(|v| !id.is_empty() && v.queue_id == id && v.session_id == detail.session.id)
            .ok_or(TaskError::InvalidTarget)?;
        Ok(Self {
            account: account.to_owned(),
            task: item.session_id.clone(),
            id: id.to_owned(),
            message: item.message_id.clone(),
            revision: detail.queue.revision,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn matches(&self, item: &super::QueuedMessage) -> bool {
        self.task == item.session_id && self.id == item.queue_id && self.message == item.message_id
    }

    pub fn current(&self, detail: &TaskDetail) -> bool {
        self.task == detail.session.id
            && self.revision == detail.queue.revision
            && detail.queue.items.iter().any(|item| self.matches(item))
    }

    pub fn begin(&self) -> Request<()> {
        request(
            Method::BeginQueuedMessageEdit,
            json!([self.account, self.task, self.id]),
        )
    }

    /// A page can contain only a preview. Never submit that text as an edit.
    pub fn full(&self) -> Request<super::QueuedMessage> {
        request(
            Method::QueuedMessage,
            json!([self.account,{"task":self.task,"queueId":self.id}]),
        )
    }

    pub fn end(&self) -> Request<()> {
        request(
            Method::EndQueuedMessageEdit,
            json!([self.account, self.task, self.id]),
        )
    }
}

pub fn cancel_queued_message(
    account: &str,
    detail: &TaskDetail,
    queue_id: &str,
) -> Result<Request<QueueSnapshot>, TaskError> {
    if !queued(detail, queue_id) {
        return Err(TaskError::InvalidTarget);
    }
    Ok(request(
        Method::CancelQueuedMessage,
        json!([account, detail.session.id, queue_id]),
    ))
}

/// Capture the original operation ID and confirmed settings *before* dispatch.
/// The caller owns the protected journal, same-grant checks and pending state.
/// A busy host can queue an ordinary send. Do not infer delivery from admission.
pub fn send_message(
    account: &str,
    peer: &PeerInfo,
    detail: &TaskDetail,
    send_id: Uuid,
    text: &str,
    catalog: Option<&CatalogEntry>,
) -> Result<Request<SendDecision>, TaskError> {
    prepare_message(
        account,
        peer,
        detail,
        send_id,
        Message {
            text,
            attachments: &[],
            action: &MessageAction::Send,
            catalog,
            next_model: None,
        },
    )
}

/// The model and catalog are selected together. Changing a model applies
/// only to a new turn. A queued or steered message joins the existing model.
pub struct Message<'a> {
    pub text: &'a str,
    pub attachments: &'a [String],
    pub action: &'a MessageAction,
    pub next_model: Option<&'a str>,
    pub catalog: Option<&'a CatalogEntry>,
}

pub fn prepare_message(
    account: &str,
    peer: &PeerInfo,
    detail: &TaskDetail,
    send_id: Uuid,
    message: Message<'_>,
) -> Result<Request<SendDecision>, TaskError> {
    let (incarnation, revision) = version(peer, detail)?;
    let Message {
        text,
        attachments,
        action,
        catalog,
        next_model,
    } = message;
    if next_model.is_some() && (!matches!(action, MessageAction::Send) || catalog.is_none()) {
        return Err(TaskError::InvalidTarget);
    }
    let model = next_model
        .or(detail.session.model.as_deref())
        .filter(|m| !m.trim().is_empty())
        .ok_or(TaskError::MissingModel)?;
    let (steer, queue_id) = match action {
        MessageAction::Send | MessageAction::Enqueue => (false, None),
        MessageAction::Steer { run_id } if !run_id.is_empty() => (true, None),
        MessageAction::EditQueued { queue_id }
            if !text.trim().is_empty() && queued(detail, queue_id) =>
        {
            (false, Some(queue_id))
        }
        MessageAction::SteerQueued { run_id, queue_id }
            if !run_id.is_empty() && text.is_empty() && queued(detail, queue_id) =>
        {
            (true, Some(queue_id))
        }
        _ => return Err(TaskError::InvalidTarget),
    };
    let first = text.split_whitespace().next().unwrap_or_default();
    if attachments.len() > super::files::MAX_FILES
        || (!attachments.is_empty() && queue_id.is_some())
        || attachments
            .iter()
            .enumerate()
            .any(|(i, a)| !super::files::valid_id(a) || attachments[..i].contains(a))
    {
        return Err(TaskError::InvalidTarget);
    }
    if first.is_empty() && queue_id.is_none() && attachments.is_empty() {
        return Err(TaskError::EmptyMessage);
    }
    // Only expanded prompts reach the guarded envelope. In particular a
    // side question must never fall through into the normal conversation.
    if first
        .strip_prefix('/')
        .is_some_and(|token| !token.is_empty() && !token.contains('/'))
    {
        return Err(TaskError::UnsupportedCommand);
    }
    let mut call = request(
        Method::SendMessage,
        json!([account, {
            "sessionId": detail.session.id, "text": text, "model": model,
            "contextLimit": catalog.and_then(|entry| entry.context_window),
            "visionCapable": catalog.and_then(|entry| entry.vision).unwrap_or(false),
            "steer": steer, "queueId": queue_id, "attachments": attachments, "action": action,
            "expectedSettings": {
                "incarnation": incarnation, "revision": revision,
                "permissionMode": detail.session.permission_mode
            }
        }]),
    );
    call.send_id = Some(send_id.to_string());
    Ok(call)
}

/// The UUID is the entire request body. There is no send_id header on recovery.
/// This operation seals a missing receipt against late admission. A Missing
/// result is meaningful only on the same host, account and continuous store.
pub fn resolve_send(peer: &PeerInfo, send_id: Uuid) -> Result<Request<SendOutcome>, TaskError> {
    require_settings(peer)?;
    Ok(request(
        Method::ResolveSend,
        Value::String(send_id.to_string()),
    ))
}

/// Pending is unresolved. Interrupted is terminal but the effect may be unknown.
/// A decode failure or unconfirmed reply also leaves uncertainty. Never replay Send.
#[derive(Clone, Deserialize)]
pub enum SendOutcome {
    Missing,
    Pending,
    Interrupted,
    Finished(Result<SendDecision, String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SendDisposition {
    Started,
    Queued,
    Steered,
    UpdatedQueued,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SendRejectionReason {
    SettingsMismatch,
    IncarnationMismatch,
}

#[derive(Clone)]
pub enum SendDecision {
    Admitted {
        run_id: String,
        disposition: SendDisposition,
        queue_id: Option<String>,
    },
    Rejected {
        reason: SendRejectionReason,
        current: SettingsSnapshot,
    },
}

impl<'de> Deserialize<'de> for SendDecision {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(
            tag = "status",
            rename_all = "camelCase",
            rename_all_fields = "camelCase"
        )]
        enum Tagged {
            Admitted {
                run_id: String,
                disposition: SendDisposition,
                queue_id: Option<String>,
            },
            Rejected {
                reason: SendRejectionReason,
                current: SettingsSnapshot,
            },
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Decision {
            Legacy(String),
            Current(Tagged),
        }
        let (run_id, disposition, queue_id) = match Decision::deserialize(deserializer)? {
            Decision::Legacy(id) => (id, SendDisposition::Started, None),
            Decision::Current(Tagged::Admitted {
                run_id,
                disposition,
                queue_id,
            }) => (run_id, disposition, queue_id),
            Decision::Current(Tagged::Rejected { reason, current }) => {
                return Ok(Self::Rejected { reason, current });
            }
        };
        if run_id.is_empty() {
            return Err(serde::de::Error::custom("missing run identity"));
        }
        Ok(Self::Admitted {
            run_id,
            disposition,
            queue_id,
        })
    }
}

/// Always identify a specific task. Sending a null task changes the host's
/// default for new tasks, which is a different desktop control.
pub fn set_thinking_level(
    account: &str,
    task: &str,
    model: &str,
    level: &str,
) -> Request<super::ThinkingState> {
    request(
        Method::SetThinkingLevel,
        json!([account, task, model, level]),
    )
}

pub fn cancel_run(account: &str, run_id: &str) -> Request<()> {
    request(Method::CancelRun, json!([account, run_id]))
}

#[derive(Clone, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SettingsUpdate {
    Applied {
        snapshot: SettingsSnapshot,
        session: Session,
    },
    Conflict {
        reason: SettingsConflict,
        current: SettingsSnapshot,
        session: Session,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsConflict {
    RevisionConflict,
    IncarnationMismatch,
}

#[derive(Clone, Deserialize)]
pub struct SettingsResolution {
    pub snapshot: SettingsSnapshot,
    pub session: Session,
    pub retired: bool,
}

pub fn update_task_settings(
    account: &str,
    peer: &PeerInfo,
    detail: &TaskDetail,
    operation_id: Uuid,
    mode: PermissionMode,
) -> Result<Request<SettingsUpdate>, TaskError> {
    let (incarnation, revision) = version(peer, detail)?;
    Ok(request(
        Method::UpdateTaskSettings,
        json!([account, {
            "sessionId": detail.session.id, "operationId": operation_id.to_string(),
            "expectedIncarnation": incarnation, "baseRevision": revision,
            "patch": {"permissionMode": mode}
        }]),
    ))
}

/// Retire the *original* base revision after a lost write. Using a newly
/// fetched revision here would retire somebody else's later edit.
pub fn resolve_task_settings_change(
    account: &str,
    peer: &PeerInfo,
    original: &TaskDetail,
    operation_id: Uuid,
) -> Result<Request<SettingsResolution>, TaskError> {
    let (incarnation, revision) = version(peer, original)?;
    Ok(request(
        Method::ResolveTaskSettingsChange,
        json!([account, {
            "sessionId": original.session.id, "operationId": operation_id.to_string(),
            "expectedIncarnation": incarnation, "lostBaseRevision": revision
        }]),
    ))
}

/// Creation uses the host's integration defaults, has no send receipt and must
/// not be replayed. Reopen the returned task for guarded settings before Send.
pub fn create_session(
    account: &str,
    project_root: &str,
    model: Option<&str>,
    catalog: Option<&CatalogEntry>,
) -> Request<CreatedSession> {
    request(
        Method::CreateSession,
        json!([account, {
            "projectRoot": project_root, "title": null, "model": model,
            "contextLimit": catalog.and_then(|entry| entry.context_window), "mcpServerNames": null
        }]),
    )
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedSession {
    pub session: Session,
    #[serde(default)]
    pub timeline_revision: u64,
    pub timeline: Vec<TimelineItem>,
    pub queue: QueueSnapshot,
    pub mcp_errors: Vec<McpError>,
}
