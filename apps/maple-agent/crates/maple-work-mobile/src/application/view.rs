//! Values crossing the UI boundary. The phone never receives the SDK, raw
//! host events, pairing grants, cursors, receipts or credentials in a view.
use crate::{
    AccountInfo, Computer, Issue,
    remote::{Details, Notice, PairState, Snapshot},
    tasks::{self, Event},
};

#[derive(uniffi::Enum)]
pub enum Intent {
    SignIn {
        email: String,
        password: String,
    },
    Register {
        email: String,
        password: String,
        confirmation: String,
    },
    Browser {
        login: std::sync::Arc<crate::BrowserSignIn>,
    },
    Restore,
    SignOut,
    Features {
        action: crate::remote::features::FeatureAction,
    },
    Maintenance {
        action: crate::remote::maintenance::UpdateAction,
    },
    Discover,
    Find {
        text: String,
        more: Option<String>,
    },
    OpenMatch {
        endpoint: String,
        task: String,
    },
    Nickname {
        endpoint: String,
        value: String,
    },
    Organize {
        action: super::Organize,
    },
    Connect {
        endpoint: String,
    },
    Pair {
        endpoint: String,
        code: String,
    },
    Forget {
        endpoint: String,
    },
    Computers,
    ThisPhone,
    AllPhoneChats,
    /// Select a local sidebar row, even when the detail is on a host.
    /// None selects the local compose draft. Never resolve this on a host.
    OpenPhoneChat {
        id: Option<String>,
    },
    Workspaces,
    OpenWorkspaceTask {
        workspace: u64,
        task: String,
    },
    NewWorkspaceTask {
        workspace: u64,
        project: String,
    },
    NewPhoneChat,
    PickPhoneFiles {
        chat: String,
        editor: u64,
        files: Vec<crate::documents::PhoneSource>,
    },
    PhoneFiles {
        chat: String,
    },
    OpenPhoneFile {
        chat: String,
        id: String,
    },
    RemovePhoneFile {
        chat: String,
        id: String,
    },
    ContinuePhone,
    RetryPhoneSave,
    DeletePhoneChat {
        id: String,
        confirmed: bool,
    },
    Reconnect,
    Refresh,
    Projects,
    MoreProjects,
    MoreTasks {
        root: String,
        active: bool,
    },
    OpenActivity {
        id: u64,
    },
    OpenTask {
        id: String,
    },
    /// Open an empty task with the host’s saved model, falling back to the picker.
    StartTask {
        project: String,
    },
    ChooseModel {
        project: Option<String>,
    },
    PickModel {
        model: String,
    },
    DismissPanel,
    Inspect,
    SkipQuestion {
        request: String,
    },
    ExpandRow {
        row: String,
    },
    ToolDetail {
        row: String,
    },
    Agents,
    StopChild {
        id: String,
    },
    ToggleIntegration {
        name: String,
        agent: bool,
        enabled: bool,
    },
    Ask {
        question: String,
    },
    ClearAside,
    Compact,
    Commands,
    InsertCommand {
        name: String,
    },
    ProjectTrust,
    SetTrust {
        path: String,
        trusted: bool,
    },
    Folder {
        action: super::FolderAction,
    },
    BeginEdit {
        id: String,
        revision: u64,
    },
    EndEdit {
        id: String,
    },
    EditQueued {
        id: String,
        revision: u64,
        text: String,
    },
    SetEffort {
        level: String,
    },
    Earlier,
    Newer,
    BackToLive,
    Attach {
        editor: u64,
        picked: Vec<std::sync::Arc<crate::remote::files::PickedFile>>,
    },
    DiscardFile {
        operation: String,
    },
    OpenFile {
        row: String,
        file: crate::remote::files::FileReference,
    },
    Submit {
        text: String,
        delivery: Delivery,
    },
    Stop {
        run: String,
    },
    RemoveQueued {
        id: String,
        revision: u64,
    },
    SteerQueued {
        id: String,
        run: String,
        revision: u64,
    },
    CheckDelivery,
    SetAccess {
        mode: Access,
        revision: u64,
        confirmed: bool,
    },
    Decide {
        request: String,
        allow: bool,
    },
    Answer {
        request: String,
        answers: Vec<Vec<String>>,
    },
}

#[derive(uniffi::Enum)]
pub enum Delivery {
    Send,
    Queue { run: String },
    Steer { run: String },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum Access {
    ReadOnly,
    Auto,
    FullAccess,
}

impl From<tasks::PermissionMode> for Access {
    fn from(mode: tasks::PermissionMode) -> Self {
        match mode {
            tasks::PermissionMode::Auto => Self::Auto,
            tasks::PermissionMode::ReadOnly => Self::ReadOnly,
            tasks::PermissionMode::FullAccess => Self::FullAccess,
        }
    }
}

impl From<Access> for tasks::PermissionMode {
    fn from(mode: Access) -> Self {
        match mode {
            Access::Auto => Self::Auto,
            Access::ReadOnly => Self::ReadOnly,
            Access::FullAccess => Self::FullAccess,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, uniffi::Enum)]
pub enum Stage {
    Restoring,
    Blocked,
    SignedOut,
    Computers,
    Connecting,
    Disconnected,
    Projects,
    Conversation,
    Suspended,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum PhoneNotice {
    Interrupted,
    Failed,
    Unsaved,
    Offline,
    Files,
    Limit,
}

#[derive(Clone, uniffi::Record)]
pub struct PhoneState {
    pub documents: Vec<crate::documents::PhoneDocument>,
    pub all_chats: bool,
    pub notice: Option<PhoneNotice>,
}

#[derive(Clone, uniffi::Record)]
pub struct WorkspaceHost {
    pub endpoint: String,
    pub id: u64,
    pub projects: Vec<crate::remote::WorkspaceProject>,
    /// Task IDs with a device draft outside the recent project rows.
    pub drafts: Vec<String>,
}

#[derive(Clone, uniffi::Record)]
pub struct WorkspaceState {
    pub hosts: Vec<WorkspaceHost>,
    pub compose_draft: bool,
    pub direct: bool,
    /// While away, only the summaries needed by the local sidebar. The
    /// full library and transcript remain off the remote connection.
    pub phone_recents: Vec<TaskSummary>,
}

#[derive(Clone, uniffi::Record)]
pub struct WorkState {
    pub workspace: WorkspaceState,
    pub phone: Option<PhoneState>,
    /// Single-use command target. Streaming text does not invalidate taps.
    pub ticket: u64,
    /// Reset native navigation and view-local caches on an account change.
    pub session_scope: u64,
    pub stage: Stage,
    pub dev_relay: bool,
    pub busy: bool,
    /// An in-memory view of the last foreground screen. It cannot issue
    /// commands, edit drafts, or access an account while we revalidate it.
    pub resuming: bool,
    pub account: Option<User>,
    pub computers: Vec<Peer>,
    pub connected: Vec<String>,
    pub matches: Option<super::Matches>,
    pub activity: Vec<super::ActivityItem>,
    pub selected: Option<Peer>,
    pub retrying: bool,
    pub projects: Vec<Project>,
    pub more_projects: bool,
    pub list: super::TaskList,
    pub preferences_unsaved: bool,
    pub chat: Option<Chat>,
    pub panel: Option<Panel>,
    pub issue: Option<Issue>,
    pub notice: Option<Notice>,
    pub unresolved: bool,
}

#[derive(Clone, uniffi::Record)]
pub struct User {
    pub services: Option<std::sync::Arc<crate::services::AccountServices>>,
    pub email: Option<String>,
    pub verified: bool,
}

impl From<&AccountInfo> for User {
    fn from(info: &AccountInfo) -> Self {
        Self {
            email: info.email.clone(),
            services: info.services.clone(),
            verified: info.email_verified(),
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct Peer {
    pub endpoint: String,
    pub name: String,
    pub suffix: String,
    pub pairing: PairState,
    pub listed: bool,
}

impl Peer {
    pub(super) fn new(host: &Computer, peers: &[Computer]) -> Self {
        Self {
            endpoint: host.endpoint().into(),
            name: host.name.clone(),
            suffix: host.suffix(peers).into(),
            pairing: host.state,
            listed: !host.remaining().is_zero(),
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct Project {
    pub root: String,
    pub name: String,
    pub can_create: bool,
    pub editable: bool,
    pub collapsed: bool,
    pub tasks: Vec<TaskSummary>,
    pub more_active: bool,
    pub more_settled: bool,
}

#[derive(Clone, uniffi::Record)]
pub struct TaskSummary {
    pub settled: bool,
    pub archived: bool,
    pub reopen: Option<String>,
    pub pinned: bool,
    pub draft: bool,
    pub project: String,
    pub id: String,
    pub title: String,
    pub model: Option<String>,
    pub working: bool,
    pub waiting: bool,
    pub updated_ms: i64,
}

impl TaskSummary {
    pub(super) fn new(task: &tasks::TaskSummary, state: &Snapshot) -> Self {
        Self::summary(task, Some(state))
    }

    pub(super) fn summary(task: &tasks::TaskSummary, state: Option<&Snapshot>) -> Self {
        let nav = state.map(|s| &s.navigation);
        let waiting = nav.is_some_and(|nav| {
            nav.pending_questions.iter().any(
                |q| matches!(q, Event::Question { session_id, .. } if session_id == &task.uuid),
            )
        });
        Self {
            settled: task.state == "settled",
            archived: task.state == "archived",
            reopen: state.and_then(|s| s.reopen_root(task)).map(str::to_owned),
            pinned: false,
            draft: false,
            project: project_name(task.project_display_name.as_deref(), &task.project_root),
            id: task.uuid.clone(),
            title: task.title.clone(),
            model: task.model.clone(),
            working: nav.is_some_and(|nav| nav.runtime_status.active_runs.contains_key(&task.uuid)),
            waiting,
            updated_ms: task.updated_ms,
        }
    }
}

pub(crate) fn project_name(name: Option<&str>, root: &str) -> String {
    name.filter(|s| !s.is_empty())
        .or_else(|| root.rsplit(['/', '\\']).find(|s| !s.is_empty()))
        .unwrap_or(root)
        .into()
}

impl Project {
    pub(super) fn new(group: &tasks::ProjectGroup, state: &Snapshot) -> Self {
        let project = &group.project;
        let name = project_name(project.display_name.as_deref(), &project.root);
        let tasks = group
            .tasks
            .iter()
            .map(|t| TaskSummary::new(t, state))
            .collect();
        Self {
            root: project.root.clone(),
            editable: !project.truncated && !state.unresolved,
            collapsed: false,
            name,
            tasks,
            can_create: !project.truncated && state.can_send && !state.unresolved,
            more_active: group.more.active.is_some(),
            more_settled: group.more.settled.is_some(),
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct Chat {
    pub id: String,
    pub project: String,
    /// An epoch change replaces the transcript, including scroll anchors.
    pub rows_epoch: i64,
    pub title: String,
    pub model: Option<String>,
    pub next_model: Option<String>,
    pub run: Option<String>,
    pub mode: Access,
    pub settings_revision: Option<u64>,
    pub can_send: bool,
    pub can_choose_model: bool,
    pub earlier: bool,
    pub history: Option<HistoryPosition>,
    pub editing: Option<String>,
    pub queue_revision: u64,
    pub queued: Vec<WaitingMessage>,
    pub review: Option<Review>,
    pub editor: u64,
    /// Presentation only. A native picker can survive a warm resume for
    /// this draft, but delivery always requires a fresh ticket and editor.
    pub draft_scope: u64,
    pub draft: String,
    pub attachments: Vec<crate::remote::files::DraftFile>,
    pub agents: Option<Vec<super::ActiveAgent>>,
    pub aside: Option<super::AnswerState>,
    pub compacting: bool,
}

#[derive(Clone, uniffi::Record)]
pub struct HistoryPosition {
    pub older: bool,
    pub newer: bool,
}

#[derive(Clone, uniffi::Record)]
pub struct WaitingMessage {
    pub id: String,
    pub preview: bool,
    pub text: String,
    pub attachments: bool,
}

#[derive(Clone, uniffi::Enum)]
pub enum Panel {
    PhoneFiles,
    Features {
        info: crate::remote::features::ComputerFeatures,
    },
    Maintenance {
        snapshot: std::sync::Arc<crate::remote::maintenance::UpdateSnapshot>,
    },
    Agents,
    FullOutput {
        reader: std::sync::Arc<crate::remote::OutputReader>,
    },
    PreviewTool {
        report: Option<super::ToolReport>,
    },
    Side {
        turns: Vec<super::Aside>,
    },
    Commands {
        choices: Vec<super::CommandChoice>,
    },
    Folders {
        page: super::DirectoryPage,
    },
    Trust {
        info: super::TrustInfo,
    },
    Preview {
        stream: std::sync::Arc<crate::remote::files::FileStream>,
    },
    Models {
        project: Option<String>,
        choices: Vec<String>,
        saved: Option<String>,
    },
    Details {
        info: Inspection,
    },
}

#[derive(Clone, uniffi::Record)]
pub struct Inspection {
    pub model: Option<String>,
    pub used: Option<i64>,
    pub capacity: Option<i64>,
    pub effort: Option<String>,
    pub levels: Vec<String>,
    pub integrations: Option<Vec<super::TaskSwitch>>,
}

impl From<&Details> for Inspection {
    fn from(details: &Details) -> Self {
        Self {
            model: details.model.clone(),
            used: details.usage.map(|(used, _)| used),
            capacity: details.usage.map(|(_, limit)| limit),
            effort: details.thinking.as_ref().map(|state| state.current.clone()),
            levels: details
                .thinking
                .as_ref()
                .map(|state| state.levels.clone())
                .unwrap_or_default(),
            integrations: details
                .integrations
                .as_ref()
                .map(|rows| rows.iter().map(super::TaskSwitch::from).collect()),
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct Review {
    pub id: String,
    pub kind: ReviewKind,
}

#[derive(Clone, uniffi::Enum)]
pub enum ReviewKind {
    Permission { prompt: Approval },
    Questions { cards: Vec<QuestionCard> },
    Unsupported,
}

#[derive(Clone, uniffi::Record)]
pub struct Approval {
    pub tool: String,
    pub action: String,
    pub reason: String,
    pub mode: Option<Access>,
    pub subagent: Option<String>,
    pub can_allow: bool,
    pub proposed_write: Option<String>,
}

#[derive(Clone, uniffi::Record)]
pub struct QuestionCard {
    pub header: String,
    pub prompt: String,
    pub multiple: bool,
    pub options: Vec<AnswerOption>,
}

#[derive(Clone, uniffi::Record)]
pub struct AnswerOption {
    pub label: String,
    pub detail: String,
}

impl Review {
    pub(super) fn current(state: &Snapshot) -> Option<Self> {
        let event = state.question()?;
        let Event::Question {
            request_id,
            questions,
            ..
        } = event
        else {
            return None;
        };
        let kind = if let Ok((_, prompt)) = tasks::permission_prompt(event) {
            ReviewKind::Permission {
                prompt: Approval {
                    tool: prompt.tool.clone(),
                    action: prompt.action.clone(),
                    reason: prompt.reason.clone(),
                    mode: prompt.mode.map(Access::from),
                    subagent: prompt.subagent.as_ref().map(|agent| agent.name.clone()),
                    can_allow: prompt.has_reviewable_action(),
                    proposed_write: state.proposed_write(request_id).map(str::to_owned),
                },
            }
        } else if !questions.is_empty()
            && questions.iter().all(|card| {
                card.permission.is_none() && !card.id.is_empty() && card.id != "permission"
            })
        {
            ReviewKind::Questions {
                cards: questions
                    .iter()
                    .map(|card| QuestionCard {
                        header: card.header.clone(),
                        prompt: card.question.clone(),
                        multiple: card.multi_select,
                        options: card
                            .options
                            .iter()
                            .map(|option| AnswerOption {
                                label: option.label.clone(),
                                detail: option.description.clone(),
                            })
                            .collect(),
                    })
                    .collect(),
            }
        } else {
            ReviewKind::Unsupported
        };
        Some(Self {
            id: request_id.clone(),
            kind,
        })
    }
}
