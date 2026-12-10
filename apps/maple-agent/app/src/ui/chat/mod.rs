//! The agent chat surface: session sidebar, streaming transcript with tool
//! calls, questions, and the composer. Pure consumer of the backend
//! facade + event stream.

use crate::ui::motion::HoverBg as _;
use crate::ui::task::Failure as UiFailure;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use gpui::{
    AppContext, Div, Entity, EntityInputHandler, EventEmitter, Focusable, Render, SharedString,
    Window, div, prelude::*, px,
};
use maple_agent::agent::{
    AgentCreateSessionRequest, AgentIntegration, AgentIntegrationAvailability,
    AgentIntegrationBackend, AgentMcpServer, AgentMcpTransport, AgentPermissionMode,
    AgentProjectTrustStatus, AgentQueuedMessage, AgentSendMessageRequest, AgentServiceEvent,
    AgentSessionIntegrationKind, AgentSessionMcpServer, AgentSessionSummary, AgentSlashCommand,
    AgentSubagent, AgentTaskState, AgentThinkingState, AgentTimelineItem, CatalogEntry,
    RecentProjectRoot, SideQuestionEvent, ThinkingLevel,
};

use crate::backend::{AgentBackend, PendingQuestion};
use crate::ui::i18n::{MessageCache, UiText, tr, tr_args};
use crate::ui::icons::{icon, spinner};
use crate::ui::markdown;
use crate::ui::motion;
use crate::ui::popup::{Menu, MenuItem, Placement, Popup};
use crate::ui::rich_text::{self, RenderCtx};
use crate::ui::settings::{OpenSettingsSection, Section};
use crate::ui::text_input::TextInput;
use crate::ui::theme;
use crate::ui::titlebar;
use crate::ui::widgets;

mod cache;
mod changes;
mod commands;
mod composer;
mod composer_frame;
pub(crate) mod computers;
use computers::{Computer, Destination, Navigate, NavigationChanged};
mod attachments;
mod dialogs;
mod drafts;
mod effort;
mod feedback;
mod navigation;
mod paging;
mod project_folder;
mod queue;
mod sending;
mod sidebar;
mod speech;
mod staging;
mod step;
mod summaries;
mod task_files;
#[cfg(test)]
mod tests;
mod thinking;
mod transcript;
mod turn;
#[cfg(test)]
mod upload_tests;
mod uploads;

use self::cache::{DerivedCache, INLINE_PARSE_LIMIT, MarkdownCache, MarkdownKind};
use self::commands::ChatCommand;
use self::composer::{SideQuestionPanel, SlashEntry, slash_entries_for};
use self::navigation::ApplicationVimState;
#[cfg(test)]
use self::sidebar::SessionActivity;
use self::sidebar::{Sidebar, SidebarEvent, TaskActivity, session_summary_eq};
use self::transcript::{
    ActiveSubagent, PlanEntry, PlanStatus, plan_entries, plan_finished, render_question_card,
};

gpui::actions!(
    chat,
    [
        ChatEscape,
        ChooseProject,
        CopySelection,
        FocusSearch,
        NewTask,
        NextTask,
        OpenAppSettings,
        PreviousTask,
        SelectAllTranscript,
        ToggleArchived,
        ToggleSidebar,
    ]
);

/// Answer the question card with one of its numbered options.
#[derive(Clone, Debug, Default, PartialEq, gpui::Action)]
#[action(namespace = chat, no_json)]
pub struct PickQuestionOption {
    /// Zero-based position in the option list.
    pub index: usize,
}

pub struct LoggedOut;

pub(crate) struct SignOutFailed {
    pub(crate) user_id: String,
    pub(crate) message: String,
}

/// Emitted when the user opens app settings from the chat header.
pub struct OpenSettings;

/// A queued message pulled into the composer; it keeps its place in the
/// queue until the edit is sent or discarded.
#[derive(Debug, Clone)]
struct QueueEdit {
    queue_id: String,
    /// The composer text before the edit began, restored afterwards.
    draft: String,
}

/// Width of the task sidebar. Settings' navigation takes the same column,
/// so the pane and its title stay put when Settings opens.
pub(crate) const SIDEBAR_WIDTH: gpui::Pixels = px(300.);
/// Width of the rail that stands in for the sidebar while it is collapsed.
const SIDEBAR_RAIL_WIDTH: gpui::Pixels = px(48.);

/// Where the header's toolbar starts, from the window's left edge, as the
/// sidebar goes from collapsed (0) to expanded (1). Beside traffic lights
/// it stays put at `titlebar::TRAFFIC_LIGHT_TOOLBAR_LEFT`, which Settings'
/// Back shares.
/// Without them the Maple logo holds the top row's corner, and the
/// toolbar follows it at its own 4 px button gap: after the rail's mark
/// button, or after the wordmark with the same padding, on a whole pixel.
fn header_toolbar_left(sidebar_expansion: f32) -> gpui::Pixels {
    if titlebar::TRANSPARENT_TITLEBAR {
        return titlebar::TRAFFIC_LIGHT_TOOLBAR_LEFT;
    }
    let padding = (titlebar::SIDEBAR_ROW_HEIGHT - sidebar::WORDMARK_HEIGHT) / 2.;
    let mark = sidebar::WORDMARK_LEFT - padding + titlebar::SIDEBAR_ROW_HEIGHT;
    let wordmark = sidebar::WORDMARK_LEFT
        + crate::ui::icons::wordmark_width(sidebar::WORDMARK_HEIGHT)
        + padding;
    (mark + (wordmark - mark) * sidebar_expansion + px(4.)).round()
}
/// Reading width shared by the transcript and the composer; they must
/// stay in one column.
const CONTENT_WIDTH: gpui::Pixels = px(900.);

fn notification_body(
    details_enabled: bool,
    generic: &str,
    details: impl FnOnce() -> String,
) -> String {
    if details_enabled {
        details()
    } else {
        generic.to_owned()
    }
}

#[cfg(test)]
mod notification_policy_tests {
    use super::notification_body;

    #[test]
    fn private_notifications_never_evaluate_sensitive_content() {
        assert_eq!(
            notification_body(false, "Open Maple to respond.", || {
                panic!("question text must not be read for a private notification")
            }),
            "Open Maple to respond."
        );
        assert_eq!(
            notification_body(false, "A task finished.", || {
                panic!("task title must not be read for a private notification")
            }),
            "A task finished."
        );
    }

    #[test]
    fn opted_in_notifications_use_the_detailed_body() {
        assert_eq!(
            notification_body(true, "A task finished.", || "“Example” finished".into()),
            "“Example” finished"
        );
    }
}

/// How long a notice stays before it clears itself.
const NOTICE_TTL: std::time::Duration = std::time::Duration::from_secs(8);
/// How long the plan card stays after its last item is checked off live,
/// so the final check is seen before the card goes.
const PLAN_DONE_HOLD: std::time::Duration = std::time::Duration::from_millis(1500);
/// The plan and its extra credits are read again when the person comes
/// back to the chat (from Settings, or from the browser after buying
/// credits), unless the last reading is newer than this.
const PLAN_RETURN_REFRESH: std::time::Duration = std::time::Duration::from_secs(30);

const COMPOSER_PLACEHOLDER: &str = "chat-composer-placeholder";
/// Between turns of a task: the next message continues the conversation.
const REPLY_PLACEHOLDER: &str = "chat-composer-placeholder-reply";
/// While a turn runs: a message waits for the next turn.
const QUEUE_PLACEHOLDER: &str = "chat-composer-placeholder-queue";
const SIDE_THREAD_PLACEHOLDER: &str = "chat-side-thread-placeholder";
const QUEUE_EDIT_PLACEHOLDER: &str = "chat-queue-edit-placeholder";
/// Sent prompts kept for Up/Down recall.
const PROMPT_HISTORY_LIMIT: usize = 50;
/// Gap between two repaints of the subagent card, which shows a live
/// elapsed time. It runs only while a subagent works.
const SUBAGENT_TICK: std::time::Duration = std::time::Duration::from_secs(1);

use self::attachments::DraftAttachment;

/// Shared read-only state the transcript rows render from.
struct TranscriptCtx<'a> {
    messages: &'a MessageCache,
    local_error_text: &'a HashMap<String, UiText>,
    markdown_cache: &'a MarkdownCache,
    derived: &'a DerivedCache,
    attachment_images: &'a HashMap<String, Arc<gpui::Image>>,
    /// Pictures handed to GPUI to draw, so a release frees only what GPUI
    /// decoded.
    drawn_pictures: &'a std::cell::RefCell<HashSet<usize>>,
    /// Pixel size of loaded pictures, read from their headers off the UI thread.
    attachment_dimensions: &'a HashMap<String, (u32, u32)>,
    attachment_previews: &'a HashMap<String, Arc<gpui::Image>>,
    attachment_failures: &'a HashSet<String>,
    chat: &'a gpui::WeakEntity<ChatScreen>,
    tool_summaries: &'a HashMap<String, SharedString>,
    render: &'a RenderCtx,
    /// Message being spoken, if any.
    speech: Option<&'a SpeechState>,
    /// The account can use text-to-speech.
    speech_available: bool,
    /// One-based position of the row and the row count, for
    /// assistive technology ("message 4 of 17").
    position: (usize, usize),
    /// How far the row's just-opened details are through fading in; 1 at
    /// rest.
    reveal: f32,
    /// For a step: whether the thread's rail runs on to the steps drawn
    /// right above and below it.
    rail: step::Rail,
    /// For a tool call the user was asked to allow: where that stands.
    asked: Option<step::Asked>,
    /// For the reply that ends a turn: the files the turn changed.
    changes: Option<changes::ReplyChanges<'a>>,
}

/// Text-to-speech progress for one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpeechState {
    pub item_id: String,
    /// False while the first chunk is still being synthesized.
    pub playing: bool,
}

/// The side question `text` asks, if it is one: `/btw` and its question,
/// or, while the side thread is open, any draft but a `/` command or path.
/// The round button and the send path both ask this, so the button never
/// says Send for a draft that queues behind the run.
fn side_question(text: &str, side_thread_open: bool) -> Option<&str> {
    let text = text.trim();
    match text.strip_prefix("/btw") {
        Some(rest) if rest.is_empty() || rest.starts_with(char::is_whitespace) => Some(rest.trim()),
        _ if side_thread_open && !text.starts_with('/') => Some(text),
        _ => None,
    }
}

/// What the notice says when the host turns a compaction down. A task with
/// nothing old enough to summarize yet is not a failure: `/compact` can be
/// asked on a task of any length. Nor is one compacting already, as at
/// another window's request. A host from before
/// the codes says the first in English alone.
fn compaction_refused_notice(failure: UiFailure) -> UiText {
    match failure {
        UiFailure::Host(host) if host.code == "nothing-to-compact" => {
            UiText::key("chat-nothing-to-compact")
        }
        UiFailure::Host(host) if host.code == "already-compacting" => {
            UiText::key("chat-already-compacting")
        }
        // The legacy path (these two arms), for hosts that predate the nothing-to-compact code.
        UiFailure::Host(host)
            if host.code == "unknown"
                && host.message == maple_agent::agent::NOTHING_TO_COMPACT_ERROR =>
        {
            UiText::key("chat-nothing-to-compact")
        }
        UiFailure::Backend(message) if message == maple_agent::agent::NOTHING_TO_COMPACT_ERROR => {
            UiText::key("chat-nothing-to-compact")
        }
        failure => UiText::context("chat-compaction-failed", "message", failure.into()),
    }
}

/// The key that picks option `index` of a question as the keymap has it
/// now, or nothing when the user unbound it.
fn question_key_label(index: usize, window: &Window) -> SharedString {
    window
        .highest_precedence_binding_for_action(&PickQuestionOption { index })
        .map(|binding| {
            binding
                .keystrokes()
                .iter()
                .map(|stroke| stroke.display(crate::keymap::host_os()).to_string())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default()
        .into()
}

#[derive(Default)]
pub(super) struct QuestionSelection {
    cursor: Option<usize>,
    picked: BTreeSet<usize>,
}

/// The paired computer a new task would run on, as the project chip shows it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ProjectComputer {
    name: SharedString,
    /// The chip's accessible name: "computer · folder".
    caption: SharedString,
    /// Whether the name may shorten to make room for the folder. A short
    /// name never does; a long one keeps its first several letters.
    shortens: bool,
}

impl ProjectComputer {
    /// Names up to this long are shown whole.
    const WHOLE_NAME_CHARS: usize = 10;

    pub(super) fn new(name: SharedString, project: &str) -> Self {
        Self {
            caption: format!("{name} · {project}").into(),
            shortens: name.chars().count() > Self::WHOLE_NAME_CHARS,
            name,
        }
    }
}

/// The chat's popup menus. One is open at a time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum ChatPopup {
    /// A new task's project menu, from the chip above the composer.
    Project,
    /// The model chip's panel: the models a task can use, and under them
    /// the selected model's effort slider. `/model` opens it too.
    Model,
    Integrations,
    /// The permission modes: a conversation's frame, or a new task's token.
    Mode,
    /// A new task's `+`: permissions, integrations and attach.
    Add,
    /// A conversation's `+`: attach files or images.
    Attach,
    Settings,
    /// The transcript's right-click menu, at a window position.
    Transcript(gpui::Point<gpui::Pixels>),
}

/// What the composer asked for while no task existed. The first send
/// creates the task and then runs this against it. The composer keeps
/// showing the text meanwhile; it clears when the send goes out.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FirstSend {
    /// Plain text (with the staged attachments) for the new task.
    Message { text: String, steer: bool },
    /// A `/command` that needs a task, as typed.
    Command(String),
    /// A `/btw` question for the new task.
    SideQuestion(String),
}

impl FirstSend {
    /// The message as it was typed, for the composer and the history.
    fn text(&self) -> String {
        match self {
            FirstSend::Message { text, .. } | FirstSend::Command(text) => text.clone(),
            FirstSend::SideQuestion(question) => format!("/btw {question}"),
        }
    }

    fn steer(&self) -> bool {
        matches!(self, FirstSend::Message { steer: true, .. })
    }
}

/// An integration toggled on the draft, applied once the task exists.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DraftMcpChange {
    name: String,
    kind: AgentSessionIntegrationKind,
    enabled: bool,
}

struct ProjectMcpSave {
    root: String,
    name: String,
    enabled: bool,
}

/// The task's mode as a skill was invoked or a message with files was
/// sent, which it goes under (`ChatScreen::sent_mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SentMode {
    mode: Option<AgentPermissionMode>,
    /// The connection the mode was heard on (`HostRecovery::epoch`).
    epoch: u64,
    /// The number the computer had given the task's mode on `epoch`, if
    /// it numbers them: for a skill, any change heard since keeps it
    /// unsent, even one back to the same mode.
    revision: Option<u64>,
}

/// Why something sent under a task's mode waits unsent
/// (`ChatScreen::mode_held`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModeHeld {
    /// The task's mode changed since.
    Changed,
    /// After a reconnect, a computer that numbers its modes has not yet
    /// reported the task's.
    Unconfirmed,
}

/// A step that waited behind a mode change when the connection ended. It
/// goes once the recovery's snapshot reports the task's mode
/// (`ChatScreen::send_carried_picks`).
#[derive(Clone, Copy, Debug)]
struct CarriedPick {
    mode: AgentPermissionMode,
    /// When the chip began showing a change on its way (`ModeSave::since`).
    since: std::time::Instant,
}

/// A task's permission-mode change on its way to the host. The host applies
/// each change in its own call, so steps made meanwhile wait in `next`: a
/// later step must never land before an earlier one.
struct ModeSave {
    /// The task's mode before `sent`.
    before: AgentPermissionMode,
    sent: AgentPermissionMode,
    next: Option<AgentPermissionMode>,
    /// The connection `sent` went out on (`HostRecovery::epoch`). Its
    /// answer, if it comes after a reconnect, only ends it: mode numbers
    /// start over with the snapshot, which is the computer's word.
    epoch: u64,
    /// The number the computer had given the task's mode on `epoch` as
    /// `sent` went out, if it numbers them: made, `sent` has a higher one.
    revision: Option<u64>,
    /// For a host that does not number its mode changes: an event of the
    /// host's reported `sent` while it was on its way. Events come in the
    /// host's order, the change's own among them, so until one does, every
    /// event heard is older than the change.
    reported: bool,
    /// When the chip began showing a change on its way, kept across the
    /// steps that follow, for its spinner's delay (`mode_spinner_due`).
    since: std::time::Instant,
}

/// A mode change whose answer was lost, as `ModeSave` held it.
#[derive(Clone, Copy, Debug)]
struct LostModeChange {
    before: AgentPermissionMode,
    sent: AgentPermissionMode,
    epoch: u64,
    revision: Option<u64>,
}

/// A task whose last mode change went unanswered and may have been made
/// (`mode_save_uncertain`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UnconfirmedMode {
    /// The number of the read of the task's mode that settles it.
    read: u64,
    /// The mode the change asked for, which the task may have.
    sent: AgentPermissionMode,
    /// The connection the change went out on (`HostRecovery::epoch`).
    epoch: u64,
    /// The number of the task's mode as the change went out, from a host
    /// that numbers them (`ModeSave::revision`).
    revision: Option<u64>,
}

/// The newest mode a task's computer has reported, and the number it gave
/// that change (`AgentSessionSummary::permission_mode_revision`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HostMode {
    revision: u64,
    mode: AgentPermissionMode,
}

/// What a task's mode chip shows: the mode picked and, while a change to
/// it is on its way, the mode the task still has, which its computer keeps
/// enforcing until the change lands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ModeChip {
    pub(super) mode: AgentPermissionMode,
    pub(super) still_applies: Option<AgentPermissionMode>,
    /// A step on its way ahead of the one picked that allows more than
    /// `still_applies`: the computer may apply it before the pick lands.
    pub(super) may_apply: Option<AgentPermissionMode>,
}

/// Which of two modes lets a task do more without asking.
fn more_permissive(one: AgentPermissionMode, other: AgentPermissionMode) -> AgentPermissionMode {
    let rank = |mode| match mode {
        AgentPermissionMode::ReadOnly => 0,
        AgentPermissionMode::Auto => 1,
        AgentPermissionMode::FullAccess => 2,
    };
    if rank(other) > rank(one) { other } else { one }
}

/// A mode change failed without the host saying no: its answer was lost
/// after the request may have reached the host, as when the connection
/// drops or a reply times out, so the host may have made the change. A
/// refusal the host or this computer coded did not make it.
fn mode_save_uncertain(failure: &UiFailure) -> bool {
    match failure {
        UiFailure::Host(host) => {
            matches!(host.code.as_str(), "unknown" | "host-disconnected-retry")
        }
        UiFailure::Backend(_) | UiFailure::Cancelled(_) => true,
        UiFailure::Local(..) => false,
        UiFailure::Context { inner, .. } => mode_save_uncertain(inner),
    }
}

/// The notice of a skill kept unsent for its task's mode, with its command
/// back in the composer (`restored`) or kept to recall.
pub(super) fn skill_held_notice(held: ModeHeld, restored: bool) -> &'static str {
    match (held, restored) {
        (ModeHeld::Changed, true) => "chat-skill-mode-changed-restored",
        (ModeHeld::Changed, false) => "chat-skill-mode-changed-retained",
        (ModeHeld::Unconfirmed, true) => "chat-skill-mode-unconfirmed-restored",
        (ModeHeld::Unconfirmed, false) => "chat-skill-mode-unconfirmed-retained",
    }
}

/// What the composer shows that a task just created does not have yet.
/// Applied before the first send.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NewSessionChanges {
    mode: Option<AgentPermissionMode>,
    mcp: Vec<DraftMcpChange>,
}

impl NewSessionChanges {
    fn is_empty(&self) -> bool {
        self.mode.is_none() && self.mcp.is_empty()
    }
}

/// The row the draft's integrations chip shows for a configured MCP
/// server: what a new task would start with.
fn draft_mcp_row(server: AgentMcpServer) -> AgentSessionMcpServer {
    AgentSessionMcpServer {
        display_name: server.name.clone(),
        name: server.name,
        kind: AgentSessionIntegrationKind::Mcp,
        description: server.description,
        transport: match server.transport {
            AgentMcpTransport::Stdio { .. } => "stdio",
            AgentMcpTransport::StreamableHttp { .. } => "streamable_http",
            AgentMcpTransport::Acp { .. } => "acp",
        }
        .to_string(),
        enabled: server.enabled,
        available: true,
    }
}

/// The curated CUA integration's id, which is also the name the runtime
/// reads it under in a create request's server list.
const CUA_DRIVER_ID: &str = "cua-driver";

/// A name reduced to what the runtime keys servers by, so every spelling
/// of the CUA integration a configured server may carry matches its card.
fn integration_key(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_custom_mcp(name: &str, kind: AgentSessionIntegrationKind) -> bool {
    kind == AgentSessionIntegrationKind::Mcp
        && integration_key(name) != integration_key(CUA_DRIVER_ID)
}

fn same_integration(
    name: &str,
    kind: AgentSessionIntegrationKind,
    other_name: &str,
    other_kind: AgentSessionIntegrationKind,
) -> bool {
    kind == other_kind
        && (name == other_name
            || (kind == AgentSessionIntegrationKind::Mcp
                && !is_custom_mcp(name, kind)
                && !is_custom_mcp(other_name, other_kind))
            || (is_custom_mcp(name, kind)
                && is_custom_mcp(other_name, other_kind)
                && AgentMcpServer::key_for_name(name) == AgentMcpServer::key_for_name(other_name)))
}

/// The rows the draft's integrations chip shows: what a new task would
/// start with, laid out as the runtime lays out a task's rows. The
/// configured servers come first (a custom one spelled like the CUA
/// integration is shadowed by it, as at creation); then the external
/// agents enabled in Settings, on by default; then the CUA integration,
/// on when it is the default for new tasks.
fn draft_mcp_rows(
    servers: Vec<AgentMcpServer>,
    integrations: &[AgentIntegration],
) -> Vec<AgentSessionMcpServer> {
    let cua = integrations.iter().find(|card| card.id == CUA_DRIVER_ID);
    let mut rows: Vec<AgentSessionMcpServer> = servers
        .into_iter()
        .filter(|server| {
            cua.is_none() || integration_key(&server.name) != integration_key(CUA_DRIVER_ID)
        })
        .map(draft_mcp_row)
        .collect();
    rows.extend(
        integrations
            .iter()
            .filter(|card| card.is_external_agent() && card.enabled_for_new_tasks)
            .map(|card| AgentSessionMcpServer {
                name: card.id.clone(),
                kind: AgentSessionIntegrationKind::ExternalAgent,
                display_name: card.name.clone(),
                description: card.description.clone(),
                transport: "external_agent".to_string(),
                enabled: true,
                available: card.availability == AgentIntegrationAvailability::Available,
            }),
    );
    if let Some(card) = cua {
        rows.push(AgentSessionMcpServer {
            name: card.id.clone(),
            kind: AgentSessionIntegrationKind::Mcp,
            display_name: card.name.clone(),
            description: card.description.clone(),
            transport: match card.backend {
                Some(AgentIntegrationBackend::Embedded) => "embedded",
                None => "unconfigured",
            }
            .to_string(),
            enabled: card.backend.is_some() && card.enabled_for_new_tasks,
            available: card.backend.is_some()
                && card.availability == AgentIntegrationAvailability::Available,
        });
    }
    rows
}

struct SendReceiptQuery {
    id: String,
    outcome: Option<crate::host::receipts::Outcome>,
    backend: Arc<AgentBackend>,
}

#[derive(Clone)]
struct UnresolvedSend {
    backend: Arc<AgentBackend>,
    outcome: Option<crate::host::receipts::Outcome>,
    session: String,
    text: String,
    attachments: Vec<DraftAttachment>,
    from_composer: bool,
}

impl UnresolvedSend {
    fn awaiting_receipt(&self) -> bool {
        matches!(
            self.outcome,
            None | Some(crate::host::receipts::Outcome::Pending)
        )
    }
}

pub struct ChatScreen {
    backend: Arc<AgentBackend>,
    user_id: String,
    /// The task list; its own entity so it renders only when it changes.
    sidebar: Entity<Sidebar>,
    computers: Arc<Vec<Computer>>,
    navigation_ready: bool,
    /// Paired computers initially observe only navigation summaries. Catalogs,
    /// tools and a conversation are loaded when that computer is first opened.
    navigation_only: bool,
    visible: bool,
    next_navigation_refresh: std::time::Instant,
    pending_navigation: Option<(u64, Destination)>,
    sessions: Vec<AgentSessionSummary>,
    selected_session: Option<String>,
    timeline: Vec<AgentTimelineItem>,
    /// View-only semantic failures; raw timeline and receipt payloads remain untouched.
    local_error_text: HashMap<String, UiText>,
    pages: paging::TranscriptPages,
    /// Active run per session id, kept across selection changes.
    active_runs: HashMap<String, String>,
    /// Successfully completed tasks that have not been opened since their
    /// terminal event. This is intentionally independent of selection and
    /// project grouping; the sidebar derives presentation from it.
    completed_unread_sessions: HashSet<String>,
    /// Tasks whose last run failed and that have not been opened since;
    /// kept the same way as `completed_unread_sessions`.
    failed_unread_sessions: HashSet<String>,
    /// Ids of runs whose Finished event already arrived, newest last and
    /// capped at `FINISHED_RUNS_KEPT`. A send that returns after its run
    /// finished must not mark that run active again.
    finished_runs: std::collections::VecDeque<String>,
    /// Suppresses duplicate session creation while one is in flight.
    session_setup_pending: bool,
    /// Waiting for the draft's MCP choices before starting a create.
    first_send_waiting_for_mcp: bool,
    /// The new-task screen is a draft the user started (or the auto-select
    /// fell back to). Nothing is selected while it shows, and no session
    /// list or boot fallback may open a task over it: the text typed into
    /// it belongs to the task the first send creates.
    draft: bool,
    /// The send that is creating the task, run once the task lands. A
    /// selection change meanwhile drops it.
    pending_first_send: Option<FirstSend>,
    /// UI-only previews. They never enter persisted history or drive retries.
    first_send_preview: Option<sending::SendPreview>,
    sending_previews: HashMap<String, sending::SendPreview>,
    /// The integration rows a new task would start with, once the draft's
    /// chip has loaded them. `None` until then: the create request then
    /// names no servers and the task takes the defaults, rather than an
    /// empty list that would start nothing.
    draft_mcp_defaults: Option<Vec<AgentSessionMcpServer>>,
    /// Integration toggles made on the draft, applied over the defaults
    /// (they survive a reload of the rows). The MCP servers switched on go
    /// into the create request's name list; the rest are applied to the
    /// new task the way the chip applies them to a live one.
    draft_mcp_changes: Vec<DraftMcpChange>,
    /// Latest draft catalog read; a stale response must not restore old rows.
    draft_mcp_generation: u64,
    /// The draft's last read of those rows failed: while the defaults are
    /// `None`, they are unknown rather than on their way.
    draft_mcp_failed: bool,
    /// Save clicks in order, coalescing changes that have not started yet.
    project_mcp_saves: std::collections::VecDeque<ProjectMcpSave>,
    project_mcp_save_pending: bool,
    /// Permission-mode changes on their way, one per task.
    mode_saves: HashMap<String, ModeSave>,
    /// Steps that waited behind a change when the connection ended, which
    /// go once the recovery reports their task's mode.
    carried_picks: HashMap<String, CarriedPick>,
    /// Tasks whose mode the computer has reported on this connection, in
    /// the recovery's snapshot or an event since: for a computer without
    /// mode numbers, what says a task's row is its mode now (`mode_held`).
    modes_heard: HashSet<String>,
    /// Tasks whose last mode change went unanswered and may have been made
    /// (`mode_save_uncertain`). Nothing starts on one until a report of
    /// its mode settles it (`admit_session`, `land_task_mode`).
    mode_unconfirmed: HashMap<String, UnconfirmedMode>,
    mode_reads: u64,
    /// The selection generations reconnects alone moved through since the
    /// last other move, from and to (`navigated_since`).
    reconnect_generations: Option<(u64, u64)>,
    /// The newest mode each task's computer has reported, by the number it
    /// gives each change. A summary with a lower number than one already
    /// heard, such as an event a change's answer overtook, is older, and
    /// keeps this mode instead of its own. The numbers belong to one
    /// connection to the computer (`HostRecovery::epoch`) and start over
    /// with the next (`begin_host_epoch`).
    host_modes: HashMap<String, HostMode>,
    /// An ask_user question waiting for the user's text answer.
    /// Questions waiting for the user, oldest first. The model can issue
    /// several ask_user calls in one turn; every card must be answerable.
    pending_questions: Vec<PendingQuestion>,
    /// Lazily created answer input for the question card.
    pending_question_input: Option<Entity<TextInput>>,
    /// Session the usage poller follows, if one is running. A run on a
    /// newly selected session replaces the poller of the previous one.
    usage_poller_session: Option<String>,
    /// Bumped when a poller is replaced; the old task exits at its next
    /// tick instead of racing the new one.
    usage_poller_generation: u64,
    /// Last ledger-confirmed context tokens for the selected session.
    ledger_context_tokens: i64,
    /// Context limit used with the estimate above.
    context_limit: i64,
    composer: Option<Entity<TextInput>>,
    /// Which draft target the text currently in `self.composer` belongs to.
    /// Updated only when the composer swaps or transfers, so intermediate
    /// state transitions (`finish_loading` before `set_active_session`) never
    /// misattribute one task's text to another.
    composer_draft_target: crate::settings::ComposerDraftTarget,
    /// Per-session and new-chat unsent composer text drafts for this computer.
    composer_drafts: HashMap<crate::settings::ComposerDraftTarget, String>,
    /// Targets modified locally before initial persisted drafts finish loading.
    edited_composer_drafts: HashSet<crate::settings::ComposerDraftTarget>,
    /// True once persisted drafts for this account have been hydrated so edits
    /// may safely persist without overwriting unread saved drafts.
    composer_drafts_loaded: bool,
    /// Persisted opt-in for modal editing in this composer only.
    composer_vim_enabled: bool,
    /// Whether new messages steer an active run rather than wait in its queue.
    steer_active_run_messages: bool,
    /// Independent, persisted application-level Vim navigation profile.
    application_vim_enabled: bool,
    /// Stable-ID semantic selection and count state for application Vim.
    application_vim: ApplicationVimState,
    /// Focus proxy used while application navigation, rather than a text
    /// field, owns keyboard input.
    application_focus: Option<gpui::FocusHandle>,
    /// Reclaim the appropriate Chat focus after mounting or returning from
    /// Settings. The destination depends on the current navigation profile.
    screen_focus_pending: bool,
    /// Composer holds non-blank text; refreshed when the composer changes.
    composer_has_text: bool,
    /// The draft is a built-in command, which runs at once rather than
    /// queueing behind a run. Refreshed when the composer changes.
    composer_is_command: bool,
    /// The draft would be a side question while the side thread is open,
    /// which is asked at once too. Refreshed when the composer changes.
    composer_side_question: bool,
    /// The paste key the attach popover names, looked up on its first
    /// frame after it opens rather than on every frame; an inner `None`
    /// is an unbound paste.
    attach_paste_key: std::cell::RefCell<Option<Option<SharedString>>>,
    /// The permissions menus' width, measured once per locale and size.
    permissions_width: composer_frame::PermissionsWidth,
    /// Palette rows for the composer's current "/" token; rebuilt when the
    /// composer changes, not per frame.
    slash_entries: Vec<SlashEntry>,
    models: Vec<String>,
    selected_model: Option<String>,
    /// Last explicit pick / saved default. New tasks restore this.
    default_model: Option<String>,
    thinking: Option<AgentThinkingState>,
    /// Cached per task and model inside this account/computer's screen.
    thinking_cache: thinking::ThinkingCache,
    /// The catalog the model list came from. A model's levels and its
    /// recommended level are in it, so a task or model just selected shows
    /// its level without waiting for the runtime's read.
    thinking_catalog: Option<maple_sdk::ModelCatalogResponse>,
    /// The level New Task remembers with the default model is known: read,
    /// saved, or dropped by a pick of another model.
    new_task_level_known: bool,
    /// The task and model `thinking` belongs to, and a count of them: the
    /// chip's level swaps in for another task or model, and morphs only
    /// when the one on screen changes its level.
    thinking_shown_for: Option<thinking::ThinkingKey>,
    thinking_epoch: usize,
    thinking_loading: bool,
    thinking_generation: u64,
    thinking_saving: bool,
    /// A level picked while another pick was saving; it goes out next.
    thinking_queued: Option<(thinking::ThinkingKey, ThinkingLevel)>,
    /// The level under the effort slider's thumb while it is dragged.
    effort_preview: Option<ThinkingLevel>,
    /// The effort slider's motion, kept while its panel is closed so a
    /// model with other levels glides into place when it reopens.
    effort_slider: std::rc::Rc<std::cell::RefCell<crate::ui::effort_slider::EffortSliderState>>,
    /// Resets so far, naming each spin of the reset icon, and when the
    /// latest one began.
    effort_reset_spins: usize,
    effort_reset_at: Option<std::time::Instant>,
    /// Pointer picks and resets so far, naming each brain pulse, and when
    /// the latest began: a reopened panel must not replay it.
    effort_pulses: usize,
    effort_pulse_at: Option<std::time::Instant>,
    /// The level last moved by a key step: its name swaps at once.
    effort_keyed: bool,
    /// What the effort footer showed last, so the slider or the status
    /// line fades in when one replaces the other.
    effort_body: std::cell::Cell<effort::EffortBody>,
    /// Desktop notifications enabled (settings).
    notify_enabled: bool,
    /// Local-store policy, independent of the selected execution computer.
    notify_details: bool,
    /// Mirrors `window.is_window_active()` from the last render; refreshed
    /// on activation changes because they force a redraw.
    window_active: bool,
    sidebar_plan: Option<crate::billing::PlanUsage>,
    /// When the plan was last asked for; `None` until the first request.
    plan_requested_at: Option<std::time::Instant>,
    /// Bumped per plan request, so a reply to an older one is dropped.
    plan_generation: u64,
    /// A usage refusal that arrived while the billing reading said extra
    /// credits cover the plan: they did not pay, so it keeps its Billing
    /// offer.
    refused_on_credits: Option<String>,
    runtime_error: Option<UiText>,
    runtime_error_reason: Option<String>,
    persistence_status: maple_agent::store::PersistenceStatus,
    host_recovery: HostRecovery,
    notice: Option<UiText>,
    messages: MessageCache,
    locale: fluent_templates::LanguageIdentifier,
    booting: bool,
    /// Task being opened whose snapshot has not landed yet, so the pane
    /// can say so instead of showing the previous task.
    loading_session: Option<String>,
    /// The selection generation of that open. A superseded open never lands
    /// and can leave the marker behind, so it needs this to lose the highlight.
    loading_generation: u64,
    loading_timeline: HashMap<String, AgentTimelineItem>,
    snapshot_revision: u64,
    /// Virtualized transcript state; bottom-aligned like a chat log.
    list_state: gpui::ListState,
    /// The transcript rows painted in view in the last frame. A wheel
    /// outside the list reports them for paging and images, as the list's
    /// own wheel reports its visible range; the list's scroll top names no
    /// row while it rests at the end.
    painted_rows: transcript::PaintedRows,
    /// Set when the transcript should jump to its newest content on the
    /// next render (session switch or send); streaming follows only while
    /// the view is already at the bottom.
    /// Whether tool cards show their input/output payloads. Toggled from
    /// the header; off gives a one-line card per tool call.
    tool_details: bool,
    /// Project context shown by the UI and used explicitly for new tasks.
    /// Existing tasks always execute in their own persisted project root.
    project_root: Option<String>,
    /// Explicit intent; a missing root alone must never create a folder.
    scratch_project: bool,
    /// Navigation that owns the outstanding folder creation.
    scratch_creation: Option<u64>,
    recent_roots: Vec<RecentProjectRoot>,
    picker_projects: Vec<(Option<String>, RecentProjectRoot)>,
    picker_projects_generation: u64,
    #[cfg(test)]
    picker_projects_fixture: Option<Vec<(Option<String>, RecentProjectRoot)>>,
    /// Which of the chat's popup menus is open: a new task's project menu,
    /// a composer chip's menu, or the transcript's right-click menu.
    popup: Popup<ChatScreen, ChatPopup>,
    /// Focus for whichever modal dialog is open, so Enter and Escape
    /// reach it instead of the composer. Created the first time a dialog
    /// opens: creating it up front shifts the window's focus-id order,
    /// which the typing-focus test showed gpui is sensitive to.
    dialog_focus: Option<gpui::FocusHandle>,
    /// A dialog just opened; the next render moves focus into it.
    dialog_focus_pending: bool,
    feedback: Option<feedback::FeedbackForm>,
    /// Whether the project-trust question may open its dialog. Tests that
    /// drive typing turn it off, since the dialog rightly takes focus.
    trust_prompts: bool,
    /// Host-owned folder browser for remote computers (and native-picker fallback).
    project_folder_dialog: Option<Entity<project_folder::ProjectFolderDialog>>,
    root_picker_open: bool,
    root_selecting: bool,
    /// The project chip's folder name; set when the root changes so render
    /// does not format it.
    project_label: SharedString,
    /// On a paired computer, what the project chip says about it. `None` on
    /// this computer.
    project_computer: Option<ProjectComputer>,
    /// Sidebar hidden; a toggle in the main pane brings it back.
    sidebar_collapsed: bool,
    /// Collapse (0) or expand (1) under way; `None` at rest.
    sidebar_transition: Option<crate::ui::motion::Tween>,
    /// Files staged for the next message.
    draft_attachments: Vec<DraftAttachment>,
    unresolved_sends: HashMap<String, UnresolvedSend>,
    attachment_uploads: HashMap<String, uploads::PendingUpload>,
    accept_send_results: bool,
    sign_out_pending: bool,
    discarded_sends: HashSet<String>,
    checking_sends: bool,
    /// Source of `DraftAttachment::id`.
    draft_counter: u64,
    /// True while the native file dialog is open.
    attachment_picking: bool,
    /// The catalog's vision and context window per model id, looked up
    /// when a model is chosen.
    model_catalog: HashMap<String, CatalogEntry>,
    /// Friendly labels from the advanced catalog; selection always uses IDs.
    model_labels: HashMap<String, String>,
    /// The model panel's sections and badges, as the catalog serves them.
    model_sections: composer::ModelSections,
    /// The first model load is in flight. Until it lands with no model
    /// chosen, the composer controls are laid out but not shown, so the
    /// row appears once in its final shape instead of shifting.
    models_loading: bool,
    /// The controls were held back on the last frame; the next frame that
    /// shows them fades them in.
    controls_held: bool,
    /// When the held-back controls were revealed, and a counter that gives
    /// each reveal its own animation.
    controls_revealed: Option<(std::time::Instant, u32)>,
    /// MCP servers with their enabled state for the selected task.
    session_mcp: Vec<AgentSessionMcpServer>,
    /// Count of enabled servers in `session_mcp`, for the composer.
    mcp_enabled_count: usize,
    /// Their names, for the tooltip on the composer's integrations.
    integrations_on_names: SharedString,
    /// Composer fills the pane (fullscreen editing).
    composer_expanded: bool,
    /// How far the composer is from the height of its text (0) toward
    /// expanded (1) while it eases between them; `None` at rest.
    composer_resize: Option<motion::Tween>,
    /// Heights that transition eases between, measured last frame.
    composer_frame: std::rc::Rc<std::cell::Cell<self::composer::ComposerFrame>>,
    /// The composer's border, from its hairline (0) to its focus line (1).
    composer_focus_ring: motion::Tween,
    /// The pointer is over the composer box, which shows the expand button.
    composer_hovered: bool,
    /// How far the expand button is shown.
    expand_reveal: motion::Tween,
    /// The round button, from round (0) to the Queue pill (1).
    primary_width: motion::Tween,
    /// The mic beside Send or Queue while a draft waits, and beside Stop
    /// during a run: folded (0) to shown (1).
    mic_aside: motion::Tween,
    /// The composer drew a dictation control last frame: the round button
    /// as Dictate or Recording, or the mic beside it. Application Vim
    /// stops only on a control it can see.
    dictation_drawn: bool,
    /// When the last message went out, which lifts Send's arrow away.
    send_launched: Option<std::time::Instant>,
    /// The context bar's fill, as a share of the window.
    context_fill: motion::Tween,
    /// The strip's words, written when what they say changes.
    strip_words: composer_frame::StripWords,
    /// Reads of the selected task's context usage asked for so far, and the
    /// latest one shown: an older answer arriving after a newer one, or one
    /// for the model the composer had before, must not replace it.
    context_reads: std::cell::Cell<u64>,
    context_read_landed: u64,
    /// Tasks whose run is summarizing their history on its own, until the
    /// summary lands or the compaction fails or stops.
    compacting_runs: HashSet<String>,
    /// The tasks the user asked to compact, until the host answers.
    compaction_requested: HashSet<String>,
    /// The page a new task's `+` menu is on beyond its first.
    add_page: Option<composer_frame::AddPage>,
    /// When the `+` menu last turned a page, which its rows arrive from.
    add_page_turned: Option<std::time::Instant>,
    /// When the composer's frame first drew around the first message's
    /// conversation: it fades in from then. The box itself changes place
    /// at once.
    frame_arrived: Option<std::time::Instant>,
    /// The first message is out and its task's frame has not drawn yet:
    /// when it does, it fades in.
    frame_on_landing: bool,
    /// The placeholder the composer shows now, which follows the task: a
    /// new task, a reply between turns, a follow-up queued behind a run.
    composer_placeholder: &'static str,
    /// Latest todo list from the selected task, pinned above the composer
    /// while any entry is unfinished. A finished list stays in the
    /// transcript.
    plan: Vec<PlanEntry>,
    /// Count of completed entries in `plan`, for the card header.
    plan_done: usize,
    /// Set while a plan that just finished live keeps its card for
    /// `PLAN_DONE_HOLD`; the task clears it.
    plan_hold: Option<gpui::Task<()>>,
    /// Open `/btw` side question, if any. Never part of the transcript.
    btw: Option<SideQuestionPanel>,
    /// Counter for side question request ids.
    btw_sequence: u64,
    /// Tasks whose pinned plan card shows only its header.
    plan_collapsed: HashSet<String>,
    /// External agents working for the selected task, pinned above the
    /// composer. Empty unless an external agent is working.
    subagents: Vec<ActiveSubagent>,
    /// A repaint that keeps the subagent elapsed times moving is already
    /// on its way; one at a time is enough.
    subagent_tick_pending: std::cell::Cell<bool>,
    /// Bumped whenever an event adds or removes a subagent row. A
    /// snapshot from `refresh_subagents` is applied only if no event
    /// landed while it was in flight; a stale one would wipe a row the
    /// events already know about (or revive one they removed).
    subagent_epoch: u64,
    /// Whether a running runtime has been seen, so the skills list is
    /// re-read once Goose knows the account's skills directory.
    runtime_running_seen: bool,
    /// What the selected task may do without asking (mirrors its record).
    permission_mode: AgentPermissionMode,
    /// The mode a new task starts in: the last one picked for a new task.
    new_task_permission_mode: AgentPermissionMode,
    /// Parsed markdown per timeline item (keyed by item id and revision),
    /// so visible messages are parsed once, not every frame.
    markdown_cache: MarkdownCache,
    /// Whether a notice auto-dismiss timer is in flight.
    notice_dismiss_pending: std::cell::Cell<bool>,
    /// Per-item display strings, rebuilt when the item's revision moves.
    derived: DerivedCache,
    /// Background parses of the newest rows after a timeline load, so
    /// the first scroll finds them ready. A newer load replaces it.
    markdown_warmup: Option<gpui::Task<()>>,
    /// Item id to `(index in timeline, revision)`; the revision counts
    /// applied updates so caches can tell a changed item from a stable one.
    timeline_index: HashMap<String, (usize, u64)>,
    /// Guards against a slow session load overwriting a newer selection.
    selection_generation: u64,
    /// Same guard for mid-run history reloads. Separate from the selection
    /// generation so a reload never cancels a task switch in flight.
    reload_generation: u64,
    /// Coalesce latest-view recovery without superseding its own request.
    reload_pending: bool,
    /// Per-session count of applied timeline events; a load whose snapshot
    /// predates newer events is discarded instead of clobbering them.
    timeline_revisions: HashMap<String, u64>,
    /// Decoded images for sent attachments, keyed by attachment id, so the
    /// transcript shows the picture instead of only its file name.
    attachment_images: HashMap<String, Arc<gpui::Image>>,
    /// Pixel size of each cached picture, for its shape before it decodes.
    attachment_dimensions: HashMap<String, (u32, u32)>,
    /// Decoded pixels of every frame of each cached GIF.
    attachment_animation_pixels: HashMap<String, u64>,
    /// Pictures dropped from the cache whose decoded frames and textures
    /// GPUI still holds; the next render frees them (it needs the window).
    released_pictures: Vec<Arc<gpui::Image>>,
    /// Pictures GPUI was asked to draw, by address while they are alive. A
    /// picture never drawn holds nothing to free, and asking for its frames
    /// would decode it.
    drawn_pictures: std::cell::RefCell<HashSet<usize>>,
    /// Finished replies whose saved row was read for its picture list.
    picture_rows_read: HashSet<String>,
    /// A link to a task's file is being opened or downloaded.
    file_link_pending: bool,
    /// The small picture a draft had, for the attachments of a message that
    /// was just sent, until the stored picture loads: the row that takes
    /// over from the message being sent shows what that message showed.
    attachment_previews: HashMap<String, Arc<gpui::Image>>,
    /// Attachment ids with a read in flight or already failed; never asked
    /// for twice.
    attachment_requests: HashSet<String>,
    attachment_failures: HashSet<String>,
    attachment_queue: std::collections::VecDeque<String>,
    pending_attachments: usize,
    attachment_viewport: std::ops::Range<usize>,
    /// Shared drag-selection state for transcript text.
    selection: Option<Entity<rich_text::TextSelection>>,
    /// Focus handle of the transcript; a selection press moves focus here
    /// so the copy keybinding applies.
    transcript_focus: Option<gpui::FocusHandle>,
    /// True from send until the first agent item of the run arrives. The
    /// turn's line waits under the transcript meanwhile.
    awaiting_first_token: bool,
    /// Live row entrances and reveals in the transcript, kept here so a
    /// row scrolled away and back never replays them.
    row_motion: transcript::RowMotion,
    /// When the task in `loading_session` started opening, for the header
    /// spinner's delay.
    loading_since: Option<std::time::Instant>,
    /// Item ids whose tool card or thinking row was clicked; membership
    /// inverts the `tool_details` default for that item.
    toggled_tools: HashSet<String>,
    /// Each row's place in its turn, rebuilt or extended with `timeline`.
    turns: turn::Turns,
    /// Chunk lead ids whose disclosure differs from `tool_details`.
    toggled_chunks: HashSet<String>,
    /// How long finished turns worked, by lead item id. Only turns this
    /// window timed have one.
    turn_worked: HashMap<String, std::time::Duration>,
    /// What the user said to the permission requests answered in this
    /// view, by the id of the tool call each was about: allowed, or not.
    step_permissions: HashMap<String, bool>,
    /// What each finished turn changed, built when its card first draws.
    turn_changes: changes::ChangesCache,
    /// The files whose changes show in a turn's card, by the turn's lead
    /// item id.
    open_changes: HashMap<String, BTreeSet<usize>>,
    /// The reply of the turn at the end, once that turn is over and the
    /// row was measured with its card.
    settled_reply: Option<usize>,
    /// Clocks of the runs this window saw start, by session id.
    run_clocks: HashMap<String, turn::TimedRun>,
    /// A repaint for a running turn's time is on its way.
    run_tick_pending: std::cell::Cell<bool>,
    /// Ticked options of a multi-select question.
    question_selected: HashMap<usize, QuestionSelection>,
    /// Index of the question being shown within the current card; a batch
    /// iterates one question at a time instead of listing them all.
    question_step: usize,
    /// Answers recorded for earlier steps of the current card, by index.
    question_step_answers: HashMap<usize, Vec<String>>,
    /// The question card is folded to its header so the transcript above
    /// it can be read; a new question or any answer key unfolds it.
    question_collapsed: bool,
    /// Full-size image shown over the chat until dismissed.
    lightbox: Option<Arc<gpui::Image>>,
    /// The attachment the open image belongs to, so a stand-in picture is
    /// replaced when the stored one loads.
    lightbox_attachment: Option<String>,
    lightbox_focus: gpui::FocusHandle,
    lightbox_previous_focus: Option<gpui::FocusHandle>,
    lightbox_focus_pending: bool,
    /// Sent prompts, oldest first, for Up/Down recall in the composer.
    prompt_history: Vec<String>,
    /// Position in `prompt_history` while browsing; `None` when typing.
    history_index: Option<usize>,
    /// The unsent draft saved when browsing started.
    history_draft: String,
    /// Root waiting for the user to confirm removal.
    /// The modal asking before a project removal or a task deletion.
    confirm: Option<dialogs::ConfirmDialog>,
    /// Project that has skills or guidance and no trust decision yet.
    trust_prompt: Option<AgentProjectTrustStatus>,
    trust_saving: bool,
    /// Messages waiting behind the selected session's active run.
    queue: Vec<AgentQueuedMessage>,
    /// First line of each queued message, for the chips.
    queue_previews: Vec<SharedString>,
    /// The local updater's state; deferred releases leave Settings unmarked.
    update: crate::update::Snapshot,
    /// Retry was pressed in the Settings menu and its check still runs.
    update_retry: bool,
    queue_busy: bool,
    queue_edit: Option<QueueEdit>,
    /// Slash commands from the installed skills of the current project root.
    slash_commands: Vec<AgentSlashCommand>,
    /// Highlighted row in the open slash palette, if any.
    slash_selected: Option<usize>,
    /// Set when a pending question should steal focus at the next render.
    question_focus_pending: bool,
    /// One-line model summaries per tool item id.
    tool_summaries: HashMap<String, SharedString>,
    /// Item ids with a summary request sent; never asked twice.
    summary_requests: HashSet<String>,
    /// Item ids whose summary landed before their row was durable; each is
    /// stored when its row gains a persisted identity.
    unsaved_summaries: HashSet<String>,
    /// Summary requests in flight by token, each with its row's current
    /// key; caps how many ride at once.
    summary_inflight: HashMap<u64, String>,
    next_summary_token: u64,
    /// Tool rows the host could not summarize from their input; each is
    /// summarized from its output once it completes.
    output_summaries: HashSet<String>,
    #[cfg(test)]
    summary_probe: Option<summaries::SummaryProbe>,
    /// Item ids waiting for a free summary slot, oldest first.
    summary_queue: std::collections::VecDeque<String>,
    /// Bumped on session switch; results from an older generation are
    /// dropped instead of landing on the wrong screen state.
    summary_generation: u64,
    /// Tool call summaries enabled (settings).
    summaries_enabled: bool,
    /// Microphone and speaker, on their own thread.
    audio: Arc<crate::audio::AudioEngine>,
    /// Voice endpoints the account offers; refreshed after runtime start.
    audio_caps: maple_agent::agent::AudioCapabilities,
    /// The microphone is open.
    recording: bool,
    /// The microphone is being opened; set before the async start so a
    /// second click cannot start a second recording.
    recording_starting: bool,
    /// A recording is at Whisper.
    transcribing: bool,
    /// When the microphone opened, for the listening row's clock.
    recording_since: Option<std::time::Instant>,
    /// A repaint is on its way for the listening row's clock.
    recording_tick_pending: std::cell::Cell<bool>,
    /// Text-to-speech in progress.
    speech: Option<SpeechState>,
    /// Backend-call bridges retained so their final drop stays on this
    /// thread; see [`ChatScreen::call`].
    bridged_tasks: std::cell::RefCell<Vec<gpui::Task<()>>>,
    /// Bumped on every speak or stop; stale chunks are dropped.
    speech_generation: u64,
    tts_voice: String,
    tts_speed: f32,
}

/// What a session snapshot load replaces once it lands.
#[derive(Clone, Copy)]
enum LoadMode {
    /// Make the session current (sidebar click, boot, or project selection).
    Select,
    /// Swap the timeline only (mid-run history compaction or explicit Jump).
    Reload,
    /// Automatic catch-up; never override a reader's current position.
    Recover,
}

impl LoadMode {
    fn is_reload(self) -> bool {
        matches!(self, Self::Reload | Self::Recover)
    }
}

/// A timeline row was applied, ignored as stale/evicted, or deferred by history.
enum TimelineItemOutcome {
    Applied(usize),
    Ignored,
    DeferredLive,
}

impl TimelineItemOutcome {
    #[cfg(test)]
    fn into_index(self) -> Option<usize> {
        match self {
            Self::Applied(index) => Some(index),
            Self::Ignored | Self::DeferredLive => None,
        }
    }
}

#[derive(Default)]
struct HostRecovery {
    epoch: u64,
    unavailable: bool,
    ended: bool,
    store_maintenance: bool,
    events: Option<Vec<AgentServiceEvent>>,
    overflow: bool,
}

/// How often a stale snapshot is fetched again before it is applied.
const LOAD_RETRIES: u8 = 2;
/// How long quick work, such as opening a task or saving a mode change,
/// may take before it shows a spinner; faster work never flashes one.
const LOADING_SPINNER_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// Finished run ids remembered for a late send acknowledgement.
const FINISHED_RUNS_KEPT: usize = 64;

impl ChatScreen {
    pub(crate) fn apply_notification_settings(&mut self, settings: &crate::settings::AppSettings) {
        self.notify_enabled = settings.desktop_notifications;
        self.notify_details = settings.notification_details_enabled();
    }

    #[cfg(test)]
    pub(crate) fn notification_preferences_for_test(&self) -> (bool, bool) {
        (self.notify_enabled, self.notify_details)
    }

    pub fn connection_ended(&self) -> bool {
        self.host_recovery.ended
    }

    /// What the host connection is doing while it recovers by itself, for
    /// the header spinner, or nothing when it is not. An outcome that needs
    /// the user (the host is gone, the reload failed, local data is being
    /// updated) sets `runtime_error` instead, so the spinner never turns
    /// beside a banner that says to reopen Maple.
    fn host_reconnect_status(&self) -> Option<SharedString> {
        if !self.host_recovery.unavailable
            || self.host_recovery.ended
            || self.runtime_error.is_some()
        {
            return None;
        }
        Some(tr(if self.host_recovery.events.is_some() {
            "chat-host-refreshing"
        } else {
            "chat-host-reconnecting-detail"
        }))
    }

    #[cfg(test)]
    pub(crate) fn seed_store_maintenance_for_test(
        &mut self,
        selected: Option<String>,
        draft: &str,
        cx: &mut Context<Self>,
    ) {
        self.selected_session = selected;
        self.composer_draft_target = self.active_draft_target();
        self.fill_empty_composer(draft, cx);
        self.booting = false;
    }

    #[cfg(test)]
    pub(crate) fn store_maintenance_snapshot_for_test(
        &self,
        cx: &Context<Self>,
    ) -> (Option<String>, Option<String>, bool, Option<String>) {
        (
            self.selected_session.clone(),
            self.composer_text(cx),
            self.booting,
            self.runtime_error.as_ref().map(ToString::to_string),
        )
    }

    pub(crate) fn execution_backend(&self) -> Arc<AgentBackend> {
        self.backend.clone()
    }

    pub fn new(backend: Arc<AgentBackend>, user_id: String, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new_mounted(backend, user_id, cx);
        this.load_composer_drafts(cx);
        this.start(cx);
        this
    }

    /// Build the mounted chat surface without starting backend refreshes.
    /// Production immediately calls `start`; focused GPUI tests use the
    /// deterministic seam so unrelated Tokio scheduling cannot replace their
    /// fixture state mid-interaction.
    fn new_mounted(backend: Arc<AgentBackend>, user_id: String, cx: &mut Context<Self>) -> Self {
        let weak = cx.entity().downgrade();
        let mut this = Self::new_inner(backend, user_id, cx);
        this.attach_composer(weak.clone(), cx);
        this.markdown_cache.attach(weak.clone(), cx.to_async());
        this.selection = Some(cx.new(|_| rich_text::TextSelection::default()));
        this.transcript_focus = Some(cx.focus_handle());
        this.application_focus = Some(cx.focus_handle());
        this.initialize_application_vim_surface();
        this.list_state.set_scroll_handler(move |event, _, cx| {
            let (start, end) = (event.visible_range.start, event.visible_range.end);
            let chat = weak.clone();
            // ListState is still borrowed while its scroll handler runs.
            cx.defer(move |cx| {
                chat.update(cx, |chat, cx| chat.transcript_scrolled(start, end, cx))
                    .ok();
            });
        });
        this
    }

    /// Construction sends the sidebar's saved-order request to the backend.
    /// Tests cancel it, so its answer cannot land partway through one.
    #[cfg(test)]
    pub(crate) fn new_without_start(
        backend: Arc<AgentBackend>,
        user_id: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = Self::new_mounted(backend, user_id, cx);
        this.sidebar
            .update(cx, |sidebar, _| sidebar.cancel_order_request_for_test());
        this
    }

    /// `new_inner` with the same cancellation, for tests of an unmounted screen.
    #[cfg(test)]
    pub(crate) fn new_inner_for_test(
        backend: Arc<AgentBackend>,
        user_id: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let this = Self::new_inner(backend, user_id, cx);
        this.sidebar
            .update(cx, |sidebar, _| sidebar.cancel_order_request_for_test());
        this
    }

    /// What the sidebar asked for. Events arrive after the sidebar's own
    /// update finished, so answering them may update it again.
    fn on_sidebar_event(
        &mut self,
        _sidebar: Entity<Sidebar>,
        event: &SidebarEvent,
        cx: &mut Context<Self>,
    ) {
        match event.clone() {
            SidebarEvent::Navigate(request) => cx.emit(request),
            SidebarEvent::RenameProject(request) => cx.emit(request),
            SidebarEvent::TaskAction(request) => cx.emit(request),
            SidebarEvent::ConfirmTaskDelete { target, title } => {
                self.request_delete_computer_task(target, title, cx);
            }
            SidebarEvent::ConfirmTasksDelete { targets } => {
                self.confirm = Some(dialogs::ConfirmDialog::DeleteTasks { targets });
                self.dialog_focus.get_or_insert_with(|| cx.focus_handle());
                self.dialog_focus_pending = true;
                cx.stop_propagation();
                cx.notify();
            }
            SidebarEvent::PreferencesChanged => {
                self.refresh_project_caption(cx);
                cx.emit(NavigationChanged);
                cx.notify();
            }
            SidebarEvent::ProjectsChanged(roots) => {
                self.merge_project_metadata(roots, cx);
                cx.notify();
            }
            SidebarEvent::PagesReady {
                sessions,
                generation,
            } => self.apply_session_list(sessions, generation, cx),
            SidebarEvent::ProjectsReady { roots } => {
                self.apply_recent_roots(roots, cx);
                cx.notify();
            }
            SidebarEvent::Select(id) => {
                let epoch = self.host_recovery.epoch;
                self.adopt_sessions(self.sidebar.read(cx).navigation_sessions(), epoch, cx);
                self.select_session(&id, cx);
            }
            SidebarEvent::SessionChanged { mut session, epoch } => {
                if self.admit_task_result(&mut session, epoch, true, cx) {
                    self.upsert_session(session, cx);
                }
                cx.notify();
            }
            SidebarEvent::ModesReported { sessions, epoch } => {
                for session in sessions {
                    // A row no newer than what this window has heard changes
                    // nothing here.
                    let heard = epoch == self.host_recovery.epoch
                        && self.host_modes.get(&session.id).is_some_and(|known| {
                            session
                                .permission_mode_revision
                                .is_some_and(|revision| revision <= known.revision)
                        });
                    if !heard {
                        self.admit_reported_mode(session, epoch, cx);
                    }
                }
            }
            SidebarEvent::SetState { session_id, state } => {
                let epoch = self.host_recovery.epoch;
                if self.adopt_sessions(self.sidebar.read(cx).navigation_sessions(), epoch, cx) {
                    cx.notify();
                }
                self.set_session_state(&session_id, state, cx)
            }
            SidebarEvent::DeleteTask(id) => {
                let epoch = self.host_recovery.epoch;
                if self.adopt_sessions(self.sidebar.read(cx).navigation_sessions(), epoch, cx) {
                    cx.notify();
                }
                self.request_delete_task(&id, cx);
            }
            SidebarEvent::RemoveRoot(root) => self.request_remove_root(&root, cx),
            SidebarEvent::SetTrust { path, trusted } => self.set_project_trust(path, trusted, cx),
            SidebarEvent::ChooseProject => self.choose_root_dialog(cx),
            SidebarEvent::Notice(message) => {
                self.notice = Some(message);
                cx.notify();
            }
        }
    }

    /// Push everything the sidebar shows: sessions, the selection, which
    /// tasks wait, run, or ended unseen, and the recent roots. Called when
    /// any of them changed; the sidebar rebuilds only what moved.
    fn sync_sidebar(&mut self, cx: &mut Context<Self>) {
        self.sync_run_clocks();
        let sessions = self.sessions.clone();
        let selected = self.sidebar_selection();
        let activity = self.task_activity();
        let roots = self.recent_roots.clone();
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_sessions(sessions, cx);
            sidebar.set_selected(selected, cx);
            sidebar.set_activity(activity, cx);
            sidebar.set_recent_roots(roots, cx);
        });
        cx.emit(NavigationChanged);
    }

    /// Push only the row indicators: a question arrived or went away.
    /// Other computers' sidebars show them too.
    fn sync_sidebar_activity(&mut self, cx: &mut Context<Self>) {
        self.sync_run_clocks();
        let activity = self.task_activity();
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_activity(activity, cx));
        cx.emit(NavigationChanged);
    }

    /// Which tasks wait on the user, run, or ended unseen.
    fn task_activity(&self) -> TaskActivity {
        TaskActivity {
            running: self.active_runs.keys().cloned().collect(),
            waiting: self
                .pending_questions
                .iter()
                .map(|question| question.session_id.clone())
                .collect(),
            failed: self.failed_unread_sessions.clone(),
            unread: self.completed_unread_sessions.clone(),
        }
    }

    /// Seeing a task reads how its last run ended. Reports whether that
    /// cleared a marker.
    fn mark_seen(&mut self, session_id: &str) -> bool {
        let completed = self.completed_unread_sessions.remove(session_id);
        let failed = self.failed_unread_sessions.remove(session_id);
        completed || failed
    }

    /// The clicked task takes the sidebar's highlight straight away, ahead of
    /// the snapshot that selects it. A newer navigation outranks that open.
    fn sidebar_selection(&self) -> Option<String> {
        self.loading_session
            .clone()
            .filter(|_| self.loading_generation == self.selection_generation)
            .or_else(|| self.selected_session.clone())
    }

    fn sync_sidebar_selection(&mut self, cx: &mut Context<Self>) {
        let selected = self.sidebar_selection();
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_selected(selected, cx));
    }

    pub(super) fn set_sidebar_collapsed(&mut self, collapsed: bool, cx: &mut Context<Self>) {
        if self.sidebar_collapsed == collapsed {
            return;
        }
        let now = crate::ui::motion::now();
        let rest = if self.sidebar_collapsed { 0. } else { 1. };
        let to = if collapsed { 0. } else { 1. };
        self.sidebar_collapsed = collapsed;
        // Retarget the transition under way rather than starting another,
        // so a second press turns back from where the sidebar is, at the
        // speed it has.
        let mut transition = self
            .sidebar_transition
            .take()
            .unwrap_or(crate::ui::motion::Tween::new(rest));
        transition.set(to, crate::ui::motion::PANEL, now, cx.reduce_motion());
        self.sidebar_transition = transition.is_moving(now).then_some(transition);
        if self.popup.is_open(&ChatPopup::Settings) {
            self.popup.close(cx);
        }
        if collapsed {
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.close_popups(cx);
            });
        }
        cx.notify();
    }

    fn sidebar_expansion(&mut self, window: &mut Window, cx: &Context<Self>) -> f32 {
        if cx.reduce_motion() {
            self.sidebar_transition = None;
        }
        let now = crate::ui::motion::now();
        if let Some(transition) = &self.sidebar_transition {
            if transition.is_moving(now) {
                window.request_animation_frame();
                return transition.value(now);
            }
            self.sidebar_transition = None;
        }
        if self.sidebar_collapsed { 0. } else { 1. }
    }

    pub(super) fn toggle_sidebar_visibility(&mut self, cx: &mut Context<Self>) {
        self.set_sidebar_collapsed(!self.sidebar_collapsed, cx);
    }

    pub(super) fn toggle_archived_visibility(&mut self, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.toggle_archived_visibility(cx));
    }

    pub(super) fn focus_sidebar_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_sidebar_collapsed(false, cx);
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.focus_search(window, cx));
        cx.notify();
    }

    pub(super) fn toggle_task_pin(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.toggle_task_pin(session_id, cx));
    }

    #[cfg(test)]
    fn sidebar_active(&self, cx: &gpui::App) -> Vec<usize> {
        self.sidebar.read(cx).active_rows().to_vec()
    }

    #[cfg(test)]
    fn sidebar_settled(&self, cx: &gpui::App) -> Vec<usize> {
        self.sidebar.read(cx).settled_rows().to_vec()
    }

    #[cfg(test)]
    fn sidebar_pinned(&self, cx: &gpui::App) -> Vec<usize> {
        self.sidebar.read(cx).pinned_rows().to_vec()
    }

    #[cfg(test)]
    fn archived_indices(&self, cx: &gpui::App) -> Vec<usize> {
        self.sidebar.read(cx).archived_rows().to_vec()
    }

    #[cfg(test)]
    fn project_root_paths(&self, cx: &gpui::App) -> Vec<String> {
        self.sidebar
            .read(cx)
            .project_root_paths()
            .into_iter()
            .map(str::to_owned)
            .collect()
    }

    #[cfg(test)]
    fn set_sidebar_filter(&mut self, filter: &str, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_filter_for_test(filter, cx);
            cx.notify();
        });
    }

    /// Stand in for the runtime confirming a state change: set the
    /// session's state as its updated record would and push the list.
    #[cfg(test)]
    fn set_task_state(&mut self, session_id: &str, state: AgentTaskState, cx: &mut Context<Self>) {
        if let Some(session) = self
            .sessions
            .iter_mut()
            .find(|session| session.id == session_id)
        {
            session.state = state;
        }
        self.sync_sidebar(cx);
    }

    #[cfg(test)]
    fn settle_task(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.set_task_state(session_id, AgentTaskState::Settled, cx);
    }

    #[cfg(test)]
    fn unsettle_task(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.set_task_state(session_id, AgentTaskState::Active, cx);
    }

    #[cfg(test)]
    pub(super) fn cancel_rename(&mut self, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.cancel_rename(cx));
    }

    /// Create and wire the composer; called by the real constructor.
    fn attach_composer(&mut self, weak: gpui::WeakEntity<Self>, cx: &mut Context<Self>) {
        let vim_enabled = self.composer_vim_enabled;
        let application_vim_enabled = self.application_vim_enabled;
        let composer = cx.new(|cx| {
            TextInput::localized(COMPOSER_PLACEHOLDER, cx)
                .composer_vim(vim_enabled)
                .application_vim(application_vim_enabled)
                .on_vim_leave({
                    let weak = weak.clone();
                    move |window, cx| {
                        if let Some(chat) = weak.upgrade() {
                            chat.update(cx, |chat, cx| {
                                chat.restore_region_from_composer(window, cx)
                            });
                        }
                    }
                })
                .multiline(8)
                .spell_check()
                .on_key({
                    let weak = weak.clone();
                    // This hook runs while the composer entity is being
                    // updated: never read or update the composer here.
                    // Text arrives as an argument; composer writes defer.
                    move |event: &gpui::KeyDownEvent, text: &SharedString, _window, cx| -> bool {
                        let Some(this) = weak.upgrade() else {
                            return false;
                        };
                        let key = event.keystroke.key.clone();
                        let steer_combo = key == "enter"
                            && !event.keystroke.modifiers.shift
                            && !event.keystroke.modifiers.alt
                            && (event.keystroke.modifiers.control
                                || event.keystroke.modifiers.platform);
                        if steer_combo {
                            let text = text.to_string();
                            let weak = weak.clone();
                            cx.defer(move |cx| {
                                weak.update(cx, |chat, cx| chat.steer_text(text, cx)).ok();
                            });
                            return true;
                        }
                        let plain = !event.keystroke.modifiers.control
                            && !event.keystroke.modifiers.alt
                            && !event.keystroke.modifiers.platform
                            && !event.keystroke.modifiers.shift;
                        if !plain {
                            return false;
                        }
                        let token = text.strip_prefix('/').unwrap_or_default();
                        let token_ok = text.starts_with('/')
                            && !token.contains(char::is_whitespace)
                            && !token.contains('/');
                        match key.as_str() {
                            "down" | "up" if token_ok => this.update(cx, |chat, cx| {
                                chat.navigate_slash_palette(&key, token, cx)
                            }),
                            "down" | "up" => {
                                let recalled = this
                                    .update(cx, |chat, _| chat.recall_prompt(&key, text.as_ref()));
                                match recalled {
                                    Some(recalled) => {
                                        let weak = weak.clone();
                                        cx.defer(move |cx| {
                                            weak.update(cx, |chat, cx| {
                                                if let Some(composer) = chat.composer.clone() {
                                                    composer.update(cx, |input, cx| {
                                                        input.set_text(&recalled, cx)
                                                    });
                                                }
                                            })
                                            .ok();
                                        });
                                        true
                                    }
                                    None => false,
                                }
                            }
                            "tab" if token_ok => {
                                let name = this.update(cx, |chat, _| {
                                    let entries = slash_entries_for(token, &chat.slash_commands);
                                    let index = chat
                                        .slash_selected
                                        .filter(|index| *index < entries.len())
                                        .unwrap_or(0);
                                    entries.get(index).map(|entry| entry.name.clone())
                                });
                                if let Some(name) = name {
                                    let weak = weak.clone();
                                    cx.defer(move |cx| {
                                        weak.update(cx, |chat, cx| {
                                            chat.complete_slash_command(&name, cx)
                                        })
                                        .ok();
                                    });
                                    true
                                } else {
                                    false
                                }
                            }
                            _ => {
                                // Typing anything else restarts selection.
                                this.update(cx, |chat, cx| {
                                    if chat.slash_selected.is_some() {
                                        chat.slash_selected = None;
                                        cx.notify();
                                    }
                                });
                                false
                            }
                        }
                    }
                })
                .on_enter({
                    let weak = weak.clone();
                    // The hook runs inside the composer's update; defer the
                    // send so it may read and clear the composer safely.
                    move |text, _, cx| {
                        let weak = weak.clone();
                        cx.defer(move |cx| {
                            if let Some(this) = weak.upgrade() {
                                this.update(cx, |chat, cx| chat.send_text(text.clone(), cx));
                            }
                        });
                    }
                })
                .on_paste_image(move |image, _, cx| {
                    if let Some(this) = weak.upgrade() {
                        this.update(cx, |chat, cx| chat.paste_image(image, cx));
                    }
                })
        });
        cx.observe(&composer, |this, composer, cx| {
            this.composer_changed(&composer, cx);
        })
        .detach();
        self.composer = Some(composer);
    }

    /// The composer text moved: refresh the derived state the render path
    /// reads (send button enablement, slash palette rows).
    fn composer_changed(&mut self, composer: &Entity<TextInput>, cx: &mut Context<Self>) {
        let text = composer.read(cx).text();
        self.sync_live_composer_draft(&text, text.is_empty());
        let has_text = !text.trim().is_empty();
        // Only a built-in runs at once; a skill or any other "/" draft is a
        // message to the model.
        let command = Self::parse_command(text.trim()).is_some_and(|(name, _)| {
            composer::BUILT_IN_COMMANDS
                .iter()
                .any(|(built_in, _)| *built_in == name)
        });
        let entries = match text.strip_prefix('/') {
            Some(token) if !token.contains(char::is_whitespace) && !token.contains('/') => {
                slash_entries_for(token, &self.slash_commands)
            }
            _ => Vec::new(),
        };
        let entries_changed = entries.len() != self.slash_entries.len()
            || entries
                .iter()
                .zip(&self.slash_entries)
                .any(|(next, previous)| next.name != previous.name);
        // The palette just opened: re-read the skills, so one installed
        // since the last scan (a toggle in Settings) is in the list.
        let palette_opened = self.slash_entries.is_empty() && !entries.is_empty();
        let side = side_question(&text, true).is_some();
        if has_text != self.composer_has_text
            || command != self.composer_is_command
            || side != self.composer_side_question
            || entries_changed
        {
            self.composer_has_text = has_text;
            self.composer_is_command = command;
            self.composer_side_question = side;
            self.slash_entries = entries;
            cx.notify();
        }
        if palette_opened {
            self.refresh_slash_commands(cx);
        }
    }

    /// Test seam: pure state without composer wiring or runtime start.
    pub(crate) fn new_inner(
        backend: Arc<AgentBackend>,
        user_id: String,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_inner_with_placeholder(backend, user_id, cx)
    }

    fn new_inner_with_placeholder(
        backend: Arc<AgentBackend>,
        user_id: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let settings = crate::settings::load_settings();
        let weak = cx.entity().downgrade();
        let sidebar =
            cx.new(|cx| Sidebar::new(backend.clone(), user_id.clone(), weak, &settings, cx));
        cx.subscribe(&sidebar, Self::on_sidebar_event).detach();
        Self {
            backend,
            user_id,
            sidebar,
            computers: Arc::new(Vec::new()),
            navigation_ready: false,
            navigation_only: false,
            visible: true,
            next_navigation_refresh: std::time::Instant::now() + std::time::Duration::from_secs(30),
            pending_navigation: None,
            sessions: Vec::new(),
            selected_session: None,
            timeline: Vec::new(),
            local_error_text: HashMap::new(),
            pages: paging::TranscriptPages::default(),
            active_runs: HashMap::new(),
            completed_unread_sessions: HashSet::new(),
            failed_unread_sessions: HashSet::new(),
            finished_runs: std::collections::VecDeque::new(),
            session_setup_pending: false,
            first_send_waiting_for_mcp: false,
            draft: false,
            pending_first_send: None,
            first_send_preview: None,
            sending_previews: HashMap::new(),
            draft_mcp_defaults: None,
            draft_mcp_changes: Vec::new(),
            draft_mcp_generation: 0,
            draft_mcp_failed: false,
            project_mcp_saves: std::collections::VecDeque::new(),
            project_mcp_save_pending: false,
            mode_saves: HashMap::new(),
            carried_picks: HashMap::new(),
            modes_heard: HashSet::new(),
            mode_unconfirmed: HashMap::new(),
            mode_reads: 0,
            reconnect_generations: None,
            host_modes: HashMap::new(),
            pending_questions: Vec::new(),
            pending_question_input: None,
            usage_poller_session: None,
            usage_poller_generation: 0,
            ledger_context_tokens: 0,
            context_limit: 0,
            composer: None,
            composer_draft_target: crate::settings::ComposerDraftTarget::NewTask,
            composer_drafts: HashMap::new(),
            edited_composer_drafts: HashSet::new(),
            composer_drafts_loaded: false,
            composer_vim_enabled: settings.composer_vim_enabled,
            steer_active_run_messages: settings.steer_active_run_messages,
            application_vim_enabled: settings.application_vim_enabled,
            application_vim: ApplicationVimState::default(),
            application_focus: None,
            screen_focus_pending: true,
            composer_has_text: false,
            composer_is_command: false,
            composer_side_question: false,
            attach_paste_key: std::cell::RefCell::new(None),
            permissions_width: Default::default(),
            slash_entries: Vec::new(),
            models: Vec::new(),
            selected_model: None,
            default_model: None,
            thinking: None,
            thinking_cache: thinking::ThinkingCache::default(),
            thinking_catalog: None,
            new_task_level_known: false,
            thinking_shown_for: None,
            thinking_epoch: 0,
            thinking_loading: false,
            thinking_generation: 0,
            thinking_saving: false,
            thinking_queued: None,
            effort_preview: None,
            effort_slider: Default::default(),
            effort_reset_spins: 0,
            effort_reset_at: None,
            effort_pulses: 0,
            effort_pulse_at: None,
            effort_keyed: false,
            effort_body: Default::default(),
            notify_enabled: settings.desktop_notifications,
            notify_details: settings.notification_details_enabled(),
            window_active: true,
            sidebar_plan: None,
            plan_requested_at: None,
            plan_generation: 0,
            refused_on_credits: None,
            runtime_error: None,
            runtime_error_reason: None,
            persistence_status: maple_agent::store::PersistenceStatus::default(),
            host_recovery: HostRecovery::default(),
            notice: None,
            messages: MessageCache::default(),
            locale: crate::ui::i18n::current_locale(),
            booting: true,
            loading_session: None,
            loading_generation: 0,
            loading_timeline: HashMap::new(),
            snapshot_revision: 0,
            list_state: transcript_list_state(),
            painted_rows: std::rc::Rc::default(),
            tool_details: settings.tool_details,
            project_root: None,
            scratch_project: false,
            scratch_creation: None,
            recent_roots: Vec::new(),
            picker_projects: Vec::new(),
            picker_projects_generation: 0,
            #[cfg(test)]
            picker_projects_fixture: None,
            popup: Popup::new(|this| &mut this.popup, cx),
            dialog_focus: None,
            dialog_focus_pending: false,
            feedback: None,
            trust_prompts: true,
            sidebar_collapsed: false,
            sidebar_transition: None,
            draft_attachments: Vec::new(),
            unresolved_sends: HashMap::new(),
            attachment_uploads: HashMap::new(),
            accept_send_results: true,
            sign_out_pending: false,
            discarded_sends: HashSet::new(),
            checking_sends: false,
            draft_counter: 0,
            attachment_picking: false,
            model_catalog: HashMap::new(),
            model_labels: HashMap::new(),
            model_sections: composer::ModelSections::default(),
            models_loading: false,
            controls_held: false,
            controls_revealed: None,
            session_mcp: Vec::new(),
            mcp_enabled_count: 0,
            integrations_on_names: SharedString::default(),
            composer_expanded: false,
            composer_resize: None,
            composer_frame: std::rc::Rc::default(),
            composer_focus_ring: motion::Tween::new(0.),
            composer_hovered: false,
            expand_reveal: motion::Tween::new(0.),
            primary_width: motion::Tween::new(0.),
            mic_aside: motion::Tween::new(0.),
            dictation_drawn: false,
            send_launched: None,
            context_fill: motion::Tween::new(0.),
            strip_words: Default::default(),
            context_reads: std::cell::Cell::new(0),
            context_read_landed: 0,
            compacting_runs: HashSet::new(),
            compaction_requested: HashSet::new(),
            add_page: None,
            add_page_turned: None,
            frame_arrived: None,
            frame_on_landing: false,
            composer_placeholder: COMPOSER_PLACEHOLDER,
            permission_mode: settings.new_task_permission_mode.unwrap_or_default(),
            new_task_permission_mode: settings.new_task_permission_mode.unwrap_or_default(),
            markdown_cache: MarkdownCache::default(),
            notice_dismiss_pending: std::cell::Cell::new(false),
            derived: DerivedCache::default(),
            markdown_warmup: None,
            timeline_index: HashMap::new(),
            project_folder_dialog: None,
            root_picker_open: false,
            root_selecting: false,
            project_label: tr("chat-choose-folder"),
            project_computer: None,
            selection_generation: 0,
            reload_generation: 0,
            reload_pending: false,
            attachment_images: HashMap::new(),
            attachment_dimensions: HashMap::new(),
            attachment_animation_pixels: HashMap::new(),
            released_pictures: Vec::new(),
            drawn_pictures: Default::default(),
            picture_rows_read: HashSet::new(),
            file_link_pending: false,
            attachment_previews: HashMap::new(),
            attachment_requests: HashSet::new(),
            attachment_failures: HashSet::new(),
            attachment_queue: std::collections::VecDeque::new(),
            pending_attachments: 0,
            attachment_viewport: 0..0,
            timeline_revisions: HashMap::new(),
            selection: None,
            transcript_focus: None,
            awaiting_first_token: false,
            row_motion: transcript::RowMotion::default(),
            loading_since: None,
            toggled_tools: HashSet::new(),
            turns: turn::Turns::default(),
            toggled_chunks: HashSet::new(),
            turn_worked: HashMap::new(),
            step_permissions: HashMap::new(),
            turn_changes: changes::ChangesCache::default(),
            open_changes: HashMap::new(),
            settled_reply: None,
            run_clocks: HashMap::new(),
            run_tick_pending: std::cell::Cell::new(false),
            question_selected: HashMap::new(),
            question_step: 0,
            question_step_answers: HashMap::new(),
            question_collapsed: false,
            lightbox: None,
            lightbox_attachment: None,
            lightbox_focus: cx.focus_handle(),
            lightbox_previous_focus: None,
            lightbox_focus_pending: false,
            prompt_history: Vec::new(),
            history_index: None,
            history_draft: String::new(),
            confirm: None,
            trust_prompt: None,
            trust_saving: false,
            queue: Vec::new(),
            queue_previews: Vec::new(),
            queue_busy: false,
            queue_edit: None,
            update: crate::update::Snapshot::initial(),
            update_retry: false,
            slash_commands: Vec::new(),
            slash_selected: None,
            question_focus_pending: false,
            tool_summaries: HashMap::new(),
            summary_requests: HashSet::new(),
            unsaved_summaries: HashSet::new(),
            summary_inflight: HashMap::new(),
            next_summary_token: 0,
            output_summaries: HashSet::new(),
            #[cfg(test)]
            summary_probe: None,
            summary_queue: std::collections::VecDeque::new(),
            summary_generation: 0,
            summaries_enabled: settings.tool_summaries,
            plan: Vec::new(),
            plan_done: 0,
            plan_hold: None,
            btw: None,
            btw_sequence: 0,
            plan_collapsed: HashSet::new(),
            subagents: Vec::new(),
            subagent_tick_pending: std::cell::Cell::new(false),
            runtime_running_seen: false,
            subagent_epoch: 0,
            audio: Arc::new(crate::audio::AudioEngine::new()),
            audio_caps: maple_agent::agent::AudioCapabilities::default(),
            recording: false,
            recording_starting: false,
            transcribing: false,
            recording_since: None,
            recording_tick_pending: std::cell::Cell::new(false),
            speech: None,
            bridged_tasks: std::cell::RefCell::new(Vec::new()),
            speech_generation: 0,
            tts_voice: settings.tts_voice,
            tts_speed: settings.tts_speed,
        }
    }

    fn call_semantic<T, E, F>(
        &self,
        future: F,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<T, crate::ui::task::Failure>, &mut Context<Self>) + 'static,
    ) where
        T: Send + 'static,
        E: Into<crate::ui::task::Failure> + Send + 'static,
        F: std::future::Future<Output = Result<T, E>> + Send + 'static,
    {
        let bridge = crate::ui::task::call_semantic(
            &self.backend,
            future,
            "chat-agent-task-cancelled",
            cx,
            then,
        );
        crate::ui::task::retain(&self.bridged_tasks, bridge);
    }

    fn call<T, F>(
        &self,
        future: F,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Result<T, String>, &mut Context<Self>) + 'static,
    ) where
        T: Send + 'static,
        F: std::future::Future<Output = Result<T, String>> + Send + 'static,
    {
        let task = self.backend.spawn(future);
        let bridge = cx.spawn(async move |this, cx| {
            let result = task.await.unwrap_or_else(|error| {
                log::debug!("agent task failed: {error:?}");
                Err("The agent task was cancelled".to_string())
            });
            this.update(cx, |this, cx| then(this, result, cx)).ok();
        });
        // Retain the bridge: the backend's sender holds its waker, and
        // this gpui revision asserts a task is dropped only by the thread
        // that spawned it. ChatScreen lives on one thread, so the RefCell
        // cannot race.
        crate::ui::task::retain(&self.bridged_tasks, bridge);
    }

    /// Sign-in finished: boot the runtime, then load the workspace state.
    /// Boot in two phases. Phase one reads everything local in one backend
    /// call — task list, roots, and the newest transcript — so the screen
    /// fills from disk at once. Phase two starts the runtime, which holds
    /// the lifecycle lock across network round trips; issuing any local
    /// read after it would queue behind that lock.
    fn start(&self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user = self.user_id.clone();
        let epoch = self.host_recovery.epoch;
        self.call_semantic(
            async move {
                backend
                    .call_presented::<crate::backend::NavigationBootstrap>(
                        "navigation_bootstrap",
                        (&user,),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                match result {
                    Ok(boot) => {
                        this.persistence_status = boot.persistence_status.clone();
                        this.active_runs = boot.runtime_status.active_runs;
                        this.apply_bootstrap(
                            crate::backend::LocalBootstrap {
                                project_root: boot.project_root,
                                sessions: Vec::new(),
                                recent_roots: sidebar::bootstrap_projects(
                                    boot.recent_projects,
                                    boot.default_project,
                                ),
                                latest: None,
                                questions: boot.pending_questions,
                            },
                            HashMap::new(),
                            epoch,
                            cx,
                        );
                    }
                    Err(error) => this.notice = Some(error.into()),
                }
                this.refresh_sessions(cx);
                this.finish_navigation_bootstrap(cx);
                this.refresh_slash_commands(cx);
                this.start_runtime(cx);
            },
        );
    }

    /// Take what the local bootstrap read from disk. The newest transcript
    /// opens only while nothing is on screen: a click that landed before
    /// this callback wins, and so does a draft the user started while the
    /// app was still loading, whose text belongs to the task it creates.
    /// `epoch` is the connection the bootstrap was read on.
    fn apply_bootstrap(
        &mut self,
        boot: crate::backend::LocalBootstrap,
        summaries: HashMap<String, String>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        let workspace = boot
            .recent_roots
            .iter()
            .find(|root| root.is_default_workspace)
            .cloned();
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.reconcile_default_project(workspace, cx)
        });
        self.handle_service_events(boot.questions, cx);
        if !self.scratch_project && !self.set_project_context(boot.project_root, cx) {
            self.project_root_changed(cx);
            self.check_project_trust(cx);
        }
        self.apply_recent_roots(boot.recent_roots, cx);
        // A mode heard while the bootstrap was read stays: the numbers
        // start over only with a new connection.
        self.adopt_sessions(boot.sessions, epoch, cx);
        self.sync_sidebar(cx);
        if let Some(mut detail) = boot
            .latest
            .filter(|_| self.selected_session.is_none() && !self.draft)
        {
            let summaries = summaries
                .into_iter()
                .map(|(id, summary)| (id, SharedString::from(summary)))
                .collect();
            self.admit_session(&mut detail.session, epoch, cx);
            self.upsert_session(detail.session.clone(), cx);
            self.set_active_session(detail.session, detail.timeline, summaries, cx);
            self.queue = detail.queue.items;
        }
        cx.notify();
    }

    /// Phase two of `start`: bring the agent runtime up and fill in what
    /// needs the network (models, plan, audio, trust of a changed root).
    fn start_runtime(&self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let request = backend.default_start_request();
        // A task or project selected while the start is in flight owns the
        // visible project context.
        let generation = self.selection_generation;
        let recovery_epoch = self.host_recovery.epoch;
        self.call_semantic(
            async move {
                backend
                    .call_presented::<maple_agent::agent::AgentRuntimeStatus>(
                        "start_runtime",
                        (&user_id, Some(request)),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                if this.host_recovery.epoch != recovery_epoch {
                    return;
                }
                match result {
                    Ok(status) => {
                        log::debug!(
                            "startup: runtime started at {} ms",
                            crate::startup_elapsed()
                        );
                        this.runtime_error_reason = None;
                        this.runtime_error = None;
                        // Runtime root is only the fallback used at startup.
                        // A draft may have selected its folder before this
                        // start, including a catalog's first remote activation.
                        if !this.draft
                            && this.selected_session.is_none()
                            && this.selection_generation == generation
                        {
                            this.set_project_context(status.project_root, cx);
                        }
                    }
                    Err(message) => {
                        this.runtime_error_reason = None;
                        this.runtime_error = Some(UiText::context(
                            "chat-runtime-start-failed",
                            "message",
                            message.into(),
                        ))
                    }
                }
                this.booting = false;
                cx.emit(NavigationChanged);
                this.dispatch_prepared_uploads(cx);
                cx.notify();
                this.refresh_models(cx);
                this.refresh_roots(cx);
                let generation = this.selection_generation;
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.refresh_visible_pages_for_generation(generation, cx)
                });
                this.refresh_sidebar_plan(cx);
                this.refresh_audio_capabilities(cx);
                // Summary requests issued before the runtime was up failed
                // and unregistered themselves; ask again for what is still
                // missing.
                this.summarize_loaded_tools(cx);
                // So did the opened task's context, which needs the catalog.
                this.refresh_context_usage(cx);
            },
        );
    }

    fn refresh_audio_capabilities(&self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call(
            async move { backend.audio_capabilities(&user_id).await },
            cx,
            |this, result, cx| match result {
                Ok(caps) => {
                    if caps != this.audio_caps {
                        this.audio_caps = caps;
                        cx.notify();
                    }
                }
                Err(message) => log::debug!("audio capabilities unavailable: {message}"),
            },
        );
    }

    fn refresh_roots(&self, cx: &mut Context<Self>) {
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.refresh_project_roots(cx));
    }

    /// Replace the currently loaded project page membership, retaining newer
    /// owner-issued names when a late read arrives after a rename event.
    fn apply_recent_roots(&mut self, mut roots: Vec<RecentProjectRoot>, cx: &mut Context<Self>) {
        self.sidebar
            .read(cx)
            .preserve_newer_project_names(&mut roots);
        if self.recent_roots != roots {
            self.recent_roots = roots;
            self.sync_sidebar(cx);
            self.refresh_project_caption(cx);
        }
    }

    /// Project events and mutation replies carry point updates, not a catalog.
    fn merge_project_metadata(
        &mut self,
        mut roots: Vec<RecentProjectRoot>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.sidebar
            .read(cx)
            .preserve_newer_project_names(&mut roots);
        let mut changed = false;
        for root in &roots {
            if let Some(existing) = self
                .recent_roots
                .iter_mut()
                .find(|row| row.path == root.path)
                && existing != root
            {
                *existing = root.clone();
                changed = true;
            }
        }
        changed |= self
            .sidebar
            .update(cx, |sidebar, cx| sidebar.merge_project_metadata(roots, cx));
        self.refresh_project_caption(cx);
        if changed {
            cx.emit(NavigationChanged);
        }
        changed
    }

    fn restore_selected_project(&mut self, project: RecentProjectRoot, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.restore_project(project.clone(), cx);
        });
        if !self
            .recent_roots
            .iter()
            .any(|root| root.path == project.path)
        {
            self.recent_roots.push(project.clone());
        }
        self.merge_project_metadata(vec![project], cx);
        cx.emit(NavigationChanged);
    }

    /// Select the project context for new tasks without disturbing work that
    /// is already running in any session.
    fn select_project_root(&mut self, path: String, cx: &mut Context<Self>) {
        if self.root_selecting {
            return;
        }
        // The new-task screen's first send is creating its task in the
        // visible project. Switching now would move the draft away from
        // the task its message is going to; the create is short, so wait.
        if self.selected_session.is_none() && self.session_setup_pending {
            self.notice = Some(UiText::key("chat-wait-new-task"));
            cx.notify();
            return;
        }
        let path = path.trim().to_string();
        if path.is_empty()
            || (self.backend.remote_host().is_none() && !std::path::Path::new(&path).is_absolute())
        {
            self.notice = Some(UiText::key("chat-absolute-path"));
            cx.notify();
            return;
        }
        self.root_selecting = true;
        // Project selection is navigation just like selecting a task. The
        // generation moves only when the selection lands, so a registration
        // that fails leaves loads in flight alive, while a task clicked after
        // this point advances the generation and wins over the callback.
        let selection_generation = self.selection_generation;
        self.popup.close(cx);
        self.project_folder_dialog = None;
        self.notice = None;
        cx.notify();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<crate::backend::SelectedProject>(
                        "select_project_root",
                        (&user_id, path),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                this.root_selecting = false;
                match result {
                    Ok(registration) => {
                        this.restore_selected_project(registration.project, cx);
                        if this.project_root.as_deref() != Some(registration.project_root.as_str())
                        {
                            this.refresh_roots(cx);
                        }
                        this.land_project_selection(
                            registration.project_root,
                            selection_generation,
                            cx,
                        );
                    }
                    Err(message) => {
                        this.notice = Some(message.into());
                    }
                }
                cx.notify();
            },
        );
    }

    /// The project registration landed. A task or project selected since
    /// wins; otherwise the project becomes the visible context. A draft
    /// moves with it: its text and chips stay, and the list refresh must
    /// not open that project's latest task over the message being typed.
    fn land_project_selection(
        &mut self,
        project_root: String,
        selection_generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.selection_generation != selection_generation {
            // Registration still succeeded, so the project stays listed
            // without overriding the newer navigation intent.
            return;
        }
        if self.draft {
            self.begin_navigation();
            self.sync_sidebar_selection(cx);
        } else {
            self.abandon_queue_edit(cx);
            self.begin_navigation();
            self.loading_session = None;
            self.clear_selected_session_presentation(cx);
            self.switch_composer_draft(self.active_draft_target(), cx);
        }
        self.set_project_context(Some(project_root), cx);
        // Starting a draft changes no task inventory. Reloading every host's
        // sidebar here discards its prepared rows on every workspace button.
        if !self.draft {
            let generation = self.selection_generation;
            self.sidebar.update(cx, |sidebar, cx| {
                sidebar.refresh_visible_pages_for_generation(generation, cx)
            });
        }
    }

    /// Persist `root` as the default for new tasks and the next launch
    /// without changing what is on screen. Used when a task under another
    /// project is opened and when a project is archived. Only a changed
    /// listing needs `refresh_roots`: recording use of the root that is
    /// already selected keeps the sidebar's prepared rows.
    fn persist_project_root(&mut self, root: String, refresh_roots: bool, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call(
            async move { backend.select_project_root(&user_id, root).await },
            cx,
            move |this, result, cx| match result {
                Ok(registration) => {
                    this.restore_selected_project(registration.project, cx);
                    if refresh_roots {
                        this.refresh_roots(cx);
                    }
                    cx.notify();
                }
                Err(error) => log::warn!("Cannot persist project root: {error}"),
            },
        );
    }

    /// Start a navigation that supersedes every task load in flight.
    fn begin_navigation(&mut self) {
        self.project_folder_dialog = None;
        self.selection_generation += 1;
        self.reload_generation += 1;
        self.reload_pending = false;
    }

    /// A new connection to the computer: what the last one was loading is
    /// dropped as on a navigation, but the user stays where they were
    /// (`navigated_since`).
    fn begin_reconnect_navigation(&mut self) {
        let from = match self.reconnect_generations {
            Some((from, to)) if to == self.selection_generation => from,
            _ => self.selection_generation,
        };
        self.begin_navigation();
        self.reconnect_generations = Some((from, self.selection_generation));
    }

    /// The user moved since `generation`, which a callback took as it
    /// started: anything moved the selection since, other than reconnects
    /// alone. A task created for the draft the user stayed on through a
    /// reconnect still opens.
    fn navigated_since(&self, generation: u64) -> bool {
        self.selection_generation != generation
            && !self
                .reconnect_generations
                .is_some_and(|(from, to)| from <= generation && to == self.selection_generation)
    }

    /// Adopt a project as the visible task context. This changes only UI
    /// state; the account runtime and every active run remain untouched.
    /// Returns whether the context changed.
    fn set_project_context(
        &mut self,
        project_root: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        let was_scratch = self.scratch_project;
        self.scratch_project = false;
        if self.project_root == project_root && !was_scratch {
            return false;
        }
        self.project_root = project_root;
        if self.draft {
            self.draft_mcp_defaults = None;
            self.draft_mcp_changes
                .retain(|change| !is_custom_mcp(&change.name, change.kind));
            let rows = self
                .session_mcp
                .iter()
                .filter(|row| !is_custom_mcp(&row.name, row.kind))
                .cloned()
                .collect();
            self.set_session_mcp(rows);
            self.refresh_draft_mcp(cx);
        }
        self.project_root_changed(cx);
        self.check_project_trust(cx);
        self.refresh_slash_commands(cx);
        self.sync_sidebar(cx);
        true
    }

    fn choose_root_dialog(&mut self, cx: &mut Context<Self>) {
        self.choose_root_dialog_with_intent(self.navigation_only, cx);
    }

    fn choose_root_dialog_with_intent(&mut self, draft_on_confirm: bool, cx: &mut Context<Self>) {
        if self.root_picker_open || self.project_folder_dialog.is_some() || self.root_selecting {
            return;
        }
        if self.selected_session.is_none() && self.session_setup_pending {
            self.notice = Some(UiText::key("chat-wait-new-task"));
            cx.notify();
            return;
        }
        self.popup.close(cx);
        if self.backend.remote_host().is_none() {
            self.choose_native_root_dialog(draft_on_confirm, cx);
        } else {
            self.show_folder_browser(draft_on_confirm, cx);
        }
    }

    fn choose_native_root_dialog(&mut self, draft_on_confirm: bool, cx: &mut Context<Self>) {
        // Use the platform picker: NSOpenPanel, Windows common dialog, or
        // Linux portal. It is asynchronous and closes with the application.
        self.root_picker_open = true;
        let generation = self.selection_generation;
        let picker = crate::platform::prompt_for_paths(
            &self.backend,
            gpui::PathPromptOptions {
                files: false,
                directories: true,
                multiple: false,
                prompt: None,
            },
            cx,
        );
        let bridge = cx.spawn(async move |this, cx| {
            let picked = picker.await;
            this.update(cx, |this, cx| {
                this.root_picker_open = false;
                if this.selection_generation != generation || !this.visible {
                    cx.notify();
                    return;
                }
                match picked {
                    Ok(Some(paths)) => {
                        if let Some(path) = paths.into_iter().next() {
                            let Some(path) = path.to_str().map(str::to_owned) else {
                                this.notice = Some(UiText::key("chat-invalid-unicode-path"));
                                cx.notify();
                                return;
                            };
                            let backend = this.backend.clone();
                            let user_id = this.user_id.clone();
                            this.root_selecting = true;
                            this.call_semantic(
                                async move {
                                    backend
                                        .call_presented::<crate::backend::SelectedProject>(
                                            "select_project_root",
                                            (&user_id, path),
                                        )
                                        .await
                                        .map_err(UiFailure::from)
                                },
                                cx,
                                move |this, result, cx| {
                                    this.root_selecting = false;
                                    if this.selection_generation == generation && this.visible {
                                        match result {
                                            Ok(registration) => this.finish_folder_selection(
                                                registration,
                                                draft_on_confirm,
                                                cx,
                                            ),
                                            Err(error) => this.notice = Some(error.into()),
                                        }
                                    }
                                    cx.notify();
                                },
                            );
                        }
                    }
                    // Cancellation leaves the task, project and draft untouched.
                    Ok(None) => {}
                    // A Linux desktop without a portal still has a usable chooser.
                    Err(_) => this.show_folder_browser(draft_on_confirm, cx),
                }
                cx.notify();
            })
            .ok();
        });
        crate::ui::task::retain(&self.bridged_tasks, bridge);
        cx.notify();
    }

    fn finish_folder_selection(
        &mut self,
        registration: crate::backend::SelectedProject,
        draft_on_confirm: bool,
        cx: &mut Context<Self>,
    ) {
        if draft_on_confirm && !self.draft {
            self.new_session(cx);
        }
        self.restore_selected_project(registration.project, cx);
        self.refresh_roots(cx);
        self.land_project_selection(registration.project_root, self.selection_generation, cx);
        self.leave_catalog(cx);
        self.screen_focus_pending = true;
    }

    fn show_folder_browser(&mut self, draft_on_confirm: bool, cx: &mut Context<Self>) {
        if self.project_folder_dialog.is_some() {
            return;
        }
        self.popup.close(cx);
        let computer = self
            .computers
            .iter()
            .find(|computer| computer.key.as_deref() == self.backend.remote_host())
            .map(|computer| UiText::from(computer.label.to_string()))
            .unwrap_or_else(|| {
                if self.backend.remote_host().is_some() {
                    UiText::key("chat-remote-computer")
                } else {
                    UiText::key("native-this-computer")
                }
            });
        let dialog = cx.new(|cx| {
            project_folder::ProjectFolderDialog::new(
                self.backend.clone(),
                self.user_id.clone(),
                computer,
                self.application_vim_enabled,
                cx,
            )
        });
        let generation = self.selection_generation;
        cx.subscribe(&dialog, move |this, dialog, event, cx| {
            if this.project_folder_dialog.as_ref() != Some(&dialog) {
                return;
            }
            this.project_folder_dialog = None;
            if this.selection_generation != generation {
                this.screen_focus_pending = true;
                cx.notify();
                return;
            }
            if let project_folder::FolderDialogEvent::Selected(registration) = event {
                this.finish_folder_selection(registration.clone(), draft_on_confirm, cx);
            }
            cx.notify();
        })
        .detach();
        dialog.update(cx, |dialog, cx| dialog.open_home(cx));
        self.project_folder_dialog = Some(dialog);
        cx.notify();
    }

    /// The root changed: update the project chip.
    fn project_root_changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_project_caption(cx);
    }

    /// Open or close a new task's project menu from its chip.
    pub fn toggle_root_menu(&mut self, cx: &mut Context<Self>) {
        // A saved task's folder is fixed and its top bar has no picker:
        // choosing a project starts a new task, where the picker sits.
        if self.selected_session.is_some() {
            self.new_session(cx);
            if self.selected_session.is_some() {
                return;
            }
        }
        if self.popup.toggle(ChatPopup::Project, cx) {
            self.refresh_picker_projects(cx);
        }
    }

    /// Open or close one of the composer chips' menus. Opening the
    /// integrations menu refreshes the task's servers; opening the model
    /// panel starts its slider from the saved level.
    pub(super) fn toggle_popup(&mut self, popup: ChatPopup, cx: &mut Context<Self>) {
        if self.popup.toggle(popup, cx) {
            match popup {
                ChatPopup::Integrations => self.refresh_session_mcp(cx),
                ChatPopup::Model => self.reset_effort_input(),
                _ => {}
            }
        }
    }

    /// The project chip's folder name.
    pub fn project_label(&self, cx: &gpui::App) -> String {
        if self.scratch_project {
            return tr("chat-new-project-button").to_string();
        }
        self.project_root
            .as_deref()
            .map(|root| self.sidebar.read(cx).root_name(root))
            .unwrap_or_else(|| tr("chat-choose-folder").to_string())
    }

    fn refresh_models(&mut self, cx: &mut Context<Self>) {
        self.models_loading = true;
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let env_model = backend.configured_model();
        self.call(
            async move {
                // Ids, labels and the saved pick land in one update, so the
                // chip never shows a raw id before its label.
                let catalog = backend.model_catalog(&user_id).await.ok();
                let saved = backend.saved_model(&user_id).await;
                let models = backend.available_model_ids(&user_id).await?;
                Ok((models, saved, catalog))
            },
            cx,
            move |this, result, cx| {
                this.models_loading = false;
                if let Ok((mut models, saved, catalog)) = result {
                    if let Some(catalog) = &catalog {
                        this.model_labels = maple_agent::agent::catalog_model_labels(catalog);
                        this.model_sections = composer::ModelSections::from_catalog(catalog);
                        // An older execution computer lists every API model,
                        // or every catalog model; offer only what the catalog
                        // describes and does not keep out of Maple Work.
                        let described = |model: &String| {
                            catalog.data.iter().any(|entry| {
                                &entry.id == model && entry.available_in_agent != Some(false)
                            })
                        };
                        if models.iter().any(described) {
                            models.retain(described);
                        }
                    }
                    if this.default_model.is_none() {
                        // Env override wins, then the user's last pick while
                        // it is still offered, then the host's default, which
                        // it lists first.
                        let offered = |model: &String| models.is_empty() || models.contains(model);
                        this.default_model = env_model
                            .or(saved.filter(offered))
                            .or_else(|| models.first().cloned());
                    }
                    if this.selected_model.is_none() {
                        this.selected_model = this.default_model.clone();
                    }
                    this.models = models;
                    if catalog.is_some() {
                        this.thinking_catalog = catalog;
                    }
                    this.refresh_model_catalog(cx);
                    this.refresh_thinking(cx);
                    this.read_new_task_thinking(cx);
                }
                cx.notify();
            },
        );
    }

    fn refresh_sessions(&self, cx: &mut Context<Self>) {
        let generation = self.selection_generation;
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.refresh_pages_for_generation(generation, cx)
        });
    }

    /// Take a fresh session list. With nothing on screen, open the latest
    /// task of the visible project or show the new-task screen, but only
    /// when no task or project was selected since the list was requested:
    /// a click whose load is still in flight leaves the selection empty
    /// too, and the auto-select would supersede it. A draft is not
    /// "nothing on screen": the list that lands after "New Task" (the boot
    /// refresh, a project switch) must not open a task under the text
    /// being typed.
    fn apply_session_list(
        &mut self,
        sessions: Vec<AgentSessionSummary>,
        generation: u64,
        cx: &mut Context<Self>,
    ) {
        let selected = self.selected_session.clone();
        let retained = self
            .sessions
            .iter()
            .find(|s| Some(&s.id) == selected.as_ref())
            .cloned();
        if self.adopt_sessions(sessions, self.host_recovery.epoch, cx) {
            cx.notify();
        }
        if let Some(retained) = retained
            && !self.sessions.iter().any(|s| s.id == retained.id)
        {
            self.sessions.push(retained);
        }
        self.sync_sidebar(cx);
        if self.selected_session.is_some()
            || self.draft
            || self.selection_generation != generation
            || self.project_folder_dialog.is_some()
            || self.root_picker_open
        {
            return;
        }
        let root = self.project_root.clone();
        let latest = self
            .sessions
            .iter()
            .find(|session| {
                // An empty task (a draft an older build persisted) is not
                // worth opening; the new-task screen is the same thing.
                session.state != AgentTaskState::Archived
                    && session.message_count > 0
                    && Some(&session.project_root) == root.as_ref()
            })
            .map(|session| session.id.clone());
        match latest {
            Some(id) => self.select_session(&id, cx),
            None => self.new_session(cx),
        }
    }

    /// "New Task": show the empty screen for the visible project and
    /// create nothing. The task is created the moment the first message
    /// is sent, so a project switched before then moves it, and a click
    /// that sends nothing leaves no empty row behind.
    pub(super) fn new_session(&mut self, cx: &mut Context<Self>) {
        // The first send is creating its task; a click now would
        // supersede it and lose the message.
        if self.session_setup_pending {
            return;
        }
        if self.root_selecting {
            // The visible project is about to change; a draft started now
            // would supersede the selection landing.
            self.notice = Some(UiText::key("chat-wait-project"));
            cx.notify();
            return;
        }
        // Starting a draft is navigation: a task load in flight must not
        // land on top of the empty screen. It works while the runtime
        // boots too (no task is needed); the boot's own auto-select then
        // yields to it.
        self.abandon_queue_edit(cx);
        self.begin_navigation();
        self.loading_session = None;
        self.clear_selected_session_presentation(cx);
        self.draft = true;
        self.switch_composer_draft(self.active_draft_target(), cx);
        // The draft starts from this project's defaults.
        self.permission_mode = self.new_task_permission_mode;
        self.refresh_draft_mcp(cx);
        cx.notify();
    }

    /// Choose a fresh project without touching the filesystem or saving a task.
    fn select_scratch_project(&mut self, cx: &mut Context<Self>) {
        if self.session_setup_pending || self.root_selecting {
            return;
        }
        if !self.draft {
            self.new_session(cx);
        } else {
            self.begin_navigation();
        }
        self.popup.close(cx);
        self.set_project_context(None, cx);
        self.scratch_project = true;
        self.refresh_project_caption(cx);
        self.notice = None;
        self.screen_focus_pending = true;
        cx.notify();
    }

    fn create_scratch_for_first_send(&mut self, action: FirstSend, cx: &mut Context<Self>) {
        if self.session_setup_pending {
            return;
        }
        let generation = self.selection_generation;
        let epoch = self.host_recovery.epoch;
        let user_id = self.user_id.clone();
        let owner = user_id.clone();
        let backend = self.backend.clone();
        self.scratch_creation = Some(generation);
        self.session_setup_pending = true;
        self.pending_first_send = Some(action);
        self.notice = None;
        cx.notify();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<crate::backend::SelectedProject>(
                        "create_scratch_project",
                        (&user_id,),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                this.finish_scratch_project(generation, epoch, &owner, result, cx);
            },
        );
    }

    fn finish_scratch_project(
        &mut self,
        generation: u64,
        epoch: u64,
        user_id: &str,
        result: Result<crate::backend::SelectedProject, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        if self.scratch_creation != Some(generation) {
            return;
        }
        self.scratch_creation = None;
        self.session_setup_pending = false;
        let action = self.pending_first_send.take();
        // A different task, computer, account, or recovered host wins. Never
        // send the old draft from a late folder result into its new context.
        if self.selection_generation != generation
            || self.host_recovery.epoch != epoch
            || self.user_id != user_id
            || !self.scratch_project
            || !self.draft
        {
            cx.notify();
            return;
        }
        match result {
            Ok(registration) => {
                self.restore_selected_project(registration.project, cx);
                self.set_project_context(Some(registration.project_root), cx);
                self.refresh_roots(cx);
                if let Some(action) = action {
                    self.create_for_first_send(action, cx);
                }
            }
            Err(message) => {
                self.notice = Some(message.into());
                // The composer and attachments never left the draft. Retrying
                // explicitly repeats the failed host operation.
            }
        }
        cx.notify();
    }

    /// Create the task the draft describes, then run `action` against it.
    /// The text stays in the composer, which shows the create in
    /// progress, until the send goes out; a create that does not happen
    /// leaves it there.
    fn create_for_first_send(&mut self, action: FirstSend, cx: &mut Context<Self>) {
        self.slash_selected = None;
        // A command path cleared the composer before it got here; put the
        // message back on show.
        self.fill_empty_composer(&action.text(), cx);
        if self.root_selecting {
            self.notice = Some(UiText::key("chat-wait-project"));
            cx.notify();
            return;
        }
        if self.scratch_project {
            self.create_scratch_for_first_send(action, cx);
            return;
        }
        let Some(request) = self.new_session_request() else {
            self.notice = Some(UiText::key("chat-choose-project"));
            cx.notify();
            return;
        };
        self.first_send_preview = matches!(action, FirstSend::Message { .. }).then(|| {
            sending::SendPreview::new(None, &action.text(), &self.draft_attachments).status_only()
        });
        self.pending_first_send = Some(action);
        cx.notify();
        if self.draft
            && self.draft_mcp_defaults.is_none()
            && (!self.draft_mcp_changes.is_empty()
                || self
                    .project_mcp_saves
                    .iter()
                    .any(|save| self.project_root.as_deref() == Some(save.root.as_str())))
        {
            // A fresh or recovering draft must include local choices even
            // when their save is pending or failed during a connection loss.
            self.session_setup_pending = true;
            self.first_send_waiting_for_mcp = true;
            self.refresh_draft_mcp(cx);
            return;
        }
        self.create_session(request, cx);
    }

    fn composer_text(&self, cx: &Context<Self>) -> Option<String> {
        self.composer
            .as_ref()
            .map(|composer| composer.read(cx).text())
    }

    /// Show `text` in the composer unless it already holds something.
    /// Returns whether it was shown.
    fn fill_empty_composer(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(composer) = self.composer.clone() else {
            return false;
        };
        if !composer.read(cx).text_ref().trim().is_empty() {
            return false;
        }
        composer.update(cx, |input, cx| input.set_text(text, cx));
        true
    }

    /// A first send that will not happen: the message goes to the prompt
    /// history, and back into the composer when that is empty. Returns
    /// whether the composer shows it. The composer belongs to whatever is
    /// on screen; a message for a draft the user left does not replace
    /// what they typed since, Up recalls it instead.
    fn give_back_first_send(&mut self, action: FirstSend, cx: &mut Context<Self>) -> bool {
        self.first_send_preview = None;
        let text = action.text();
        self.remember_prompt(&text);
        self.fill_empty_composer(&text, cx)
    }

    /// Another task is opened while the first send is still creating its
    /// task. The message is not sent, and it does not follow the user: it
    /// leaves the composer for the prompt history at once, so the task
    /// opened never shows it and the late create has nothing to put back
    /// (its task is deleted when it lands).
    fn withdraw_first_send(&mut self, cx: &mut Context<Self>) {
        self.first_send_preview = None;
        if self.first_send_waiting_for_mcp {
            self.first_send_waiting_for_mcp = false;
            self.session_setup_pending = false;
        }
        let Some(action) = self.pending_first_send.take() else {
            return;
        };
        let text = self
            .composer_text(cx)
            .filter(|shown| !shown.trim().is_empty())
            .unwrap_or_else(|| action.text());
        self.remember_prompt(&text);
        self.set_composer_draft(crate::settings::ComposerDraftTarget::NewTask, "", true);
        if let Some(composer) = self.composer.clone() {
            composer.update(cx, |input, cx| input.clear(cx));
        }
        self.notice = Some(UiText::key("chat-send-switched-recall"));
        cx.notify();
    }

    /// Run the send the task was created for, against the task now on
    /// screen. The composer showed the message while the task was being
    /// created, so what it holds now goes out, edits included; only an
    /// emptied composer falls back to the message as typed.
    fn run_first_send(&mut self, action: FirstSend, cx: &mut Context<Self>) {
        self.first_send_preview = None;
        self.notice = None;
        let text = self
            .composer_text(cx)
            .filter(|shown| !shown.trim().is_empty())
            .unwrap_or_else(|| action.text());
        self.send_text_with(text, action.steer(), cx);
    }

    /// Create a task from `request`. What the composer shows and the
    /// request cannot carry is applied once the task exists, before the
    /// first send (`settle_new_session`).
    fn create_session(&mut self, request: AgentCreateSessionRequest, cx: &mut Context<Self>) {
        // Creating a task is a navigation intent, but the generation moves
        // only when the task lands: a failed create leaves loads in flight
        // alive, and a task or project selected meanwhile supersedes the
        // eventual callback.
        let selection_generation = self.selection_generation;
        self.session_setup_pending = true;
        let backend = self.backend.clone();
        // Reserve this before create can be delayed. A newer task selection
        // must keep its subscription even if this create finishes afterward.
        let subscription_intent = backend.next_subscription_intent();
        let user_id = self.user_id.clone();
        let epoch = self.host_recovery.epoch;
        self.call_semantic(
            async move {
                backend
                    .call_presented::<maple_agent::agent::AgentSessionDetail>(
                        "create_session",
                        (&user_id, Some(request)),
                    )
                    .await
                    .map_err(UiFailure::from)
                    .map(|detail| detail.session)
            },
            cx,
            move |this, result, cx| match result {
                Ok(session) => {
                    this.subscribe_new_session(
                        session,
                        selection_generation,
                        subscription_intent,
                        epoch,
                        cx,
                    );
                }
                Err(message) => this.fail_new_session(message.into(), cx),
            },
        );
    }

    /// A create does not select the connection's transcript subscription. Wait
    /// for that acknowledgement and the task's actual integration state
    /// before any first send can emit message rows. `epoch` is the
    /// connection the create went out on.
    fn subscribe_new_session(
        &mut self,
        mut session: AgentSessionSummary,
        selection_generation: u64,
        subscription_intent: u64,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        if self.navigated_since(selection_generation) {
            self.admit_session(&mut session, epoch, cx);
            self.abandon_new_session(session, cx);
            return;
        }
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let session_id = session.id.clone();
        self.call_semantic(
            async move {
                let (subscribed, task_mcp) = tokio::join!(
                    backend.subscribe_task_presented(&user_id, &session_id, subscription_intent),
                    backend.list_session_mcp_servers(&user_id, &session_id)
                );
                subscribed.map_err(UiFailure::from).map_err(|failure| {
                    let fallback = failure
                        .raw_message()
                        .map(|raw| format!("Could not subscribe to task history: {raw}"));
                    failure.with_context("chat-subscribe-history-failed", vec![], fallback)
                })?;
                task_mcp.map_err(|message| {
                    let fallback = format!(
                        "Could not read the new task's integrations before sending: {message}"
                    );
                    UiFailure::from(message.clone()).with_context(
                        "chat-new-task-integrations-read-failed",
                        vec![("error", message)],
                        Some(fallback),
                    )
                })
            },
            cx,
            move |this, result, cx| match result {
                Ok(task_mcp) => {
                    this.settle_new_session(session, task_mcp, selection_generation, epoch, cx);
                }
                Err(message) => this.fail_new_session_setup(
                    session,
                    message.into(),
                    selection_generation,
                    epoch,
                    cx,
                ),
            },
        );
    }

    /// The settings the composer shows that `session`, just created, does
    /// not have: the mode and the integration rows whose switch differs
    /// from the actual state just read from its host. Chips flipped while
    /// the create was in flight show up here like any other.
    fn new_session_changes(
        &self,
        session: &AgentSessionSummary,
        task_mcp: &[AgentSessionMcpServer],
    ) -> NewSessionChanges {
        NewSessionChanges {
            mode: (self.permission_mode != session.permission_mode).then_some(self.permission_mode),
            mcp: self
                .session_mcp
                .iter()
                .filter(|row| {
                    let actual = task_mcp.iter().find(|state| {
                        same_integration(&state.name, state.kind, &row.name, row.kind)
                    });
                    let has = actual.is_some_and(|state| state.enabled);
                    // An older host leaves defaults off, and a host whose
                    // Settings now disable a provider omits its row. Neither
                    // an omitted row nor an unavailable default is a manual
                    // enable request: that setup call can only fail closed.
                    // An actual manual choice still goes through validation.
                    let automatic_default_enable = row.kind
                        == AgentSessionIntegrationKind::ExternalAgent
                        && row.enabled
                        && !has
                        && (!row.available || actual.is_none_or(|state| !state.available))
                        && !self.draft_mcp_changes.iter().any(|change| {
                            same_integration(&change.name, change.kind, &row.name, row.kind)
                        });
                    row.enabled != has && !automatic_default_enable
                })
                .map(|row| DraftMcpChange {
                    name: row.name.clone(),
                    kind: row.kind,
                    enabled: row.enabled,
                })
                .collect(),
        }
    }

    /// The task exists. Apply what the composer shows and the task does
    /// not have yet, then re-check (a chip may have moved meanwhile), and
    /// only once everything has applied select the task and run the first
    /// send. Nothing is sent on a failure: the task is kept and opened,
    /// the text stays in the composer, and the error is shown, so a task
    /// meant to run without a server never runs with it. `epoch` is the
    /// connection `session` was read on.
    fn settle_new_session(
        &mut self,
        mut session: AgentSessionSummary,
        task_mcp: Vec<AgentSessionMcpServer>,
        selection_generation: u64,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        // The task's newest mode, which an event may have brought since
        // this answer: a change from elsewhere is a difference too, so the
        // first message never goes under a mode the draft did not ask for.
        // An answer from before a reconnect says nothing of the mode now:
        // unless the computer has numbered one since, the draft's goes
        // again, and its answer does.
        let unheard =
            epoch != self.host_recovery.epoch && !self.host_modes.contains_key(&session.id);
        self.admit_session(&mut session, epoch, cx);
        if self.navigated_since(selection_generation) {
            // The user left; the draft's chips no longer describe this task.
            self.finish_new_session(session, selection_generation, cx);
            return;
        }
        let mut changes = self.new_session_changes(&session, &task_mcp);
        if unheard {
            changes.mode = Some(self.permission_mode);
        }
        if changes.is_empty() {
            self.finish_new_session(session, selection_generation, cx);
            return;
        }
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let fallback = session.clone();
        let epoch = self.host_recovery.epoch;
        self.call_semantic(
            async move {
                let mut session = session;
                let mut task_mcp = task_mcp;
                if let Some(mode) = changes.mode {
                    session = backend
                        .call_presented::<maple_agent::agent::AgentSessionSummary>(
                            "set_session_permission_mode",
                            (&user_id, &session.id, mode),
                        )
                        .await
                        .map_err(UiFailure::from)
                        .map_err(|failure| {
                            let fallback = failure
                                .raw_message()
                                .map(|raw| format!("Could not change the mode: {raw}"));
                            failure.with_context("chat-mode-change-error", vec![], fallback)
                        })?;
                }
                for change in &changes.mcp {
                    task_mcp = backend
                        .call_presented::<Vec<maple_agent::agent::AgentSessionMcpServer>>(
                            "set_session_mcp_server_enabled",
                            (
                                &user_id,
                                &session.id,
                                &change.name,
                                change.kind,
                                change.enabled,
                            ),
                        )
                        .await
                        .map_err(UiFailure::from)
                        .map_err(|message| {
                            let fallback = message
                                .raw_message()
                                .map(|raw| format!("Could not change {}: {raw}", change.name));
                            message.with_context(
                                "chat-integration-change-error",
                                vec![("name", change.name.clone())],
                                fallback,
                            )
                        })?;
                }
                Ok::<_, UiFailure>((session, task_mcp))
            },
            cx,
            move |this, result, cx| match result {
                Ok((session, task_mcp)) => {
                    this.settle_new_session(session, task_mcp, selection_generation, epoch, cx);
                }
                Err(message) => this.fail_new_session_setup(
                    fallback,
                    message.into(),
                    selection_generation,
                    epoch,
                    cx,
                ),
            },
        );
    }

    /// The create failed: nothing exists, so the draft stays as it was,
    /// with the message still in the composer (or, if the user left the
    /// draft meanwhile, in the history).
    fn fail_new_session(&mut self, message: UiText, cx: &mut Context<Self>) {
        self.session_setup_pending = false;
        // The conversation never showed, so its frame has nothing to meet.
        self.frame_on_landing = false;
        self.first_send_waiting_for_mcp = false;
        self.notice = Some(message);
        if let Some(action) = self.pending_first_send.take() {
            self.give_back_first_send(action, cx);
        }
        cx.notify();
    }

    /// A composer setting did not apply to the task just created. The
    /// task exists, so it opens (its chips then show what it really has),
    /// but nothing is sent: the text goes back to the composer with the
    /// error, for the user to fix the setting and send again. `epoch` is
    /// the connection `session` was read on.
    fn fail_new_session_setup(
        &mut self,
        mut session: AgentSessionSummary,
        message: UiText,
        selection_generation: u64,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        self.admit_session(&mut session, epoch, cx);
        if self.navigated_since(selection_generation) {
            // The user left meanwhile: the task is as unwanted as one
            // whose create lands late.
            self.abandon_new_session(session, cx);
            return;
        }
        self.session_setup_pending = false;
        self.upsert_session(session.clone(), cx);
        self.begin_navigation();
        self.set_active_session(session, Vec::new(), HashMap::new(), cx);
        if let Some(action) = self.pending_first_send.take() {
            self.give_back_first_send(action, cx);
        }
        self.notice = Some(message);
        cx.notify();
    }

    fn finish_new_session(
        &mut self,
        session: AgentSessionSummary,
        selection_generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.navigated_since(selection_generation) {
            // Creation still succeeded, but an older callback must never
            // override a newer task or project choice.
            self.abandon_new_session(session, cx);
            return;
        }
        self.session_setup_pending = false;
        // The SessionCreated event may arrive before this callback; upsert
        // so the sidebar never shows the task twice.
        self.upsert_session(session.clone(), cx);
        self.begin_navigation();
        let landing = self.frame_on_landing;
        self.set_active_session(session, Vec::new(), HashMap::new(), cx);
        // The draft's frame never drew, so its fade-in waits for this task's.
        self.frame_on_landing = landing;
        if let Some(action) = self.pending_first_send.take() {
            self.run_first_send(action, cx);
        }
    }

    /// The task landed after the user left the draft: a task or project
    /// was opened meanwhile, so the message has no screen to go to and
    /// is not sent. It goes back to the composer when that is empty and
    /// to the history either way, and the empty task is deleted rather
    /// than left in the list.
    fn abandon_new_session(&mut self, session: AgentSessionSummary, cx: &mut Context<Self>) {
        self.session_setup_pending = false;
        if let Some(action) = self.pending_first_send.take() {
            let shown = self.give_back_first_send(action, cx);
            self.notice = Some(if shown {
                UiText::key("chat-send-switched-restored")
            } else {
                UiText::key("chat-send-switched-recall")
            });
        }
        self.discard_new_session(session, cx);
        // If the project choice left the view empty while the
        // one-create-at-a-time fence was held, let it settle now.
        self.sync_sidebar(cx);
        if self.selected_session.is_none() && !self.draft {
            self.refresh_sessions(cx);
        }
        cx.notify();
    }

    /// Delete a task created for a message that will not be sent. Its row
    /// goes when the runtime confirms; a delete the runtime refuses leaves
    /// the task listed as what it is rather than hidden.
    fn discard_new_session(&mut self, session: AgentSessionSummary, cx: &mut Context<Self>) {
        // The SessionCreated event may have listed it already; one row
        // until the delete confirms.
        self.upsert_session(session.clone(), cx);
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let session_id = session.id;
        let deleted = session_id.clone();
        self.call(
            async move { backend.delete_session(&user_id, &session_id).await },
            cx,
            move |this, result, cx| {
                match result {
                    Ok(()) => this.remove_session(&deleted, cx),
                    Err(error) => log::warn!("Cannot delete the unused task {deleted}: {error}"),
                }
                cx.notify();
            },
        );
    }

    /// Build an explicit request so new-task placement never depends on the
    /// runtime's startup fallback.
    fn new_session_request(&self) -> Option<AgentCreateSessionRequest> {
        if self.scratch_project {
            return None;
        }
        Some(AgentCreateSessionRequest {
            project_root: Some(self.project_root.clone()?),
            title: None,
            model: self.selected_model.clone(),
            context_limit: None,
            // The draft's switches decide which servers start with the
            // task; the runtime reads curated MCP integrations (CUA) from
            // this list too. External agents take the host's Settings
            // defaults, and any draft overrides are applied after creation.
            mcp_server_names: self.draft_mcp_names(),
        })
    }

    /// Load a task and make it current when its snapshot lands; its
    /// persisted root then becomes the visible project context.
    pub(crate) fn select_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        // The header's spinner or banner already says why.
        if self.host_recovery.unavailable {
            return;
        }
        // The side thread belongs to the task it forked.
        if self.btw.is_some() && self.selected_session.as_deref() != Some(session_id) {
            self.close_side_thread(cx);
        }
        if self.selected_session.is_none() {
            self.withdraw_first_send(cx);
        }
        self.load_session(session_id, LoadMode::Select, LOAD_RETRIES, cx);
    }

    /// Replace the timeline after a mid-run history compaction without
    /// disturbing the active run or a pending question.
    fn reload_timeline(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.load_session(session_id, LoadMode::Reload, LOAD_RETRIES, cx);
    }

    /// Finish the current reload before installing its transcript. Automatic
    /// recovery defers to the reader and leaves its gap available to Jump.
    fn finish_reload_view_transition(
        &mut self,
        session_id: &str,
        mode: LoadMode,
        cx: &mut Context<Self>,
    ) -> bool {
        if !mode.is_reload() {
            return true;
        }
        self.reload_pending = false;
        if !self.is_selected(session_id) {
            cx.notify();
            return false;
        }
        if matches!(mode, LoadMode::Recover)
            && (self.pages.after || !self.list_state.is_following_tail())
        {
            cx.notify();
            return false;
        }
        true
    }

    /// Fetch a session snapshot and apply it. Events that land while the
    /// snapshot is in flight make it stale (the revision moved); the load
    /// is then repeated up to `retries` times and finally applied as is,
    /// so a session that streams while it is opened never stays blank.
    fn load_session(
        &mut self,
        session_id: &str,
        mode: LoadMode,
        retries: u8,
        cx: &mut Context<Self>,
    ) {
        // A selection supersedes any reload; a reload only supersedes
        // earlier reloads. Its stale callback must not leave recovery pending.
        self.reload_generation += 1;
        if matches!(mode, LoadMode::Select) {
            self.reload_pending = false;
        }
        let selecting = matches!(mode, LoadMode::Select);
        let generation = match mode {
            LoadMode::Select => {
                self.project_folder_dialog = None;
                self.selection_generation += 1;
                self.selection_generation
            }
            LoadMode::Reload | LoadMode::Recover => self.reload_generation,
        };
        if mode.is_reload() {
            self.reload_pending = true;
        }
        let revision = *self.timeline_revisions.get(session_id).unwrap_or(&0);
        if selecting {
            if !self.is_selected(session_id) {
                self.abandon_queue_edit(cx);
                if self.loading_session.as_deref() != Some(session_id) {
                    self.loading_timeline.clear();
                    self.loading_since = Some(motion::now());
                    self.schedule_loading_spinner(cx);
                }
                self.loading_session = Some(session_id.to_string());
                self.loading_generation = self.selection_generation;
            } else if self.loading_session.is_some() {
                self.loading_session = None;
            }
            self.switch_composer_draft(self.active_draft_target(), cx);
            self.sync_sidebar_selection(cx);
            cx.notify();
        }
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let session_id = session_id.to_string();
        let target = session_id.clone();
        let subscription_intent = backend.next_subscription_intent();
        let host_epoch = self.host_recovery.epoch;
        self.call_semantic(
            async move {
                backend
                    .open_task_presented(
                        &user_id,
                        crate::backend::OpenTaskPageRequest {
                            task: target,
                            limit_rows: None,
                            limit_bytes: None,
                        },
                        subscription_intent,
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                // A newer selection (or reload) superseded this load.
                let current_generation = match mode {
                    LoadMode::Select => this.selection_generation,
                    LoadMode::Reload | LoadMode::Recover => this.reload_generation,
                };
                if current_generation != generation {
                    return;
                }
                if !this.finish_reload_view_transition(&session_id, mode, cx) {
                    return;
                }
                let mut detail = match result {
                    Ok(detail) => detail,
                    Err(message) => {
                        this.finish_loading(&session_id);
                        this.switch_composer_draft(this.active_draft_target(), cx);
                        this.sync_sidebar_selection(cx);
                        this.notice = Some(message.into());
                        cx.notify();
                        return;
                    }
                };
                detail.timeline = detail.timeline.into_iter().map(paging::normalize).collect();
                let current = *this
                    .timeline_revisions
                    .get(&detail.session.id)
                    .unwrap_or(&0);
                let local_events_changed = current != revision;
                if local_events_changed && retries > 0 {
                    this.load_session(&session_id, mode, retries - 1, cx);
                    return;
                }
                // The response's cutoff includes live partials. Keep newer
                // rows already delivered while the snapshot crossed IPC.
                let mut newer: Vec<_> = if this.is_selected(&session_id) {
                    this.timeline.clone()
                } else {
                    this.loading_timeline.values().cloned().collect()
                };
                newer.sort_by_key(|item| item.revision);
                for item in newer
                    .into_iter()
                    .filter(|item| item.revision > detail.timeline_revision)
                {
                    if let Some(row) = detail
                        .timeline
                        .iter_mut()
                        .find(|row| same_timeline_occurrence(row, &item))
                    {
                        *row = item;
                    } else {
                        detail.timeline.push(item);
                    }
                }
                this.finish_loading(&session_id);
                let timeline_revision = detail.timeline_revision;
                this.snapshot_revision = timeline_revision;
                this.loading_timeline.clear();
                // Stored summaries stand in for the model calls the
                // timeline would otherwise request again.
                let summaries: HashMap<String, SharedString> = detail
                    .summaries
                    .into_iter()
                    .map(|(id, summary)| (id, SharedString::from(summary)))
                    .collect();
                let before = detail.before.is_some();
                let epoch = detail.rows_epoch;
                let plan = detail.plan;
                let snapshot_partial = detail.live_has_more;
                match mode {
                    LoadMode::Select => {
                        // Another task's transcript fades in when it lands;
                        // the task restored at launch (`apply_bootstrap`)
                        // does not.
                        let switching = !this.is_selected(&detail.session.id);
                        let root = detail.session.project_root.clone();
                        let needs_recent_touch = this
                            .project_root
                            .as_ref()
                            .is_none_or(|current| current == &root);
                        this.admit_session(&mut detail.session, host_epoch, cx);
                        this.upsert_session(detail.session.clone(), cx);
                        this.set_active_session(detail.session, detail.timeline, summaries, cx);
                        if switching {
                            this.row_motion.switch_task(motion::now());
                        }
                        // A different existing root is persisted by set_active_session;
                        // explicit opens in the same root also count as recent use.
                        // Recency alone changes no listing, so no root reload.
                        if needs_recent_touch {
                            this.persist_project_root(root, false, cx);
                        }
                        this.set_queue(detail.queue.items);
                    }
                    LoadMode::Reload | LoadMode::Recover => this.apply_reloaded_snapshot(
                        detail.session,
                        detail.timeline,
                        summaries,
                        host_epoch,
                        cx,
                    ),
                }
                this.pages.generation += 1;
                this.pages.before = before;
                this.pages.after = false;
                this.pages.epoch = Some(epoch);
                this.pages.loading = false;
                this.pages.reconcile_snapshot(
                    timeline_revision,
                    snapshot_partial,
                    local_events_changed,
                );
                if let Some(plan) = plan.and_then(|item| plan_entries(&item)) {
                    this.set_plan(plan);
                }
            },
        );
    }

    /// A reload's or an automatic catch-up's snapshot of the selected
    /// task, read on connection `epoch`: its transcript replaces the one
    /// shown, and its task's mode, which can be newer than the chip has
    /// heard, is admitted as any summary's is.
    fn apply_reloaded_snapshot(
        &mut self,
        session: AgentSessionSummary,
        timeline: Vec<AgentTimelineItem>,
        summaries: HashMap<String, SharedString>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        self.admit_reported_mode(session, epoch, cx);
        self.tool_summaries.extend(summaries);
        self.replace_timeline(timeline);
        self.warm_markdown(cx);
        self.load_attachment_images(cx);
        self.summarize_loaded_tools(cx);
        cx.notify();
    }

    /// The open of `session_id` finished (either way), so the pane stops
    /// saying it is loading. A newer selection keeps its own marker.
    fn finish_loading(&mut self, session_id: &str) {
        if self.loading_session.as_deref() == Some(session_id) {
            self.loading_session = None;
        }
    }

    /// Repaint once an open has taken `LOADING_SPINNER_DELAY`, so a slow
    /// open shows the header spinner.
    fn schedule_loading_spinner(&self, cx: &mut Context<Self>) {
        cx.spawn(async move |entity, cx| {
            cx.background_executor().timer(LOADING_SPINNER_DELAY).await;
            entity
                .update(cx, |this, cx| {
                    if this.loading_session.is_some() {
                        cx.notify();
                    }
                })
                .ok();
        })
        .detach();
    }

    /// Whether the header shows the spinner of a task being opened: only
    /// once the open has taken `LOADING_SPINNER_DELAY`.
    pub(super) fn loading_spinner_due(&self) -> bool {
        self.loading_session.is_some()
            && self.loading_since.is_none_or(|since| {
                motion::now().saturating_duration_since(since) >= LOADING_SPINNER_DELAY
            })
    }

    /// Page replacement, navigation and recovery can lose the observed
    /// boundaries a view-local clock depends on. Omit its time instead of
    /// assigning elapsed time to a turn whose beginning was not seen.
    /// A same-task reload may land between `Started` and its user row:
    /// retain that observed wait. Navigation and recovery clear it through
    /// `reset_transcript_view` instead.
    fn invalidate_turn_timing(&mut self) {
        self.turn_worked.clear();
        self.run_clocks.clear();
    }

    /// Install a new timeline and reset every per-item structure that is
    /// keyed by its contents.
    fn replace_timeline(&mut self, timeline: Vec<AgentTimelineItem>) {
        self.invalidate_turn_timing();
        if let Some(session) = self.selected_session.clone() {
            self.reconcile_send_snapshot(&session, &timeline);
        }
        let old_navigation_order = self
            .application_vim_enabled
            .then(|| self.navigable_timeline_ids());
        self.local_error_text.clear();
        self.row_motion.clear_rows();
        self.timeline = timeline.into_iter().map(paging::normalize).collect();
        self.pages.weights.clear();
        self.bound_transcript_window(true);
        self.turns.rebuild(&self.timeline);
        self.turn_changes.clear();
        self.timeline_index = self
            .timeline
            .iter()
            .enumerate()
            .map(|(index, item)| (item.id.clone(), (index, 0)))
            .collect();
        self.markdown_cache.clear();
        self.derived.clear();
        self.messages = Default::default();
        self.list_state
            .reset_with_uniform_height(self.timeline.len(), TRANSCRIPT_ROW_ESTIMATE);
        if let Some(old_navigation_order) = old_navigation_order {
            self.reconcile_timeline_application_selection(&old_navigation_order);
        }
        let plan = self
            .timeline
            .iter()
            .rev()
            .find_map(plan_entries)
            .unwrap_or_default();
        self.set_plan(plan);
    }

    /// Apply settings changes when returning from the settings screen:
    /// every default the composer and transcript read updates live.
    pub fn apply_defaults(
        &mut self,
        settings: &crate::settings::AppSettings,
        cx: &mut Context<Self>,
    ) {
        self.tool_details = settings.tool_details;
        self.apply_notification_settings(settings);
        self.summaries_enabled = settings.tool_summaries;
        self.composer_vim_enabled = settings.composer_vim_enabled;
        self.steer_active_run_messages = settings.steer_active_run_messages;
        if let Some(composer) = self.composer.clone() {
            composer.update(cx, |input, cx| {
                input.set_vim_enabled(settings.composer_vim_enabled, cx)
            });
        }
        self.set_application_vim_enabled(settings.application_vim_enabled, cx);
        crate::ui::typography::apply(
            crate::ui::typography::ChatFontFamily::parse(&settings.chat_font_family),
            settings.chat_font_size,
        );
        if !self.timeline.is_empty() {
            self.list_state.remeasure_items(0..self.timeline.len());
        }
        // Settings is a different mounted entity, so its focus handle becomes
        // stale when Chat is restored even when no preference changed. This
        // handoff is intentionally cross-mode: Application Vim returns to its
        // proxy, while Standard mode returns to the composer.
        self.screen_focus_pending = true;
        self.tts_voice.clone_from(&settings.tts_voice);
        self.tts_speed = settings.tts_speed;
        // Servers may have been added or removed in settings.
        self.refresh_session_mcp(cx);
        cx.notify();
    }

    fn refresh_context_usage(&self, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let model = self.selected_model.clone();
        let requested = session_id.clone();
        let asked_with = model.clone();
        let read = self.context_reads.get() + 1;
        self.context_reads.set(read);
        self.call(
            async move {
                backend
                    .context_usage(&user_id, &requested, model.as_deref())
                    .await
            },
            cx,
            move |this, result, cx| {
                this.land_context_usage(&session_id, asked_with.as_deref(), read, result, cx);
            },
        );
    }

    /// The answer to context read `read`, asked for `session_id` on
    /// `model`. It is shown only for the task and model still on screen, and
    /// only if no later read has been shown: a pick of a model with another
    /// window meanwhile, or an older answer arriving late, keeps the newer
    /// limit, share and Compact offer.
    fn land_context_usage(
        &mut self,
        session_id: &str,
        model: Option<&str>,
        read: u64,
        result: Result<Option<(i64, i64)>, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.is_selected(session_id)
            || self.selected_model.as_deref() != model
            || read <= self.context_read_landed
        {
            return;
        }
        match result {
            Ok(Some((tokens, limit))) => self.apply_context_usage(tokens, limit, cx),
            Ok(None) => self.apply_context_usage(0, 0, cx),
            Err(_) => return,
        }
        self.context_read_landed = read;
    }

    /// Rebuild the subagent card for the task on screen. A background
    /// subagent outlives the turn that started it, so opening the task
    /// later must still show it.
    fn refresh_subagents(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let requested = session_id.clone();
        let epoch = self.subagent_epoch;
        self.call(
            async move { backend.session_subagents(&user_id, &requested).await },
            cx,
            move |this, result, cx| {
                let Ok(subagents) = result else {
                    return;
                };
                // The answer describes the task that was on screen when it
                // was asked for; a switch since then owns the card now.
                if this.selected_session.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                this.apply_subagent_snapshot(epoch, subagents, cx);
            },
        );
    }

    /// Apply a runtime snapshot that was requested at `epoch`. An event
    /// that added or removed a row while the snapshot was in flight makes
    /// it stale: applying it would wipe the added row (later events do
    /// not re-create it) or revive the removed one. Ask again instead;
    /// the events already keep the card right in the meantime.
    fn apply_subagent_snapshot(
        &mut self,
        epoch: u64,
        subagents: Vec<AgentSubagent>,
        cx: &mut Context<Self>,
    ) {
        if self.subagent_epoch != epoch {
            self.refresh_subagents(cx);
            return;
        }
        self.set_subagents(subagents, cx);
    }

    /// Replace the card's rows with a runtime snapshot, keeping the rows
    /// that are already on screen so their elapsed time does not jump.
    fn set_subagents(&mut self, subagents: Vec<AgentSubagent>, cx: &mut Context<Self>) {
        if subagents.is_empty() && self.subagents.is_empty() {
            return;
        }
        let now = std::time::Instant::now();
        self.subagents = subagents
            .into_iter()
            .map(|subagent| {
                let known = self
                    .subagents
                    .iter()
                    .find(|known| known.id == subagent.id)
                    .map(|known| known.started);
                ActiveSubagent {
                    started: known.unwrap_or_else(|| {
                        now.checked_sub(std::time::Duration::from_millis(subagent.elapsed_ms))
                            .unwrap_or(now)
                    }),
                    id: subagent.id,
                    task: subagent.task.into(),
                    background: subagent.background,
                    activity: subagent.activity.map(SharedString::from),
                    external: subagent.external,
                }
            })
            .collect();
        self.schedule_subagent_tick(cx);
        cx.notify();
    }

    /// The placeholder the composer should show for the task on screen: a
    /// new task, a reply between turns, or a follow-up queued behind the
    /// turn that runs. A side question and a queued message's edit keep
    /// their own.
    fn composer_placeholder_key(&self) -> &'static str {
        if self.queue_edit.is_some() {
            QUEUE_EDIT_PLACEHOLDER
        } else if self.btw.is_some() {
            SIDE_THREAD_PLACEHOLDER
        } else if self.selected_session.is_none() && !self.session_setup_pending {
            COMPOSER_PLACEHOLDER
        } else if self.steer_active_run_messages {
            // New messages steer into the run (Settings → General), also
            // while it starts, so the box asks for a reply, not a follow-up.
            REPLY_PLACEHOLDER
        } else if self.is_run_active() || self.session_setup_pending || self.send_pending() {
            // The first send counts as running from the moment it leaves,
            // so the new conversation never shows Reply first.
            QUEUE_PLACEHOLDER
        } else {
            REPLY_PLACEHOLDER
        }
    }

    /// Bring the composer's placeholder in line with the task on screen.
    pub(super) fn sync_composer_placeholder(&mut self, cx: &mut Context<Self>) {
        let key = self.composer_placeholder_key();
        if self.composer_placeholder == key {
            return;
        }
        self.composer_placeholder = key;
        if let Some(composer) = self.composer.clone() {
            composer.update(cx, |input, cx| input.set_placeholder_key(key, cx));
        }
    }

    /// Repaint once a second while dictation listens, for its clock. The
    /// wave has its own loop, which reduced motion stills.
    pub(super) fn schedule_recording_tick(&self, cx: &mut Context<Self>) {
        if !self.recording || self.recording_tick_pending.replace(true) {
            return;
        }
        cx.spawn(async move |entity, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(1))
                .await;
            entity
                .update(cx, |this, cx| {
                    this.recording_tick_pending.set(false);
                    if this.recording {
                        cx.notify();
                    }
                })
                .ok();
        })
        .detach();
    }

    fn apply_context_usage(&mut self, tokens: i64, limit: i64, cx: &mut Context<Self>) {
        if (self.ledger_context_tokens, self.context_limit) != (tokens, limit) {
            let hidden = self.ledger_context_tokens <= 0 || self.context_limit <= 0;
            self.ledger_context_tokens = tokens;
            self.context_limit = limit;
            if hidden {
                // A bar that was not showing, as on opening a task, arrives
                // at its share; only a share that changes on screen moves.
                self.context_fill = motion::Tween::new(self.context_used());
            }
            cx.notify();
        }
    }

    /// Fallback refresh of context usage while the selected session runs.
    /// Turn boundaries refresh it directly (completed items, Finished);
    /// this timer only covers a missed event, so it is slow and skips
    /// ticks where the timeline did not move.
    fn start_usage_poller(&mut self, session_id: String, cx: &mut Context<Self>) {
        if !self.is_selected(&session_id) {
            return;
        }
        if self.usage_poller_session.as_deref() == Some(session_id.as_str()) {
            return;
        }
        // A poller for another session may still be alive; it exits at
        // its next tick because the generation moved.
        self.usage_poller_generation += 1;
        let generation = self.usage_poller_generation;
        self.usage_poller_session = Some(session_id.clone());
        let target = session_id;
        let mut last_revision = *self.timeline_revisions.get(&target).unwrap_or(&0);
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(5000))
                    .await;
                let keep_going = this
                    .update(cx, |this: &mut ChatScreen, cx| {
                        if this.usage_poller_generation != generation {
                            return false;
                        }
                        let running =
                            this.is_selected(&target) && this.active_runs.contains_key(&target);
                        let revision = *this.timeline_revisions.get(&target).unwrap_or(&0);
                        if running && revision != last_revision {
                            last_revision = revision;
                            this.refresh_context_usage(cx);
                        }
                        if !running {
                            this.usage_poller_session = None;
                        }
                        running
                    })
                    .unwrap_or(false);
                if !keep_going {
                    return;
                }
            }
        })
        .detach();
    }

    /// The selected task is compacting, by request or on its own.
    pub(super) fn compacting(&self) -> bool {
        self.selected_session.as_deref().is_some_and(|session_id| {
            self.compaction_requested.contains(session_id)
                || self.compacting_runs.contains(session_id)
        })
    }

    /// Compact can start on the task on screen: the one it shows has
    /// loaded, not another task highlighted while it loads; no mode change
    /// for it is on its way, as nothing starts under a mode the chip no
    /// longer shows; and it is not compacting already, since a second
    /// request would end the first's Compacting on its own answer. The
    /// strip's Compact and `/compact` both go through this.
    pub(super) fn compact_available(&self) -> bool {
        self.selected_session.is_some()
            && self.loading_session.is_none()
            && !self.selected_mode_change_pending()
            && !self.compacting()
    }

    fn compact_now(&mut self, cx: &mut Context<Self>) {
        if !self.compact_available() {
            return;
        }
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let compacted = session_id.clone();
        // The strip says it is compacting; an older notice no longer applies.
        self.notice = None;
        self.compaction_requested.insert(session_id.clone());
        self.popup.close(cx);
        cx.notify();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<()>("compact_session", (&user_id, &session_id))
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| match result {
                Ok(()) => {
                    this.end_compaction_request(&compacted);
                    this.notice = Some(UiText::key("chat-compacted"));
                    // Reload the task that was compacted, not whatever is
                    // selected by the time the call returns.
                    if this.is_selected(&compacted) {
                        this.reload_timeline(&compacted, cx);
                        this.refresh_context_usage(cx);
                    }
                    cx.notify();
                }
                Err(failure) => {
                    this.end_compaction_request(&compacted);
                    this.notice = Some(compaction_refused_notice(failure));
                    cx.notify();
                }
            },
        );
    }

    /// The host answered the compaction asked for `session_id`.
    fn end_compaction_request(&mut self, session_id: &str) {
        self.compaction_requested.remove(session_id);
    }

    /// Forget the compactions of runs the host no longer has, for when its
    /// snapshot replaces the runs without a `Finished` for each.
    fn retain_running_compactions(&mut self) {
        let active = &self.active_runs;
        self.compacting_runs
            .retain(|session_id| active.contains_key(session_id));
    }

    /// Leave the selected task's presentation without discarding anything
    /// the account runtime still needs for background work. Pending
    /// questions remain keyed by session and reappear when that task is
    /// opened again.
    pub(super) fn clear_selected_session_presentation(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.pages.reset_for_navigation();
        if self.first_send_waiting_for_mcp {
            self.withdraw_first_send(cx);
        }
        let left = self.selected_session.clone();
        if self.btw.is_some() {
            self.close_side_thread(cx);
        }
        // Another task's context is its own. Compactions are kept by task,
        // so one under way still shows on coming back.
        self.frame_on_landing = false;
        self.frame_arrived = None;
        self.ledger_context_tokens = 0;
        self.context_limit = 0;
        self.forget_context_reads();
        self.subagent_epoch += 1;
        self.subagents.clear();
        self.tool_summaries.clear();
        self.release_all_pictures();
        self.picture_rows_read.clear();
        self.attachment_requests.clear();
        self.attachment_failures.clear();
        self.attachment_queue.clear();
        self.attachment_viewport = 0..0;
        self.toggled_tools.clear();
        self.toggled_chunks.clear();
        self.invalidate_turn_timing();
        self.step_permissions.clear();
        self.turn_changes.clear();
        self.open_changes.clear();
        // Release the hold while the previous session id is still selected.
        self.abandon_queue_edit(cx);
        self.selected_session = None;
        // Leaving a draft ends it; "New Task" starts the next one itself.
        self.draft = false;
        self.scratch_project = false;
        self.draft_mcp_defaults = None;
        self.draft_mcp_changes.clear();
        // The empty screen uses the default, not the last task's model.
        self.restore_default_model(cx);
        self.sync_sidebar_selection(cx);
        self.set_queue(Vec::new());
        self.replace_timeline(Vec::new());
        self.reset_transcript_view(cx);
        self.reset_question_card(cx);
        self.refresh_session_mcp(cx);
        left
    }

    /// Restart the state that belongs to the transcript on screen: the
    /// text selection, the summary slots, scrolling, and open overlays.
    fn reset_transcript_view(&mut self, cx: &mut Context<Self>) {
        // Ordinals restart with the transcript; drop any stale selection.
        if let Some(selection) = &self.selection {
            selection.update(cx, |selection, _| selection.clear());
        }
        // Summaries in flight belong to the previous screen state; their
        // results are dropped and the queue restarts.
        self.summary_generation += 1;
        self.summary_inflight.clear();
        self.summary_queue.clear();
        self.summary_requests.clear();
        self.unsaved_summaries.clear();
        self.output_summaries.clear();
        self.list_state.scroll_to_end();
        self.awaiting_first_token = false;
        if self.lightbox.take().is_some() {
            self.screen_focus_pending = true;
        }
        self.lightbox_attachment = None;
        self.lightbox_previous_focus = None;
        self.lightbox_focus_pending = false;
        self.popup.close(cx);
    }

    /// Make `session` the one on screen. `stored_summaries` are the tool
    /// summaries loaded with its snapshot; they land after the per-task
    /// caches of the previous task are dropped.
    fn set_active_session(
        &mut self,
        mut session: AgentSessionSummary,
        timeline: Vec<AgentTimelineItem>,
        stored_summaries: HashMap<String, SharedString>,
        cx: &mut Context<Self>,
    ) {
        // A snapshot read before a mode change this window has heard of
        // keeps that change; one from an earlier connection was admitted
        // by its caller.
        self.admit_session(&mut session, self.host_recovery.epoch, cx);
        let transferring_first_send = self.pending_first_send.is_some();
        let changed = self.selected_session.as_deref() != Some(session.id.as_str());
        if changed && !transferring_first_send {
            self.abandon_queue_edit(cx);
        }
        // Every snapshot installation completes the matching open, including
        // recovery and a newly created task. Keep a newer pending open intact.
        self.finish_loading(&session.id);
        if changed {
            // Everything the previous task showed goes; the new task's own
            // subagents and summaries arrive with the snapshot below.
            self.clear_selected_session_presentation(cx);
        } else {
            // Same task, fresh snapshot: keep its caches, restart the view.
            self.abandon_queue_edit(cx);
            self.reset_transcript_view(cx);
        }
        self.tool_summaries.extend(stored_summaries);
        let project_root = session.project_root.clone();
        // Opening the task is what reads how its last run ended, so the
        // unread or failed marker goes. Only an explicit settle ever moves
        // a task out of the active inbox.
        if self.visible {
            self.mark_seen(&session.id);
        }
        self.selected_session = Some(session.id.clone());
        self.draft = false;
        if transferring_first_send
            && self.composer_draft_target == crate::settings::ComposerDraftTarget::NewTask
        {
            self.transfer_new_task_draft_to_session(&session.id, cx);
        } else {
            self.switch_composer_draft(self.active_draft_target(), cx);
        }
        self.sync_sidebar(cx);
        let previous_root = self.project_root.clone();
        if self.set_project_context(Some(project_root.clone()), cx) && previous_root.is_some() {
            // Working in another project makes it the default for new
            // tasks and the next launch, as the project selector does. An
            // archived task under a removed project restores that project.
            self.persist_project_root(project_root, true, cx);
        }
        self.set_queue(Vec::new());
        self.permission_mode = self.shown_permission_mode(&session);
        let model = self.selected_model.clone();
        self.apply_session_model(&session, cx);
        if self.selected_model == model {
            // Another task's context, or a fresh snapshot of this one, such
            // as a reconnect's, after which a turn or a compaction may have
            // moved it; a model change has already asked.
            self.refresh_context_usage(cx);
        }
        self.replace_timeline(timeline);
        self.load_attachment_images(cx);
        self.refresh_subagents(cx);
        self.summarize_loaded_tools(cx);
        // Questions stay queued per session; the card for this session
        // starts on its first step with nothing picked.
        self.reset_question_card(cx);
        self.refresh_session_mcp(cx);
        // A run already going on this task got no poller while it was off
        // screen (Started fired for an unselected task).
        if let Some(session_id) = self
            .selected_session
            .clone()
            .filter(|id| self.active_runs.contains_key(id))
        {
            self.start_usage_poller(session_id, cx);
        }
        self.check_unresolved_sends(cx);
        cx.notify();
    }

    /// The question shown for the selected session, if any. Other
    /// sessions' questions stay queued until the user switches to them.
    fn current_question(&self) -> Option<&PendingQuestion> {
        let selected = self.selected_session.as_deref()?;
        self.pending_questions
            .iter()
            .find(|question| question.session_id == selected)
    }

    /// Start the displayed card over: drop the step state and the answer
    /// input, then recreate the input when a question is showing.
    fn reset_question_card(&mut self, cx: &mut Context<Self>) {
        self.question_selected.clear();
        self.question_step = 0;
        self.question_step_answers.clear();
        self.question_collapsed = false;
        if let Some(input) = self.pending_question_input.take() {
            input.update(cx, |input, cx| input.clear(cx));
        }
        if self.current_question().is_some() {
            self.ensure_question_input(cx);
            self.question_focus_pending = true;
        }
    }

    /// Look up what the catalog says about the selected model once.
    fn refresh_model_catalog(&mut self, cx: &mut Context<Self>) {
        let Some(model) = self.selected_model.clone() else {
            return;
        };
        if self.model_catalog.contains_key(&model) {
            return;
        }
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let lookup = model.clone();
        self.call(
            async move { backend.model_catalog_entry(&user_id, &lookup).await },
            cx,
            move |this, result, cx| {
                if let Ok(Some(entry)) = result {
                    this.model_catalog.insert(model, entry);
                    cx.notify();
                }
            },
        );
    }

    fn selected_model_entry(&self) -> Option<&CatalogEntry> {
        self.selected_model
            .as_ref()
            .and_then(|model| self.model_catalog.get(model))
    }

    fn selected_model_supports_vision(&self) -> bool {
        self.selected_model_entry()
            .and_then(|entry| entry.vision)
            .unwrap_or(false)
    }

    /// The selected model's context window, which its runs compact at. An
    /// unknown one leaves the runtime's default.
    fn selected_model_context_window(&self) -> Option<usize> {
        self.selected_model_entry()
            .and_then(|entry| entry.context_window)
            .and_then(|window| usize::try_from(window).ok())
    }

    /// Reload the skill slash commands for the current project root.
    pub fn refresh_slash_commands(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let working_dir = self.project_root.clone();
        let requested_root = working_dir.clone();
        self.call(
            async move { backend.list_slash_commands(&user_id, working_dir).await },
            cx,
            move |this, result, cx| {
                if this.project_root == requested_root
                    && let Ok(commands) = result
                {
                    this.slash_commands = commands;
                    if let Some(composer) = this.composer.clone() {
                        this.composer_changed(&composer, cx);
                    }
                    cx.notify();
                }
            },
        );
    }

    /// Reload the integrations chip: the selected task's servers, or on
    /// the draft the rows a new task would get. Before, opening the chip
    /// on the draft emptied it.
    pub fn refresh_session_mcp(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            if self.draft {
                self.refresh_draft_mcp(cx);
            } else {
                self.set_session_mcp(Vec::new());
            }
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let target = session_id.clone();
        self.call(
            async move { backend.list_session_mcp_servers(&user_id, &target).await },
            cx,
            move |this, result, cx| {
                if this.selected_session.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                match result {
                    Ok(servers) => this.set_session_mcp(servers),
                    Err(message) => log::debug!("mcp list failed: {message}"),
                }
                cx.notify();
            },
        );
    }

    /// Load the integrations a new task would start with, for the draft's
    /// chip: the configured MCP servers with their defaults and the
    /// curated integrations (external agents, CUA), so they can be
    /// switched on for the first turn. The rows on screen stay until the
    /// fresh ones land, and the user's toggles carry over.
    fn refresh_draft_mcp(&mut self, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let root = self.project_root.clone();
        let requested_root = root.clone();
        self.draft_mcp_generation += 1;
        self.draft_mcp_failed = false;
        let generation = self.draft_mcp_generation;
        let selection_generation = self.selection_generation;
        self.call(
            async move {
                let (servers, integrations) = tokio::join!(
                    async {
                        match root {
                            Some(root) => backend.list_project_mcp_servers(&user_id, &root).await,
                            None => backend.list_mcp_servers(&user_id).await,
                        }
                    },
                    backend.list_integrations(&user_id)
                );
                // The configured servers are the chip's floor; a catalog
                // that cannot be read costs only the curated rows.
                let integrations = integrations.unwrap_or_else(|message| {
                    log::debug!("integration list failed: {message}");
                    Vec::new()
                });
                Ok(draft_mcp_rows(servers?, &integrations))
            },
            cx,
            move |this, result, cx| {
                if !this.draft
                    || this.project_root != requested_root
                    || this.draft_mcp_generation != generation
                    || this.selection_generation != selection_generation
                {
                    return;
                }
                match result {
                    Ok(rows) => {
                        this.set_draft_mcp_defaults(rows);
                        if this.first_send_waiting_for_mcp {
                            this.first_send_waiting_for_mcp = false;
                            if let Some(action) = this.pending_first_send.take() {
                                this.create_for_first_send(action, cx);
                            }
                        }
                    }
                    Err(message) if this.first_send_waiting_for_mcp => this.fail_new_session(
                        UiText::context(
                            "chat-project-integrations-load-failed",
                            "error",
                            message.into(),
                        ),
                        cx,
                    ),
                    Err(message) => {
                        log::debug!("mcp list failed: {message}");
                        this.draft_mcp_failed = true;
                    }
                }
                cx.notify();
            },
        );
    }

    /// Install the rows a new task would start with. Toggles the user made
    /// on rows that still exist are applied over them; the others go.
    fn set_draft_mcp_defaults(&mut self, defaults: Vec<AgentSessionMcpServer>) {
        self.draft_mcp_changes.retain(|change| {
            defaults
                .iter()
                .any(|row| same_integration(&row.name, row.kind, &change.name, change.kind))
        });
        let mut rows = defaults.clone();
        for save in &self.project_mcp_saves {
            if self.project_root.as_deref() == Some(save.root.as_str())
                && let Some(row) = rows.iter_mut().find(|row| {
                    same_integration(
                        &row.name,
                        row.kind,
                        &save.name,
                        AgentSessionIntegrationKind::Mcp,
                    )
                })
            {
                row.enabled = save.enabled;
            }
        }
        for row in &mut rows {
            if let Some(change) = self
                .draft_mcp_changes
                .iter()
                .find(|change| same_integration(&change.name, change.kind, &row.name, row.kind))
            {
                row.enabled = change.enabled;
            }
        }
        self.draft_mcp_defaults = Some(defaults);
        self.set_session_mcp(rows);
    }

    /// The MCP servers the create request starts: every configured server
    /// and curated MCP integration switched on in the draft, so one the
    /// user switched off never starts. `None` while the rows have not
    /// loaded, so the task takes the defaults rather than nothing.
    fn draft_mcp_names(&self) -> Option<Vec<String>> {
        self.draft_mcp_defaults.as_ref()?;
        Some(
            self.session_mcp
                .iter()
                .filter(|row| row.kind == AgentSessionIntegrationKind::Mcp && row.enabled)
                .map(|row| row.name.clone())
                .collect(),
        )
    }

    fn toggle_session_mcp(
        &mut self,
        name: String,
        kind: AgentSessionIntegrationKind,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = self.selected_session.clone() else {
            // The draft: custom choices also become this project's defaults.
            if let Some(server) = self
                .session_mcp
                .iter_mut()
                .find(|server| same_integration(&server.name, server.kind, &name, kind))
            {
                server.enabled = enabled;
            }
            self.count_enabled_integrations();
            self.draft_mcp_changes
                .retain(|change| !same_integration(&change.name, change.kind, &name, kind));
            self.draft_mcp_changes.push(DraftMcpChange {
                name: name.clone(),
                kind,
                enabled,
            });
            if self.draft
                && is_custom_mcp(&name, kind)
                && let Some(root) = self.project_root.clone()
            {
                let pending = usize::from(self.project_mcp_save_pending);
                if let Some(save) = self
                    .project_mcp_saves
                    .iter_mut()
                    .skip(pending)
                    .find(|save| {
                        save.root == root
                            && same_integration(
                                &save.name,
                                AgentSessionIntegrationKind::Mcp,
                                &name,
                                kind,
                            )
                    })
                {
                    save.enabled = enabled;
                } else {
                    self.project_mcp_saves.push_back(ProjectMcpSave {
                        root,
                        name,
                        enabled,
                    });
                }
                self.save_next_project_mcp(cx);
            }
            cx.notify();
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let target = session_id.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<Vec<maple_agent::agent::AgentSessionMcpServer>>(
                        "set_session_mcp_server_enabled",
                        (&user_id, &target, &name, kind, enabled),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                if this.selected_session.as_deref() != Some(session_id.as_str()) {
                    return;
                }
                match result {
                    Ok(servers) => this.set_session_mcp(servers),
                    Err(message) => this.notice = Some(message.into()),
                }
                cx.notify();
            },
        );
    }

    fn save_next_project_mcp(&mut self, cx: &mut Context<Self>) {
        if self.project_mcp_save_pending {
            return;
        }
        let Some(save) = self.project_mcp_saves.front() else {
            return;
        };
        let root = save.root.clone();
        let name = save.name.clone();
        let enabled = save.enabled;
        self.project_mcp_save_pending = true;
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let target = root.clone();
        let server = name.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<()>(
                        "set_project_mcp_server_enabled",
                        (&user_id, &target, &server, enabled),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                this.project_mcp_saves.pop_front();
                this.project_mcp_save_pending = false;
                match result {
                    Err(message) => {
                        this.notice = Some(UiText::context_args(
                            "chat-project-integration-save-failed",
                            [
                                ("name", name.into()),
                                ("project", this.sidebar.read(cx).root_name(&root).into()),
                            ],
                            "error",
                            message.into(),
                        ));
                        cx.notify();
                    }
                    Ok(()) if this.draft && this.project_root.as_deref() == Some(root.as_str()) => {
                        // A read begun before this save must not restore its old default.
                        this.refresh_draft_mcp(cx);
                    }
                    Ok(()) => {}
                }
                this.save_next_project_mcp(cx);
            },
        );
    }

    /// Persist the mode for the selected task; it applies from the task's
    /// next tool call. On the draft it is screen state, applied when the
    /// task is created, and the next new task starts from it.
    pub(super) fn set_permission_mode(
        &mut self,
        mode: AgentPermissionMode,
        cx: &mut Context<Self>,
    ) {
        let Some(session_id) = self.selected_session.clone() else {
            self.permission_mode = mode;
            self.new_task_permission_mode = mode;
            crate::settings::update_settings_in_background(move |settings| {
                settings.new_task_permission_mode = Some(mode);
            });
            cx.notify();
            return;
        };
        let previous = self.permission_mode;
        self.permission_mode = mode;
        cx.notify();
        let carried = self.carried_picks.contains_key(&session_id);
        match self.mode_saves.get_mut(&session_id) {
            // A change is on its way: the latest step goes when it lands.
            Some(save) if save.epoch == self.host_recovery.epoch => {
                save.next = (mode != save.sent).then_some(mode);
            }
            None if !carried => self.send_permission_mode(session_id.clone(), previous, mode, cx),
            // One sent before a reconnect only ends with its answer, which
            // says nothing of the mode the computer has reported since:
            // this pick goes now, against that mode, and replaces a step
            // carried across the reconnect.
            _ => {
                let before = self.host_permission_mode(&session_id).unwrap_or(previous);
                self.send_permission_mode(session_id.clone(), before, mode, cx);
            }
        }
        self.carried_picks.remove(&session_id);
    }

    fn send_permission_mode(
        &mut self,
        session_id: String,
        before: AgentPermissionMode,
        mode: AgentPermissionMode,
        cx: &mut Context<Self>,
    ) {
        let epoch = self.host_recovery.epoch;
        let revision = self.host_modes.get(&session_id).map(|known| known.revision);
        // The chip has shown a change on its way since the one this
        // replaces, if any.
        let since = self
            .mode_saves
            .get(&session_id)
            .map(|save| save.since)
            .or_else(|| self.carried_picks.get(&session_id).map(|pick| pick.since))
            .unwrap_or_else(motion::now);
        self.mode_saves.insert(
            session_id.clone(),
            ModeSave {
                before,
                sent: mode,
                next: None,
                epoch,
                revision,
                reported: false,
                since,
            },
        );
        self.schedule_mode_spinner(since, cx);
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let target = session_id.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<maple_agent::agent::AgentSessionSummary>(
                        "set_session_permission_mode",
                        (&user_id, &target, mode),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                this.answer_permission_mode(&session_id, before, epoch, result, cx)
            },
        );
    }

    /// The host answered a task's mode change sent on connection `epoch`.
    fn answer_permission_mode(
        &mut self,
        session_id: &str,
        before: AgentPermissionMode,
        epoch: u64,
        result: Result<AgentSessionSummary, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        if self.host_recovery.epoch == epoch {
            self.land_permission_mode(session_id, before, result, cx);
        } else {
            self.land_stale_permission_mode(session_id, epoch, result, cx);
        }
    }

    /// The host answered a task's mode change: send the step that waited
    /// behind it, if any, then show the answer.
    fn land_permission_mode(
        &mut self,
        session_id: &str,
        before: AgentPermissionMode,
        result: Result<AgentSessionSummary, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        let save = self.mode_saves.remove(session_id);
        let before = save.as_ref().map_or(before, |save| save.before);
        let reported = save.as_ref().is_some_and(|save| save.reported);
        let sent = save.as_ref().map(|save| (save.sent, save.revision));
        let since = save.as_ref().map(|save| save.since);
        if let Ok(answer) = &result {
            // The host's own answer: the task's mode is known again.
            self.mode_unconfirmed.remove(session_id);
            self.follow_mode_pick(session_id, answer);
        }
        if let (Ok(task), Some(next)) = (&result, save.and_then(|save| save.next)) {
            // The task now has this step's mode; a refused next one goes back to it.
            self.send_permission_mode(session_id.to_string(), task.permission_mode, next, cx);
            // It goes out after the change answered here, and so does its
            // number: made, the next has a higher one.
            if let Some(step) = self.mode_saves.get_mut(session_id) {
                step.revision = step.revision.max(task.permission_mode_revision);
                step.since = since.unwrap_or(step.since);
            }
        }
        let row = self
            .sessions
            .iter()
            .find(|task| task.id == session_id)
            .cloned();
        match (result, row) {
            // The host numbers its changes, so the answer takes its place
            // among the events by its number: an event it overtook is
            // older and keeps the answer's mode, and another window's
            // newer change keeps its own over the answer.
            // Only its mode: events since may have renamed or moved the
            // task, and the row has them, or deleted it, which the answer
            // does not bring back.
            (Ok(mut answer), _) if answer.permission_mode_revision.is_some() => {
                // Admitting it settles the chip, even on a row that was
                // already this with the chip still on the change.
                self.admit_session(&mut answer, self.host_recovery.epoch, cx);
                self.take_reported_mode(&answer, cx);
                cx.notify();
            }
            // A host without the numbers. An event reported this change's
            // mode, and the task's row holds whatever the events said
            // since. The answer has no place in their order: if they
            // agree, the row stands; if not, either could be the newer,
            // such as another window's change after this one, or an older
            // event while this one's is still to come. The row then takes
            // the mode that does more without asking until the next event
            // settles it, so the chip never shows less than the host may
            // allow.
            (Ok(answer), Some(mut row)) if reported => {
                let mode = more_permissive(row.permission_mode, answer.permission_mode);
                if row.permission_mode != mode {
                    row.permission_mode = mode;
                    self.upsert_session(row, cx);
                } else if self.selected_session.as_deref() == Some(session_id) {
                    self.permission_mode = self.shown_permission_mode(&row);
                }
                cx.notify();
            }
            // The answer was lost on its way back, and the host may have
            // made the change.
            (Err(failure), row) if mode_save_uncertain(&failure) && sent.is_some() => {
                let (sent, revision) = sent.unwrap_or((before, None));
                let change = LostModeChange {
                    before,
                    sent,
                    epoch: self.host_recovery.epoch,
                    revision,
                };
                self.confirm_permission_mode(session_id, change, row, failure, cx);
            }
            // No event has reported it yet, so every one heard is older and
            // the answer is the host's latest word.
            (result, _) => self.finish_permission_mode_change(session_id, before, result, cx),
        }
        if !self.mode_saves.contains_key(session_id) {
            // The last step is answered: files waiting for it go. A message
            // is sent again by the user, under the mode the chip now shows.
            self.dispatch_prepared_uploads(cx);
        }
    }

    /// A change to `change.sent` went unanswered, and the host may have
    /// made it. Until a report of the task's mode settles it, the chip
    /// shows the one of `sent` and the task's mode before it that allows
    /// more, so it never shows less access than the task may have, and
    /// nothing starts on the task (`mode_change_pending`). A report the
    /// host numbered after the change went out on this connection already
    /// says which mode the task has, so then nothing waits. A coded refusal
    /// still puts the chip back (`finish_permission_mode_change`).
    fn confirm_permission_mode(
        &mut self,
        session_id: &str,
        change: LostModeChange,
        row: Option<AgentSessionSummary>,
        failure: UiFailure,
        cx: &mut Context<Self>,
    ) {
        if change.epoch == self.host_recovery.epoch
            && let Some(floor) = change.revision
            && self
                .host_modes
                .get(session_id)
                .is_some_and(|known| known.revision > floor)
        {
            self.settle_mode_chip(session_id);
            cx.notify();
            return;
        }
        self.mode_reads += 1;
        self.mode_unconfirmed.insert(
            session_id.to_string(),
            UnconfirmedMode {
                read: self.mode_reads,
                sent: change.sent,
                epoch: change.epoch,
                revision: change.revision,
            },
        );
        let had = row
            .as_ref()
            .map_or(change.before, |row| row.permission_mode);
        self.show_task_mode(session_id, more_permissive(had, change.sent), cx);
        self.notice = Some(UiText::context(
            "chat-mode-unconfirmed",
            "message",
            failure.into(),
        ));
        self.read_task_mode(session_id, cx);
    }

    /// Ask the host which mode a task has, for a change that went
    /// unanswered (`confirm_permission_mode`).
    fn read_task_mode(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let Some(read) = self.mode_unconfirmed.get(session_id).map(|lost| lost.read) else {
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let target = session_id.to_string();
        let session_id = session_id.to_string();
        let epoch = self.host_recovery.epoch;
        self.call_semantic(
            async move {
                let reply = backend
                    .call_presented::<maple_agent::store::NavigationGetTasksReply>(
                        "get_tasks",
                        (
                            &user_id,
                            crate::backend::GetTasksRequest {
                                tasks: vec![target.clone()],
                            },
                        ),
                    )
                    .await
                    .map_err(UiFailure::from)?;
                Ok::<_, UiFailure>(
                    reply
                        .tasks
                        .into_iter()
                        .find(|task| task.uuid == target)
                        .map(crate::backend::summary_to_session),
                )
            },
            cx,
            move |this, result, cx| this.land_task_mode(&session_id, read, epoch, result, cx),
        );
    }

    /// The host's word on the mode of a task whose change went unanswered,
    /// read on connection `epoch`, admitted as any report is. A report
    /// numbered after the change settles it; an older one, a failed read or
    /// one from before a reconnect keeps the task waiting for another.
    fn land_task_mode(
        &mut self,
        session_id: &str,
        read: u64,
        epoch: u64,
        result: Result<Option<AgentSessionSummary>, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        if self.mode_unconfirmed.get(session_id).map(|lost| lost.read) != Some(read) {
            return;
        }
        let task = match result {
            Ok(task) => task,
            Err(failure) => {
                log::debug!("Cannot read the task's mode: {failure:?}");
                return;
            }
        };
        if epoch != self.host_recovery.epoch {
            // The read sent since the reconnect settles it.
            return;
        }
        if let Some(mut task) = task {
            self.admit_session(&mut task, epoch, cx);
            if self
                .mode_unconfirmed
                .get(session_id)
                .is_some_and(|lost| self.unconfirmed_floor(lost).is_none())
            {
                self.mode_unconfirmed.remove(session_id);
            }
            self.show_task_mode(session_id, task.permission_mode, cx);
        } else {
            self.mode_unconfirmed.remove(session_id);
        }
        if !self.mode_change_pending(session_id) {
            self.dispatch_prepared_uploads(cx);
        }
        cx.notify();
    }

    /// The number of a task's mode as its unanswered change went out, while
    /// reports can be ordered against it: from a host that numbers its
    /// changes, on the connection the change went out on. None otherwise,
    /// when only the task's mode, read afresh, settles the change.
    fn unconfirmed_floor(&self, lost: &UnconfirmedMode) -> Option<u64> {
        lost.revision
            .filter(|_| lost.epoch == self.host_recovery.epoch)
    }

    /// A report of the mode of a task whose change went unanswered, as
    /// admitted (`admit_session`), numbered `reported` if heard on this
    /// connection with a number. Numbered after the task's mode as the
    /// change went out, it says which mode the task has: the change is
    /// settled, and sends waiting for it go. Any other report the numbers
    /// order keeps the task on the mode that allows more of its own and the
    /// change's, since the change may still be made.
    fn hold_unconfirmed_mode(
        &mut self,
        session: &mut AgentSessionSummary,
        reported: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        let Some(lost) = self.mode_unconfirmed.get(&session.id).copied() else {
            return;
        };
        let Some(floor) = self.unconfirmed_floor(&lost) else {
            return;
        };
        if reported.is_some_and(|revision| revision > floor) {
            self.mode_unconfirmed.remove(&session.id);
            // Once the report has landed wherever it goes.
            let screen = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = screen.update(cx, |this, cx| this.dispatch_prepared_uploads(cx));
            });
            return;
        }
        session.permission_mode = more_permissive(session.permission_mode, lost.sent);
        if let Some(revision) = session.permission_mode_revision {
            self.host_modes.insert(
                session.id.clone(),
                HostMode {
                    revision,
                    mode: session.permission_mode,
                },
            );
        }
    }

    /// Read again the mode of every task whose change went unanswered,
    /// such as after a reconnect, when the last read may have been lost too.
    fn read_unconfirmed_modes(&mut self, cx: &mut Context<Self>) {
        let unconfirmed: Vec<String> = self.mode_unconfirmed.keys().cloned().collect();
        for session_id in unconfirmed {
            self.read_task_mode(&session_id, cx);
        }
    }

    /// Show `mode` as the mode a task has: its row takes it, and the chip
    /// follows unless a change is on its way.
    fn show_task_mode(
        &mut self,
        session_id: &str,
        mode: AgentPermissionMode,
        cx: &mut Context<Self>,
    ) {
        let row = self
            .sessions
            .iter()
            .find(|task| task.id == session_id)
            .cloned();
        if let Some(mut row) = row.filter(|row| row.permission_mode != mode) {
            row.permission_mode = mode;
            self.upsert_session(row, cx);
        } else if self.selected_session.as_deref() == Some(session_id) {
            self.permission_mode = self.picked_mode(session_id).unwrap_or(mode);
        }
        cx.notify();
    }

    /// An answer to a change sent before a reconnect. Its number may be
    /// older than what the computer reported since, so it only ends the
    /// change, if no pick since replaced it, and sends nothing: a step
    /// carried behind it waits for the recovery (`send_carried_picks`),
    /// unless a refusal drops it.
    fn land_stale_permission_mode(
        &mut self,
        session_id: &str,
        epoch: u64,
        result: Result<AgentSessionSummary, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        let ended = self
            .mode_saves
            .get(session_id)
            .filter(|save| save.epoch == epoch)
            .map(|save| LostModeChange {
                before: save.before,
                sent: save.sent,
                epoch,
                revision: save.revision,
            });
        if ended.is_some() {
            self.mode_saves.remove(session_id);
        }
        self.settle_mode_chip(session_id);
        // A refusal is news only of the change it ended; a pick since has
        // its own answer to come.
        if let (Some(change), Err(failure)) = (ended, result) {
            if mode_save_uncertain(&failure) {
                let row = self
                    .sessions
                    .iter()
                    .find(|task| task.id == session_id)
                    .cloned();
                self.confirm_permission_mode(session_id, change, row, failure, cx);
            } else {
                // A step behind a refused change is dropped with it, as on
                // one connection.
                if self.carried_picks.remove(session_id).is_some() {
                    self.settle_mode_chip(session_id);
                }
                self.notice = Some(UiText::context(
                    "chat-mode-failed",
                    "message",
                    failure.into(),
                ));
            }
        }
        if !self.mode_change_pending(session_id) {
            self.dispatch_prepared_uploads(cx);
        }
        cx.notify();
    }

    /// The host's events reported `session`. Once one reports the mode of
    /// the change on its way, the events may include the change's own. Only
    /// an answer without a mode number reads this.
    fn note_reported_session(&mut self, session: &AgentSessionSummary) {
        self.modes_heard.insert(session.id.clone());
        if let Some(save) = self.mode_saves.get_mut(&session.id)
            && save.sent == session.permission_mode
        {
            save.reported = true;
        }
    }

    /// Every task summary passes here before it reaches a row or the chip,
    /// heard on connection `epoch`, so the highest mode number holds and an
    /// older summary never moves the chip back. Numbers belong to one
    /// connection: one from an earlier connection brings no mode of its own.
    fn admit_session(
        &mut self,
        session: &mut AgentSessionSummary,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.host_recovery.epoch {
            session.permission_mode_revision = None;
            session.permission_mode = self
                .host_permission_mode(&session.id)
                .unwrap_or(AgentPermissionMode::FullAccess);
        }
        let reported = session.permission_mode_revision;
        let known = self.host_modes.get(&session.id).copied();
        match (session.permission_mode_revision, known) {
            (Some(revision), Some(known)) if revision < known.revision => {
                session.permission_mode = known.mode;
                session.permission_mode_revision = Some(known.revision);
            }
            (Some(revision), _) => {
                self.host_modes.insert(
                    session.id.clone(),
                    HostMode {
                        revision,
                        mode: session.permission_mode,
                    },
                );
            }
            (None, Some(known)) => {
                session.permission_mode = known.mode;
                session.permission_mode_revision = Some(known.revision);
            }
            (None, None) => return,
        }
        self.hold_unconfirmed_mode(session, reported, cx);
        self.settle_mode_chip(&session.id);
    }

    /// A summary heard for its mode alone, read on connection `epoch`,
    /// such as a reloaded transcript's or a task page's: the task's row and
    /// the chip take its mode if it is the newest heard (`admit_session`).
    /// One without a number, from a host without them, leaves both alone.
    pub(super) fn admit_reported_mode(
        &mut self,
        mut session: AgentSessionSummary,
        epoch: u64,
        cx: &mut Context<Self>,
    ) {
        let shown = self.permission_mode;
        self.admit_session(&mut session, epoch, cx);
        if session.permission_mode_revision.is_some() {
            self.take_reported_mode(&session, cx);
        }
        if self.permission_mode != shown {
            cx.notify();
        }
    }

    /// Give the task's row here and in the sidebar, if they have one, the
    /// mode and the number of `session`, as admitted (`admit_session`):
    /// only those, as a row holds what the events and pages since brought
    /// otherwise, such as a move to another section, and a task no longer
    /// listed stays unlisted.
    fn take_reported_mode(&mut self, session: &AgentSessionSummary, cx: &mut Context<Self>) {
        if let Some(row) = self.sessions.iter_mut().find(|row| row.id == session.id) {
            row.permission_mode = session.permission_mode;
            row.permission_mode_revision = session.permission_mode_revision;
        }
        self.sidebar
            .update(cx, |sidebar, _| sidebar.take_reported_mode(session));
    }

    /// A task action's result, such as a move to another state or a
    /// rename (`renamed`), asked for on connection `epoch`. One from an
    /// earlier connection may be older than what the computer has reported
    /// since, as a recovery's snapshot of the task: its title, state and
    /// mode change nothing, nor does it navigate. A rename's may also be
    /// newer than the snapshot, so the computer is asked for the task's
    /// title now (`reconcile_task`). Returns whether it is from this
    /// connection, for the caller to apply in full.
    pub(super) fn admit_task_result(
        &mut self,
        session: &mut AgentSessionSummary,
        epoch: u64,
        renamed: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if epoch == self.host_recovery.epoch {
            self.admit_session(session, epoch, cx);
            return true;
        }
        if renamed {
            self.reconcile_task(&session.id, cx);
        }
        false
    }

    /// Ask the computer for a task as it is now, after a task action's
    /// result from an earlier connection that may be newer than the
    /// snapshot since, such as a rename or a delete made after it was read.
    fn reconcile_task(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let target = session_id.to_string();
        let session_id = session_id.to_string();
        let epoch = self.host_recovery.epoch;
        self.call_semantic(
            async move {
                let reply = backend
                    .call_presented::<maple_agent::store::NavigationGetTasksReply>(
                        "get_tasks",
                        (
                            &user_id,
                            crate::backend::GetTasksRequest {
                                tasks: vec![target.clone()],
                            },
                        ),
                    )
                    .await
                    .map_err(UiFailure::from)?;
                Ok::<_, UiFailure>(
                    reply
                        .tasks
                        .into_iter()
                        .find(|task| task.uuid == target)
                        .map(crate::backend::summary_to_session),
                )
            },
            cx,
            move |this, result, cx| this.land_reconciled_task(&session_id, epoch, result, cx),
        );
    }

    /// The computer's word on a task asked for on connection `epoch`
    /// (`reconcile_task`): the task's row takes it, if this window lists
    /// the task, and a task the computer no longer has leaves the list. An
    /// answer from before another reconnect, or a read that failed, leaves
    /// the row as that reconnect's snapshot and the events since have it.
    pub(super) fn land_reconciled_task(
        &mut self,
        session_id: &str,
        epoch: u64,
        result: Result<Option<AgentSessionSummary>, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        if epoch != self.host_recovery.epoch {
            return;
        }
        match result {
            Ok(Some(mut task)) => {
                if self.sessions.iter().any(|row| row.id == session_id) {
                    // Its mode takes its place among the reports heard.
                    self.admit_session(&mut task, epoch, cx);
                    self.upsert_session(task, cx);
                }
            }
            Ok(None) => self.remove_session(session_id, cx),
            Err(failure) => log::warn!("Cannot read the task again: {failure:?}"),
        }
        cx.notify();
    }

    /// A new connection to the computer begins. The mode numbers heard on
    /// the last one are forgotten, from rows here and in the sidebar too,
    /// which keep their modes: none of them can say whether it is older
    /// than what the computer says next. A step waiting behind a change
    /// sent before is kept until the recovery reports its task's mode
    /// (`send_carried_picks`); the change itself ends with its answer.
    fn begin_host_epoch(&mut self, cx: &mut Context<Self>) {
        self.host_recovery.epoch += 1;
        let epoch = self.host_recovery.epoch;
        self.host_modes.clear();
        self.modes_heard.clear();
        for session in &mut self.sessions {
            session.permission_mode_revision = None;
        }
        for (session_id, save) in &mut self.mode_saves {
            if let Some(mode) = save.next.take() {
                self.carried_picks.insert(
                    session_id.clone(),
                    CarriedPick {
                        mode,
                        since: save.since,
                    },
                );
            }
        }
        if let Some(selected) = self.selected_session.clone() {
            self.settle_mode_chip(&selected);
        }
        self.sidebar
            .update(cx, |sidebar, _| sidebar.begin_host_epoch(epoch));
    }

    /// The connection this window's requests go out on now, which a reply
    /// is admitted by (`admit_session`).
    pub(crate) fn host_epoch(&self) -> u64 {
        self.host_recovery.epoch
    }

    /// Begin a new connection to the computer, as a reconnect does.
    #[cfg(test)]
    pub(crate) fn begin_host_epoch_for_test(&mut self, cx: &mut Context<Self>) {
        self.begin_host_epoch(cx);
    }

    /// Take a list of the computer's task rows, read on connection
    /// `epoch`, such as a task page. A row can bring a task's newer mode
    /// before its event does: the selected task's chip follows it now,
    /// since the event, the same as the row, will change nothing. Returns
    /// whether the chip moved.
    fn adopt_sessions(
        &mut self,
        mut sessions: Vec<AgentSessionSummary>,
        epoch: u64,
        cx: &mut Context<Self>,
    ) -> bool {
        let shown = self.permission_mode;
        for session in &mut sessions {
            self.admit_session(session, epoch, cx);
        }
        self.sessions = sessions;
        self.permission_mode != shown
    }

    /// The mode a task's computer last reported: the newest by number,
    /// else its row's.
    fn host_permission_mode(&self, session_id: &str) -> Option<AgentPermissionMode> {
        self.host_modes
            .get(session_id)
            .map(|known| known.mode)
            .or_else(|| {
                self.sessions
                    .iter()
                    .find(|task| task.id == session_id)
                    .map(|task| task.permission_mode)
            })
    }

    /// Whether something sent under `sent`, the task's mode then, waits
    /// unsent rather than go under the task's mode now; with `any_change`,
    /// as for a skill, so does any change numbered since, even one back.
    /// After a reconnect, the computer must have reported the task's mode
    /// since: numbered, if it numbers them, else in the recovery's snapshot
    /// or an event since, which leave it in the task's row.
    pub(super) fn mode_held(
        &self,
        session_id: &str,
        sent: SentMode,
        any_change: bool,
    ) -> Option<ModeHeld> {
        let known = self.host_modes.get(session_id);
        let now = if sent.epoch == self.host_recovery.epoch {
            if any_change && known.map(|known| known.revision) != sent.revision {
                return Some(ModeHeld::Changed);
            }
            self.host_permission_mode(session_id)
        } else if let Some(known) = known {
            Some(known.mode)
        } else if sent.revision.is_some()
            || !self.host_modes.is_empty()
            || !self.modes_heard.contains(session_id)
        {
            return Some(ModeHeld::Unconfirmed);
        } else {
            self.host_permission_mode(session_id)
        };
        (now != sent.mode).then_some(ModeHeld::Changed)
    }

    /// The mode last picked for a task that has yet to land: a step
    /// waiting to go, else the change on its way.
    fn picked_mode(&self, session_id: &str) -> Option<AgentPermissionMode> {
        self.carried_picks
            .get(session_id)
            .map(|pick| pick.mode)
            .or_else(|| {
                self.mode_saves
                    .get(session_id)
                    .map(|save| save.next.unwrap_or(save.sent))
            })
    }

    /// Show on the selected task's chip what it has now: a change still on
    /// its way, else the mode its computer last reported.
    fn settle_mode_chip(&mut self, session_id: &str) {
        if self.selected_session.as_deref() != Some(session_id) {
            return;
        }
        if let Some(mode) = self
            .picked_mode(session_id)
            .or_else(|| self.host_permission_mode(session_id))
        {
            self.permission_mode = mode;
        }
    }

    /// The selected task's mode chip: while a change is on its way, the
    /// mode picked as pending and the mode that still applies, or a step
    /// ahead of it that allows more and may apply first.
    pub(super) fn mode_chip(&self) -> ModeChip {
        let settled = ModeChip {
            mode: self.permission_mode,
            still_applies: None,
            may_apply: None,
        };
        let Some(session_id) = self.selected_session.as_deref() else {
            return settled;
        };
        let save = self.mode_saves.get(session_id);
        let carried = self.carried_picks.contains_key(session_id);
        if save.is_none() && !carried {
            return settled;
        }
        // A step waiting behind a change, or across a reconnect.
        let waiting = carried || save.is_some_and(|save| save.next.is_some());
        let still = self
            .host_permission_mode(session_id)
            .or(save.map(|save| save.before))
            .unwrap_or(AgentPermissionMode::FullAccess);
        if !waiting && still == self.permission_mode {
            return settled;
        }
        let may_apply = save
            .filter(|_| waiting)
            .map(|save| save.sent)
            .filter(|sent| more_permissive(still, *sent) != still);
        ModeChip {
            still_applies: Some(still),
            may_apply,
            ..settled
        }
    }

    /// Whether the selected task's chip shows its spinner: only once a
    /// change has been on its way for `LOADING_SPINNER_DELAY`, so one that
    /// lands at once never flashes it. Its ink and words say so at once.
    pub(super) fn mode_spinner_due(&self) -> bool {
        let Some(session_id) = self.selected_session.as_deref() else {
            return false;
        };
        self.carried_picks
            .get(session_id)
            .map(|pick| pick.since)
            .or_else(|| self.mode_saves.get(session_id).map(|save| save.since))
            .is_some_and(|since| {
                motion::now().saturating_duration_since(since) >= LOADING_SPINNER_DELAY
            })
    }

    /// Repaint once a change that began at `since` is due its spinner.
    fn schedule_mode_spinner(&self, since: std::time::Instant, cx: &mut Context<Self>) {
        let wait =
            LOADING_SPINNER_DELAY.saturating_sub(motion::now().saturating_duration_since(since));
        if wait.is_zero() {
            return;
        }
        cx.spawn(async move |entity, cx| {
            cx.background_executor().timer(wait).await;
            entity
                .update(cx, |this, cx| {
                    if this.selected_mode_change_pending() {
                        cx.notify();
                    }
                })
                .ok();
        })
        .detach();
    }

    /// Send each step that waited behind a change when the connection
    /// ended, now that the recovery's snapshot says which mode its task
    /// has. One the task already has goes only while the change before it
    /// may still land after it; one for a task the snapshot does not
    /// report is dropped, and the notice says so.
    fn send_carried_picks(&mut self, cx: &mut Context<Self>) {
        let carried: Vec<String> = self.carried_picks.keys().cloned().collect();
        for session_id in carried {
            let pick = self.carried_picks[&session_id].mode;
            match self.host_permission_mode(&session_id) {
                Some(mode) if mode != pick || self.mode_saves.contains_key(&session_id) => {
                    self.send_permission_mode(session_id.clone(), mode, pick, cx);
                }
                Some(_) => {}
                None => {
                    self.notice = Some(UiText::key("chat-mode-pick-dropped"));
                    // No mode heard: the chip shows the one that allows most.
                    if self.is_selected(&session_id) && !self.mode_saves.contains_key(&session_id) {
                        self.permission_mode = AgentPermissionMode::FullAccess;
                    }
                }
            }
            self.carried_picks.remove(&session_id);
            self.settle_mode_chip(&session_id);
        }
    }

    /// Nothing starts on a task while a mode change for it is on its way:
    /// the host still enforces the mode it replaces.
    fn mode_change_pending(&self, session_id: &str) -> bool {
        self.mode_saves.contains_key(session_id)
            || self.carried_picks.contains_key(session_id)
            || self.mode_unconfirmed.contains_key(session_id)
    }

    /// The selected task has a mode change on its way.
    pub(super) fn selected_mode_change_pending(&self) -> bool {
        self.selected_session
            .as_deref()
            .is_some_and(|session_id| self.mode_change_pending(session_id))
    }

    /// The mode the chip shows for a task: its latest step still on the
    /// way, else the mode its computer last reported.
    fn shown_permission_mode(&self, session: &AgentSessionSummary) -> AgentPermissionMode {
        self.picked_mode(&session.id)
            .unwrap_or(session.permission_mode)
    }

    /// A refused change, such as one an older paired computer cannot make,
    /// puts the chip back to the mode the task has and says why; steps
    /// waiting behind it are dropped with it.
    fn finish_permission_mode_change(
        &mut self,
        session_id: &str,
        previous: AgentPermissionMode,
        result: Result<AgentSessionSummary, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(session) => {
                self.upsert_session(session, cx);
            }
            Err(message) => {
                if self.selected_session.as_deref() == Some(session_id) {
                    // The mode its computer last reported, which a step
                    // since can have changed.
                    self.permission_mode =
                        self.host_permission_mode(session_id).unwrap_or(previous);
                }
                self.notice = Some(UiText::context(
                    "chat-mode-failed",
                    "message",
                    message.into(),
                ));
            }
        }
        cx.notify();
    }

    fn toggle_composer_expanded(&mut self, cx: &mut Context<Self>) {
        let now = motion::now();
        let rest = if self.composer_expanded { 1. } else { 0. };
        self.composer_expanded = !self.composer_expanded;
        let expanded = self.composer_expanded;
        let to = if expanded { 1. } else { 0. };
        // Moves between heights measured on screen, so it needs a frame
        // drawn first; reduced motion switches at once. A transition under
        // way is retargeted, so it turns back at the speed it has.
        let frame = self.composer_frame.get();
        let measured = frame.region.is_some() && frame.room.is_some();
        let mut transition = self
            .composer_resize
            .take()
            .unwrap_or(motion::Tween::new(rest));
        transition.set(to, motion::PANEL, now, cx.reduce_motion() || !measured);
        self.composer_resize = transition.is_moving(now).then_some(transition);
        // The field fills the box while it moves, so typed text stays put
        // and the box's text height can be read off the field.
        let fill = self.composer_fills();
        if let Some(composer) = self.composer.clone() {
            composer.update(cx, |input, cx| input.set_fill_height(fill, cx));
        }
        cx.notify();
    }

    pub fn set_update(&mut self, snapshot: crate::update::Snapshot, cx: &mut Context<Self>) {
        if self.update != snapshot {
            if snapshot.state != crate::update::State::Checking {
                self.update_retry = false;
            }
            self.update = snapshot;
            cx.notify();
        }
    }

    /// What the Settings menu says about the updater, when it has
    /// something for the user: a title, an optional line under it, and
    /// whether it failed.
    fn update_notice(&self) -> Option<(SharedString, Option<SharedString>, bool)> {
        use crate::update::State;
        let snapshot = &self.update;
        // The check a Retry started hides the banner; keep the header so
        // the menu shows it working instead of dropping its first row.
        if self.update_retry && snapshot.state == State::Checking {
            return Some((tr("settings-update-checking"), None, true));
        }
        if !snapshot.show_banner {
            return None;
        }
        let titled = |key, fallback| match &snapshot.version {
            Some(version) => self.messages.computed(key, version, || {
                tr_args(key, [("version", version.as_str().into())])
            }),
            None => tr(fallback),
        };
        Some(match snapshot.state {
            State::Error => (
                tr("chat-update-error"),
                snapshot.version.as_ref().map(|version| {
                    self.messages
                        .computed("chat-update-error-detail", version, || {
                            tr_args(
                                "chat-update-error-detail",
                                [("version", version.as_str().into())],
                            )
                        })
                }),
                true,
            ),
            State::RestartRequired => (tr("chat-update-restart"), None, false),
            State::Ready => (
                titled("chat-update-ready", "chat-update-available"),
                Some(tr("chat-update-ready-detail")),
                false,
            ),
            _ => (
                titled("chat-update-available-version", "chat-update-available"),
                Some(tr("chat-update-available-detail")),
                false,
            ),
        })
    }

    /// A ready update opens the restart confirmation; anything else
    /// (manual download, a failure) opens About, which shows the full
    /// message and actions. The shortcut beside Settings does not come
    /// here for a failure: it opens the menu, whose header offers Retry.
    fn open_update(&mut self, cx: &mut Context<Self>) {
        if self.update.state == crate::update::State::Ready {
            cx.emit(crate::update::UpdateRequested(
                crate::update::UpdateAction::Restart,
            ));
        } else {
            cx.emit(OpenSettingsSection(Section::About));
        }
    }

    /// Keep a sent prompt for Up/Down recall. Repeats move to the end.
    fn remember_prompt(&mut self, text: &str) {
        let text = text.trim();
        self.history_index = None;
        self.history_draft.clear();
        if text.is_empty() {
            return;
        }
        self.prompt_history.retain(|entry| entry != text);
        self.prompt_history.push(text.to_string());
        if self.prompt_history.len() > PROMPT_HISTORY_LIMIT {
            let excess = self.prompt_history.len() - PROMPT_HISTORY_LIMIT;
            self.prompt_history.drain(..excess);
        }
    }

    /// Up/Down in the composer walks sent prompts when the composer is
    /// empty or still shows a recalled prompt. Returns the text to show,
    /// or `None` when the key should move the caret instead.
    fn recall_prompt(&mut self, key: &str, current: &str) -> Option<String> {
        let browsing = self
            .history_index
            .and_then(|index| self.prompt_history.get(index))
            .is_some_and(|entry| entry == current);
        if !browsing && !current.trim().is_empty() {
            return None;
        }
        if self.prompt_history.is_empty() {
            return None;
        }
        match key {
            "up" => {
                let next = match self.history_index {
                    Some(0) => return None,
                    Some(index) if browsing => index - 1,
                    _ => {
                        self.history_draft = current.to_string();
                        self.prompt_history.len() - 1
                    }
                };
                self.history_index = Some(next);
                Some(self.prompt_history[next].clone())
            }
            "down" => {
                let index = self.history_index?;
                if !browsing {
                    return None;
                }
                if index + 1 < self.prompt_history.len() {
                    self.history_index = Some(index + 1);
                    Some(self.prompt_history[index + 1].clone())
                } else {
                    self.history_index = None;
                    Some(std::mem::take(&mut self.history_draft))
                }
            }
            _ => None,
        }
    }

    /// Pin a subagent above the composer and start its elapsed time.
    fn start_subagent(
        &mut self,
        id: String,
        task: String,
        background: bool,
        external: Option<maple_agent::agent::ExternalAgentRef>,
        cx: &mut Context<Self>,
    ) {
        if self.subagents.iter().any(|subagent| subagent.id == id) {
            return;
        }
        self.subagent_epoch += 1;
        self.subagents.push(ActiveSubagent {
            id,
            task: task.into(),
            background,
            started: std::time::Instant::now(),
            activity: None,
            external,
        });
        self.schedule_subagent_tick(cx);
    }

    /// Stop an external agent from its row. The row closes when the
    /// runtime reports the turn's end.
    fn stop_external_agent(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let agent_id = agent_id.to_string();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<()>(
                        "cancel_external_agent",
                        (&user_id, &session_id, &agent_id),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            |this, result, cx| {
                if let Err(message) = result {
                    this.notice = Some(message.into());
                }
                cx.notify();
            },
        );
    }

    /// Paint once a second while a subagent works, so the elapsed time on
    /// its row stays true. The last subagent to end stops the timer.
    fn schedule_subagent_tick(&self, cx: &mut Context<Self>) {
        if self.subagents.is_empty() || self.subagent_tick_pending.replace(true) {
            return;
        }
        cx.spawn(async move |entity, cx| {
            cx.background_executor().timer(SUBAGENT_TICK).await;
            entity
                .update(cx, |this, cx| {
                    this.subagent_tick_pending.set(false);
                    if this.subagents.is_empty() {
                        return;
                    }
                    this.schedule_subagent_tick(cx);
                    cx.notify();
                })
                .ok();
        })
        .detach();
    }

    /// The current notice as a dismissable row, or nothing. Showing it
    /// arms a timer that clears it after `NOTICE_TTL` unless it changed.
    /// A call cut off by a dropped host connection gets no row, whichever
    /// side of the reconnect its failure lands on: there is nothing to do
    /// about it, and the row would outlive the reconnect it asks for.
    pub(super) fn render_notice(&self, cx: &mut Context<Self>) -> Option<Div> {
        let notice = self.notice.clone().filter(|notice| {
            fn disconnected(text: &UiText) -> bool {
                match text {
                    UiText::Raw(raw) => crate::host::is_host_disconnect(raw),
                    UiText::Message { key, .. } => {
                        key.starts_with("runtime-error-host-disconnected")
                    }
                    // Wrapped failures describe an action the user still needs to resolve.
                    UiText::Context { .. } => false,
                }
            }
            !disconnected(notice)
        })?;
        self.schedule_notice_dismiss(notice.clone(), cx);
        let text = notice.resolve();
        // Keyed by what it says, so a different notice that replaces this
        // one enters again.
        let identity = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            text.hash(&mut hasher);
            hasher.finish()
        };
        Some(div().child(motion::slide_in(
            widgets::notice(
                "notice-close",
                text,
                cx.listener(|this, _event, _window, cx| {
                    this.notice = None;
                    cx.notify();
                }),
            ),
            ("notice-reveal", identity),
            motion::ENTER,
            gpui::point(px(0.), motion::RISE),
        )))
    }

    fn schedule_notice_dismiss(&self, shown: UiText, cx: &mut Context<Self>) {
        if self.notice_dismiss_pending.replace(true) {
            return;
        }
        cx.spawn(async move |entity, cx| {
            cx.background_executor().timer(NOTICE_TTL).await;
            entity
                .update(cx, |this, cx| {
                    this.notice_dismiss_pending.set(false);
                    if this.notice.as_ref() == Some(&shown) {
                        this.notice = None;
                        cx.notify();
                    } else if this.notice.is_some() {
                        // A newer notice replaced it: give that one its own
                        // full time on screen.
                        cx.notify();
                    }
                })
                .ok();
        })
        .detach();
    }

    /// A markdown parse landed: show it, and let the row measure again
    /// since its height changed.
    fn markdown_parsed(
        &mut self,
        kind: MarkdownKind,
        id: &str,
        revision: u64,
        len: usize,
        document: markdown::Document,
        cx: &mut Context<Self>,
    ) {
        self.markdown_cache
            .install(kind, id, revision, len, document);
        if let Some((ix, _)) = self.timeline_index.get(id) {
            self.list_state.remeasure_items(*ix..*ix + 1);
        }
        cx.notify();
    }

    /// Parse the newest long messages in the background after a timeline
    /// load, newest first, so opening a task does not parse on the first
    /// scroll. Short ones parse inline when shown, which is cheaper than
    /// a round trip.
    fn warm_markdown(&mut self, cx: &mut Context<Self>) {
        const WARM_ROWS: usize = 32;
        let sources: Vec<(String, u64, String)> = self
            .timeline
            .iter()
            .rev()
            .take(WARM_ROWS)
            .filter(|item| item.item_type == "message")
            .filter_map(|item| {
                let text = item.text.as_deref()?;
                let revision = self.timeline_index.get(&item.id).map_or(0, |(_, rev)| *rev);
                let wanted = text.len() > INLINE_PARSE_LIMIT
                    && !self.markdown_cache.is_current(
                        &item.id,
                        MarkdownKind::Body,
                        revision,
                        text.len(),
                    );
                wanted.then(|| (item.id.clone(), revision, text.to_string()))
            })
            .collect();
        if sources.is_empty() {
            self.markdown_warmup = None;
            return;
        }
        self.markdown_warmup = Some(cx.spawn(async move |this, cx| {
            for (id, revision, source) in sources {
                let len = source.len();
                let document =
                    cx.background_executor()
                        .spawn_with_priority(gpui::Priority::Low, async move {
                            markdown::parse(&source)
                        })
                        .await;
                let landed = this.update(cx, |this, cx| {
                    this.markdown_parsed(MarkdownKind::Body, &id, revision, len, document, cx);
                });
                if landed.is_err() {
                    break;
                }
            }
        }));
    }

    fn is_run_active(&self) -> bool {
        self.selected_session
            .as_ref()
            .is_some_and(|session| self.active_runs.contains_key(session))
    }

    #[cfg(test)]
    fn session_activity(&self, session_id: &str) -> Option<SessionActivity> {
        self.task_activity().of(session_id)
    }

    /// Open the task before or after the selected one, in sidebar order.
    /// Defaults are Command-Option-Up/Down on macOS and Alt-Up/Down elsewhere.
    fn step_task(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some((row, request)) = self.task_step_target(delta, cx) else {
            return;
        };
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.reveal_row(row, cx));
        if request.computer.as_deref() == self.backend.remote_host() {
            if let Destination::Task(id) = request.destination {
                self.select_session(&id, cx);
            }
        } else {
            cx.emit(request);
        }
    }

    /// The task `delta` rows away from the selected one, as the sidebar
    /// row it sits on and its computer-scoped destination.
    fn task_step_target(&self, delta: isize, cx: &gpui::App) -> Option<(usize, Navigate)> {
        self.sidebar.read(cx).step_target(delta)
    }

    /// Ctrl-1 to Ctrl-9 submits a single choice or toggles a multi-select option.
    fn pick_and_submit_question_option(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(question) = self.current_question() else {
            return;
        };
        if self.question_collapsed {
            self.toggle_question_collapsed(cx);
            return;
        }
        let step = self
            .question_step
            .min(question.questions.len().saturating_sub(1));
        let options = question
            .questions
            .get(step)
            .map(|entry| entry.options.len())
            .unwrap_or(0);
        if index >= options {
            return;
        }
        if question.questions[step].multi_select {
            self.toggle_question_option(step, index, cx);
        } else {
            self.select_question_option(step, index, cx);
            self.submit_question(cx);
        }
    }

    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.lightbox.is_some() {
            self.close_lightbox(cx);
            return;
        }
        if self.feedback.is_some() {
            self.close_feedback(cx);
            return;
        }
        // A rename ends first. A project's rename field sits in the
        // switcher, which passes Escape on and stays open.
        if self
            .sidebar
            .update(cx, |sidebar, cx| sidebar.cancel_rename(cx))
        {
            return;
        }
        // An open menu closes next. It normally has focus and closes on its
        // own Escape binding; this covers a menu that has not taken focus
        // yet, and a text field inside a menu.
        let chat_menu = self.popup.close(cx);
        let sidebar_menu = self
            .sidebar
            .update(cx, |sidebar, cx| sidebar.close_popups(cx));
        if chat_menu || sidebar_menu {
            return;
        }
        if self.confirm.is_some() {
            self.dismiss_confirm(cx);
            return;
        }
        if self
            .sidebar
            .update(cx, |sidebar, cx| sidebar.clear_task_selection(cx))
        {
            return;
        }
        if self.queue_edit.is_some() {
            self.discard_queue_edit(cx);
            return;
        }
        if self.btw.is_some() {
            self.close_side_thread(cx);
            return;
        }
        if self
            .sidebar
            .update(cx, |sidebar, cx| sidebar.clear_search(cx))
        {
            return;
        }
        if let Some(status) = self.trust_prompt.as_ref() {
            let path = status.path.clone();
            self.set_project_trust(path, false, cx);
            return;
        }
        if self.current_question().is_some() {
            self.skip_question(cx);
            return;
        }
        if let Some(selection) = self.selection.clone()
            && selection.read(cx).has_selection()
        {
            selection.update(cx, |selection, _| selection.clear());
            cx.notify();
            return;
        }
        self.stop(cx);
    }

    fn copy_selected_text(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.selection.clone() else {
            return;
        };
        let text = selection.read(cx).selected_text();
        if !text.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
    }

    /// Plain typing with no text input focused routes to the composer:
    /// focus it and insert the character so the first keystroke lands
    /// instead of being lost waiting for the next frame's input handler.
    fn type_into_composer(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_folder_dialog.is_some()
            || self.feedback.is_some()
            || self.lightbox.is_some()
        {
            return;
        }
        let Some(composer) = self.composer.clone() else {
            return;
        };
        // The platforms deliver a keystroke to a text input only when it
        // is unmodified text (shift alone allowed); apply the same rule
        // here so chords like ctrl-c keep their meaning. Enter and tab are
        // excluded: macOS reports a key_char for them, but they must keep
        // their focus-navigation and send meaning.
        let Some(text) = event.keystroke.key_char.clone() else {
            return;
        };
        if matches!(event.keystroke.key.as_str(), "enter" | "tab")
            || !event
                .keystroke
                .modifiers
                .is_subset_of(&gpui::Modifiers::shift())
        {
            return;
        }
        if self.application_vim_owns_unfocused_typing(window, cx) {
            self.application_vim.count.clear();
            cx.stop_propagation();
            return;
        }
        // A modal dialog owns the keyboard; nothing types past it.
        if self.trust_prompt.is_some() || self.confirm.is_some() {
            return;
        }
        // A focused text field already receives typing: the composer, the
        // question card, the sidebar's search or rename, or the path field
        // in the project menu.
        if window
            .context_stack()
            .iter()
            .any(|context| context.contains("TextInput"))
        {
            return;
        }
        let handle = composer.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        composer.update(cx, |input, cx| {
            input.prepare_for_typing(cx);
            input.replace_text_in_range(None, &text, window, cx)
        });
        cx.stop_propagation();
    }

    /// Select every message in the transcript. Paragraphs that are not on
    /// screen have never registered their text, so register them here;
    /// the ordinals mirror the ones `render_message` assigns.
    fn select_all_text(&mut self, cx: &mut Context<Self>) {
        let Some(selection) = self.selection.clone() else {
            return;
        };
        selection.update(cx, |selection, cx| {
            for item in &self.timeline {
                if item.item_type != "message" {
                    continue;
                }
                let text = item.text.as_deref().unwrap_or("");
                if text.trim().is_empty() {
                    continue;
                }
                let base = self.markdown_cache.ordinal_for(&item.id);
                let revision = self
                    .timeline_index
                    .get(&item.id)
                    .map_or(0, |(_, revision)| *revision);
                if item.role.as_deref() == Some("user") {
                    let derived = self.derived.get(item, revision);
                    selection.register(base + 2048, &derived.text);
                    continue;
                }
                let document =
                    self.markdown_cache
                        .get(&item.id, MarkdownKind::Body, revision, text);
                document.for_each_selectable(|offset, text| {
                    selection.register(base + offset, text);
                });
            }
            selection.select_all();
            cx.notify();
        });
        cx.notify();
    }

    /// Right-click menu over the transcript: copy a link or the selection, select all.
    fn render_transcript_menu(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let Some(&ChatPopup::Transcript(position)) = self.popup.open_key() else {
            return None;
        };
        let has_selection = self
            .selection
            .as_ref()
            .is_some_and(|selection| selection.read(cx).has_selection());
        let command = |command: ChatCommand| {
            move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.execute_command(command, window, cx);
            }
        };
        let mut menu = Menu::new("transcript-menu", px(160.))
            .label(tr("chat-transcript"))
            .application_vim(self.application_vim_enabled);
        if let Some(url) = self
            .selection
            .as_ref()
            .and_then(|selection| selection.read(cx).context_link())
        {
            let url = url.to_owned();
            menu = menu.item(
                MenuItem::new(
                    "transcript-menu-copy-link",
                    tr("chat-copy-link"),
                    move |_, _, cx| {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(url.clone()));
                    },
                )
                .icon("copy"),
            );
        }
        let menu = menu
            .item(
                MenuItem::new(
                    "transcript-menu-copy",
                    tr("chat-copy"),
                    command(ChatCommand::CopySelection),
                )
                .icon("copy")
                .enabled(has_selection),
            )
            .item(
                MenuItem::new(
                    "transcript-menu-select-all",
                    tr("chat-select-all"),
                    command(ChatCommand::SelectAllTranscript),
                )
                .icon("text-select"),
            );
        Some(self.popup.render(menu, Placement::At(position), window, cx))
    }

    /// Toggle one tool card's or thinking row's expansion and re-measure
    /// its row.
    fn toggle_tool(&mut self, item_id: &str, cx: &mut Context<Self>) {
        if self.toggled_tools.contains(item_id) {
            self.toggled_tools.remove(item_id);
        } else {
            self.toggled_tools.insert(item_id.to_string());
        }
        let open = self.tool_details != self.toggled_tools.contains(item_id);
        self.row_motion.disclose(item_id, open, motion::now());
        // Resolve the row now: an index baked into the card at render
        // time goes stale once history reloads or items are inserted.
        if let Some(&(index, _)) = self.timeline_index.get(item_id) {
            self.list_state.remeasure_items(index..index + 1);
        }
        cx.notify();
    }

    /// Show a clicked attachment image full size.
    fn open_lightbox(&mut self, image: Arc<gpui::Image>, cx: &mut Context<Self>) {
        self.lightbox = Some(image);
        self.lightbox_focus_pending = true;
        cx.notify();
    }

    /// Show the picture of the attachment `id`. `shown` is what its
    /// thumbnail drew: right after a send that can be the draft's small
    /// picture, which the stored one replaces as soon as it loads.
    fn open_attachment(&mut self, id: &str, shown: Arc<gpui::Image>, cx: &mut Context<Self>) {
        let stored = self.attachment_images.get(id).cloned();
        if stored.is_none() && !self.attachment_requests.contains(id) {
            self.request_attachments(vec![id.to_owned()], cx);
        }
        self.open_lightbox(stored.unwrap_or(shown), cx);
        self.lightbox_attachment = Some(id.to_owned());
    }

    /// Free what GPUI still holds for pictures dropped from the cache: their
    /// decoded frames and the textures of frames already drawn. A picture
    /// that is still on screen, such as the open preview, decodes again.
    fn release_pictures(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut shown = Vec::new();
        for picture in std::mem::take(&mut self.released_pictures) {
            // The open preview still draws it: release it once it closes.
            if self
                .lightbox
                .as_ref()
                .is_some_and(|open| Arc::ptr_eq(open, &picture))
            {
                shown.push(picture);
                continue;
            }
            let drawn = self
                .drawn_pictures
                .get_mut()
                .remove(&(Arc::as_ptr(&picture) as usize));
            if drawn && let Some(decoded) = Arc::clone(&picture).get_render_image(window, cx) {
                cx.drop_image(decoded, Some(window));
            }
            picture.remove_asset(cx);
        }
        self.released_pictures = shown;
    }

    fn close_lightbox(&mut self, cx: &mut Context<Self>) {
        self.lightbox = None;
        self.lightbox_attachment = None;
        self.lightbox_focus_pending = false;
        cx.notify();
    }

    /// Restore focus before the screen's fallback focus handling. The preview
    /// remembers its opener, including a keyboard-focused attachment.
    fn sync_lightbox_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lightbox.is_none() {
            if let Some(previous) = self.lightbox_previous_focus.take()
                && (self.lightbox_focus.contains_focused(window, cx)
                    || window.focused(cx).is_none())
            {
                window.focus(&previous, cx);
            }
        } else if std::mem::take(&mut self.lightbox_focus_pending) {
            self.lightbox_previous_focus = window.focused(cx);
            window.focus(&self.lightbox_focus, cx);
        }
    }
    /// Send without a Window, callable from the composer's Enter hook and
    /// from the Send button.
    /// Send without a Window, callable from the Send button. The button
    /// path owns no composer lease, so it clears the input here.
    /// The Send button. The text stays in the composer until a send path
    /// clears it, so a send that cannot go out yet (the task still being
    /// created, a question waiting) keeps it, as Enter does.
    fn send_inner(&mut self, cx: &mut Context<Self>) {
        let Some(composer) = self.composer.clone() else {
            return;
        };
        let text = composer.read(cx).text();
        self.send_text(text, cx);
    }

    /// Send the given text; used by the composer Enter hook, which hands
    /// over the text and leaves the input to the send path.
    fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.send_text_with(text, false, cx);
    }

    /// Ctrl/Cmd+Enter: send into the active run instead of behind it.
    /// With no run active this is a plain send.
    fn steer_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.send_text_with(text, true, cx);
    }

    fn send_text_with(&mut self, text: String, steer: bool, cx: &mut Context<Self>) {
        // The previous task stays visible until the requested snapshot lands.
        // An inline indicator must not let Enter send into that previous task.
        if self.loading_session.is_some() {
            return;
        }
        // The header's spinner or banner already says why, and the text
        // stays in the composer for the user to send afterwards.
        if self.host_recovery.unavailable {
            return;
        }
        // The host still enforces the mode the chip's change replaces, so
        // nothing starts on the task until the change lands: no message,
        // steer, side question, skill or command. The draft stays, and
        // Send shows it waits, as while a send is admitted.
        if self.selected_mode_change_pending() {
            cx.notify();
            return;
        }
        // A transcript on its way lands in this draft, so the draft waits
        // for it, as the round button does; sent now, the words would land
        // in the next one.
        if self.dictation_busy() {
            cx.notify();
            return;
        }
        if self.thinking_saving {
            self.notice = Some(UiText::key("chat-thinking-still-saving"));
            cx.notify();
            return;
        }
        // A catalog would drop the reply's transcript rows. Leave it first;
        // the existing startup gate holds the send while its runtime warms.
        self.leave_catalog(cx);
        if self.booting {
            self.notice = Some(UiText::key("chat-runtime-starting"));
            cx.notify();
            return;
        }
        // With no task the first send creates one and runs there. One
        // create at a time: while it is in flight the composer shows it
        // and keeps the text; Enter changes nothing.
        let session_id = self.selected_session.clone();
        if session_id.is_none() && self.session_setup_pending {
            self.notice = Some(UiText::key("chat-task-creating"));
            cx.notify();
            return;
        }
        // A side question never touches the run, so it is allowed while the
        // run waits on a question. While the side thread is open every plain
        // message goes to it; `/btw` still works and other commands run.
        if let Some(question) = side_question(&text, self.btw.is_some()) {
            self.slash_selected = None;
            if let Some(composer) = self.composer.clone() {
                composer.update(cx, |input, cx| input.clear(cx));
            }
            match session_id {
                Some(session_id) => self.ask_side_question(&session_id, question, cx),
                None if question.is_empty() => {
                    self.notice = Some(UiText::key("chat-btw-question"));
                    cx.notify();
                }
                None => {
                    self.create_for_first_send(FirstSend::SideQuestion(question.to_string()), cx)
                }
            }
            return;
        }
        if self.current_question().is_some() {
            // The run is blocked on the question; sending here would queue a
            // message nobody reads and look like a stall.
            self.notice = Some(UiText::key("chat-answer-first"));
            self.question_collapsed = false;
            self.question_focus_pending = true;
            cx.notify();
            return;
        }
        if text.trim().is_empty() && self.draft_attachments.is_empty() {
            return;
        }
        if !self.draft_attachments.iter().all(DraftAttachment::ready) {
            // The stable copy is still being prepared; keep the text for the retry.
            self.notice = Some(UiText::key("chat-files-preparing"));
            if let Some(composer) = self.composer.clone() {
                composer.update(cx, |input, cx| input.set_text(&text, cx));
            }
            cx.notify();
            return;
        }
        // Enter on an open palette runs the highlighted command instead of
        // sending the partial token.
        if let Some(command) = self.slash_palette_command(text.trim()) {
            self.slash_selected = None;
            if let Some(composer) = self.composer.clone() {
                composer.update(cx, |input, cx| input.clear(cx));
            }
            self.try_command(session_id.as_deref(), &format!("/{command}"), cx);
            return;
        }
        // A command that acts on a task becomes the draft's first send and,
        // like a message, stays on show until it runs (or is refused).
        // Clearing it would let whatever is typed during the create go out
        // in its place.
        let first_send = session_id.is_none()
            && Self::parse_command(text.trim())
                .is_some_and(|(name, _)| self.command_needs_task(name));
        if self.try_command(session_id.as_deref(), text.trim(), cx) {
            // Commands never echo into the transcript; drop the typed text
            // so the palette cannot survive the execution.
            self.slash_selected = None;
            if !first_send && let Some(composer) = self.composer.clone() {
                composer.update(cx, |input, cx| input.clear(cx));
            }
            return;
        }
        self.send_launched = (!cx.reduce_motion()).then(motion::now);
        match session_id {
            Some(session_id) => {
                let queue_id = self.queue_edit.as_ref().map(|edit| edit.queue_id.clone());
                self.send_to_session(&session_id, text, steer, queue_id, cx);
            }
            None => {
                // The frame fades in from its first draw, once the
                // conversation shows.
                self.frame_on_landing = !cx.reduce_motion();
                self.create_for_first_send(FirstSend::Message { text, steer }, cx)
            }
        }
    }

    /// The command Enter should run when the slash palette is open: the
    /// highlighted entry, falling back to the only or first match. `None`
    /// when the palette is closed or the text is already a full command.
    fn slash_palette_command(&self, text: &str) -> Option<String> {
        if self.current_question().is_some() {
            return None;
        }
        let entries = &self.slash_entries;
        if entries.is_empty() {
            return None;
        }
        // A full exact match runs through the normal command path so the
        // typed form (including arguments) is preserved.
        let exact = text
            .strip_prefix('/')
            .and_then(|body| body.split_whitespace().next())
            .map(|name| {
                entries
                    .iter()
                    .any(|entry| entry.name.eq_ignore_ascii_case(name))
            })
            .unwrap_or(false);
        if exact || text.contains(' ') {
            return None;
        }
        let index = self
            .slash_selected
            .filter(|index| *index < entries.len())
            .unwrap_or(0);
        Some(entries[index].name.clone())
    }

    /// Arrow/tab handling for the open slash palette; returns whether the
    /// key was consumed.
    fn navigate_slash_palette(&mut self, key: &str, token: &str, cx: &mut Context<Self>) -> bool {
        let entries = slash_entries_for(token, &self.slash_commands);
        let count = entries.len();
        if count == 0 {
            return false;
        }
        match key {
            "down" => {
                let next = self.slash_selected.map_or(0, |index| (index + 1) % count);
                self.slash_selected = Some(next);
            }
            "up" => {
                let next = self
                    .slash_selected
                    .map_or(count - 1, |index| index.max(1) - 1);
                self.slash_selected = Some(next);
            }
            _ => return false,
        }
        cx.notify();
        true
    }

    /// Replace the composer text with `/name ` and focus it.
    fn complete_slash_command(&mut self, name: &str, cx: &mut Context<Self>) {
        let completed = format!("/{name} ");
        if let Some(composer) = self.composer.clone() {
            composer.update(cx, |input, cx| input.set_text(&completed, cx));
        }
        self.slash_selected = None;
        cx.notify();
    }

    /// A `/command` as typed: its name and its arguments. `None` for text
    /// that is not one, such as a path that merely starts with a slash.
    fn parse_command(text: &str) -> Option<(&str, &str)> {
        let body = text.strip_prefix('/')?;
        let (name, args) = match body.split_once(char::is_whitespace) {
            Some((name, args)) => (name, args.trim()),
            None => (body, ""),
        };
        (!name.is_empty() && !name.contains('/')).then_some((name, args))
    }

    fn is_skill_command(&self, name: &str) -> bool {
        self.slash_commands
            .iter()
            .any(|command| command.name.eq_ignore_ascii_case(name))
    }

    /// Whether the `/command` named `name` acts on a task. On the draft it
    /// creates the task first and runs as the first send.
    fn command_needs_task(&self, name: &str) -> bool {
        matches!(name, "compact" | "btw") || self.is_skill_command(name)
    }

    /// Execute a `/command` when it matches a built-in or a skill. Unknown
    /// commands fall through and are sent to the model as plain text. With
    /// no task (`session_id` is `None`) a command that acts on one creates
    /// the task first and runs once it exists.
    fn try_command(
        &mut self,
        session_id: Option<&str>,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((name, args)) = Self::parse_command(text) else {
            return false;
        };
        let is_skill = self.is_skill_command(name);
        let needs_task = self.command_needs_task(name);
        let session_id = match session_id {
            Some(session_id) => Some(session_id.to_string()),
            None if needs_task => {
                self.create_for_first_send(FirstSend::Command(text.to_string()), cx);
                return true;
            }
            None => None,
        };
        match name {
            "compact" => {
                self.compact_now(cx);
                true
            }
            "new" => {
                self.new_session(cx);
                true
            }
            "pin" => {
                if let Some(task_id) = self.selected_session.clone() {
                    self.toggle_task_pin(&task_id, cx);
                } else {
                    self.notice = Some(UiText::key("chat-no-task"));
                    cx.notify();
                }
                true
            }
            "model" => {
                if args.is_empty() {
                    self.open_model_panel(cx);
                } else {
                    let query = args.to_string();
                    match self
                        .models
                        .iter()
                        .find(|model| model.to_lowercase().contains(&query.to_lowercase()))
                    {
                        Some(model) => {
                            let model = model.clone();
                            self.pick_model(model, cx);
                        }
                        None => {
                            self.notice = Some(UiText::message(
                                "chat-no-model-match",
                                [("query", query.into())],
                            ));
                            cx.notify();
                        }
                    }
                }
                true
            }
            "btw" => {
                if let Some(session_id) = session_id {
                    self.ask_side_question(&session_id, args, cx);
                }
                true
            }
            "help" => {
                self.notice = Some(UiText::key("chat-commands-help"));
                cx.notify();
                true
            }
            _ => {
                // Skill commands resolve into the prompt that loads them.
                if !is_skill {
                    return false;
                }
                let Some(session_id) = session_id else {
                    return true;
                };
                let backend = self.backend.clone();
                let user_id = self.user_id.clone();
                let working_dir = self.project_root.clone();
                let command = name.to_string();
                let arguments = args.to_string();
                let invocation = text.to_string();
                // The mode the skill is invoked in, which it goes under.
                let invoked = self.sent_mode(&session_id);
                self.notice = Some(UiText::key("chat-skill-loading"));
                cx.notify();
                self.call_semantic(
                    async move {
                        backend
                            .call_presented::<Option<String>>(
                                "resolve_slash_command",
                                (&user_id, working_dir, command, arguments),
                            )
                            .await
                            .map_err(UiFailure::from)
                    },
                    cx,
                    move |this, result, cx| match result {
                        Ok(Some(prompt)) => {
                            this.notice = None;
                            this.send_resolved_skill(&session_id, &invocation, prompt, invoked, cx);
                        }
                        Ok(None) => {
                            this.notice = Some(UiText::key("chat-skill-removed"));
                            cx.notify();
                        }
                        Err(message) => {
                            this.notice = Some(message.into());
                            cx.notify();
                        }
                    },
                );
                true
            }
        }
    }

    /// The task's mode now, which a skill invoked or a message with files
    /// sent on it goes under (`mode_held`).
    pub(super) fn sent_mode(&self, session_id: &str) -> SentMode {
        SentMode {
            mode: self.host_permission_mode(session_id),
            epoch: self.host_recovery.epoch,
            revision: self.host_modes.get(session_id).map(|known| known.revision),
        }
    }

    /// Skill expansion can finish after another message starts admission. Its
    /// invocation has already left the composer, so retain it explicitly when
    /// dispatch is refused, without replaying it or replacing a newer draft.
    /// It goes only under the task's mode as it was invoked (`invoked`): a
    /// change heard while it expanded, such as another window's, keeps it
    /// too, and so does one heard while its files upload
    /// (`dispatch_prepared_uploads`).
    fn send_resolved_skill(
        &mut self,
        session_id: &str,
        invocation: &str,
        prompt: String,
        invoked: SentMode,
        cx: &mut Context<Self>,
    ) {
        let held = self.mode_held(session_id, invoked, true);
        if held.is_none()
            && self.send_to_session_as(session_id, prompt, false, None, Some(invocation), cx)
        {
            return;
        }
        self.remember_prompt(invocation);
        let restored = self.is_selected(session_id) && self.fill_empty_composer(invocation, cx);
        self.notice = Some(UiText::key(match held {
            Some(held) => skill_held_notice(held, restored),
            None if restored => "chat-skill-send-restored",
            None => "chat-skill-send-retained",
        }));
        cx.notify();
    }

    /// Dispatch a message. While a run is active the runtime queues it
    /// behind the run, or with `steer` injects it into the run. `queue_id`
    /// names an already queued chip to send in place of new text.
    fn send_to_session(
        &mut self,
        session_id: &str,
        text: String,
        steer: bool,
        queue_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.send_to_session_as(session_id, text, steer, queue_id, None, cx)
    }

    /// [`Self::send_to_session`], for the prompt of the skill whose
    /// command is `skill`, if any: its files go only under the mode it was
    /// invoked in (`uploads::SkillUpload`).
    fn send_to_session_as(
        &mut self,
        session_id: &str,
        text: String,
        steer: bool,
        queue_id: Option<String>,
        skill: Option<&str>,
        cx: &mut Context<Self>,
    ) -> bool {
        if queue_id.is_none()
            && !self.draft_attachments.is_empty()
            && self
                .attachment_uploads
                .values()
                .any(|upload| upload.session == session_id && !upload.fence.handed_off())
        {
            self.notice = Some(UiText::key("chat-wait-upload"));
            cx.notify();
            return false;
        }
        if self
            .sending_previews
            .values()
            .any(|send| send.session.as_deref() == Some(session_id) && send.admitting())
            // Nor does anything start under a mode the chip no longer shows.
            || self.mode_change_pending(session_id)
        {
            // One admission at a time. Text typed after the click stays in
            // the composer rather than racing the first run's admission.
            cx.notify();
            return false;
        }
        if self
            .unresolved_sends
            .values()
            .any(|send| send.session == session_id && send.awaiting_receipt())
        {
            self.notice = Some(UiText::key("chat-checking-send"));
            self.check_unresolved_sends(cx);
            cx.notify();
            return false;
        }
        let send_id = uuid::Uuid::new_v4().to_string();
        let session_id = session_id.to_string();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let model = self.selected_model.clone();
        let vision_capable = self.selected_model_supports_vision();
        let context_limit = self.selected_model_context_window();
        let run_active = self.active_runs.contains_key(&session_id);
        // A queued chip keeps its own attachments; new files stay staged.
        let mut drafts = if queue_id.is_some() {
            Vec::new()
        } else {
            std::mem::take(&mut self.draft_attachments)
        };
        for draft in &mut drafts {
            draft.prepare_upload_for(&session_id);
        }
        let editing = self
            .queue_edit
            .as_ref()
            .is_some_and(|edit| Some(&edit.queue_id) == queue_id.as_ref());
        let mut request = AgentSendMessageRequest {
            session_id: session_id.clone(),
            // A steer identifies the queued item atomically. A fetched preview
            // must never overwrite another client's intervening queue edit.
            text: if queue_id.is_some() && !editing {
                String::new()
            } else {
                text.clone()
            },
            model,
            context_limit,
            vision_capable,
            // Only new messages follow the viewing computer's default. A
            // queue edit keeps its place unless steering was explicit. The
            // selected local or remote backend forwards this same request.
            steer: (steer || (run_active && queue_id.is_none() && self.steer_active_run_messages))
                && (run_active || queue_id.is_some()),
            queue_id,
            attachments: Vec::new(),
        };
        self.notice = None;

        let from_composer = request.queue_id.is_none() || editing;
        if from_composer {
            self.remember_prompt(&text);
            // Clear the composer at dispatch so no entry path can leave the
            // sent text behind; a failed send restores it below.
            self.clear_composer_for_send(cx);
        }
        if editing {
            // The edit is on its way; give the stashed draft back.
            self.finish_queue_edit(cx);
        }
        // Sending closes any open menu.
        self.popup.close(cx);
        self.list_state.scroll_to_end();
        if !run_active {
            self.awaiting_first_token = true;
        }
        let preview = sending::SendPreview::new(Some(session_id.clone()), &text, &drafts)
            .capture_timeline(&self.timeline);
        let preview = if drafts.is_empty() {
            preview
        } else {
            preview.uploading()
        };
        self.sending_previews.insert(
            send_id.clone(),
            if run_active || request.queue_id.is_some() {
                preview.status_only()
            } else {
                preview
            },
        );
        cx.notify();
        let retained_send = UnresolvedSend {
            backend: backend.clone(),
            outcome: None,
            session: session_id.clone(),
            text: text.clone(),
            attachments: drafts.clone(),
            from_composer,
        };
        let mode = self.host_permission_mode(&session_id);
        let (upload_fence, progress) = self.begin_uploads(&send_id, &session_id, &drafts, mode, cx);
        if let (Some(command), Some(upload)) = (skill, self.attachment_uploads.get_mut(&send_id)) {
            upload.skill = Some(command.to_string());
        }
        if drafts.is_empty() {
            self.admit_prepared_send(
                send_id,
                uploads::PreparedSend {
                    request,
                    send: retained_send,
                    fence: upload_fence,
                },
                cx,
            );
            return true;
        }
        self.call_semantic(
            async move {
                let result = match uploads::commit_attachments(
                    &backend,
                    &user_id,
                    &session_id,
                    &mut drafts,
                    &upload_fence,
                    progress,
                )
                .await
                {
                    Ok(ids) => {
                        request.attachments = ids;
                        Ok(())
                    }
                    Err(error) => Err(error),
                };
                Ok::<_, UiFailure>((
                    UnresolvedSend {
                        backend: backend.clone(),
                        outcome: None,
                        session: session_id,
                        text,
                        attachments: drafts,
                        from_composer,
                    },
                    result,
                    request,
                    upload_fence,
                ))
            },
            cx,
            move |this, result, cx| {
                match result {
                    Ok((send, Ok(()), request, fence))
                        if this.accept_send_results && !this.discarded_sends.remove(&send_id) =>
                    {
                        if let Some(preview) = this.sending_previews.get_mut(&send_id) {
                            preview.prepare(uploads::PreparedSend {
                                request,
                                send,
                                fence,
                            });
                            this.dispatch_prepared_uploads(cx);
                        }
                    }
                    Ok((send, Err(error), _, _)) => this.finish_attachment_send(
                        send_id,
                        retained_send,
                        Ok((send, Err(error))),
                        cx,
                    ),
                    Err(error) => {
                        this.finish_attachment_send(send_id, retained_send, Err(error), cx)
                    }
                    Ok(_) => {}
                }
                cx.notify();
            },
        );
        true
    }

    fn pending_receipt_queries(&self) -> Vec<SendReceiptQuery> {
        self.unresolved_sends
            .iter()
            .map(|(id, send)| SendReceiptQuery {
                id: id.clone(),
                outcome: send
                    .outcome
                    .clone()
                    .filter(|o| !matches!(o, crate::host::receipts::Outcome::Pending)),
                backend: send.backend.clone(),
            })
            .collect()
    }

    fn check_unresolved_sends(&mut self, cx: &mut Context<Self>) {
        if self.checking_sends || self.unresolved_sends.is_empty() || self.host_recovery.unavailable
        {
            return;
        }
        self.checking_sends = true;
        let queries = self.pending_receipt_queries();
        self.call_semantic(
            async move {
                let mut results = Vec::new();
                for SendReceiptQuery {
                    id,
                    outcome: settled,
                    backend,
                } in queries
                {
                    if settled.is_some() {
                        results.push((id, settled));
                        continue;
                    }
                    let result = tokio::time::timeout(
                        std::time::Duration::from_secs(40),
                        backend.call_presented::<crate::host::receipts::Outcome>(
                            "send_outcome",
                            id.clone(),
                        ),
                    )
                    .await;
                    results.push((id, result.ok().and_then(Result::ok)));
                }
                Ok::<_, UiFailure>(results)
            },
            cx,
            |this, result, cx| {
                this.checking_sends = false;
                let Ok::<_, UiFailure>(results) = result else {
                    return;
                };
                for (id, outcome) in results {
                    this.apply_send_receipt(&id, outcome, cx);
                }
                cx.notify();
            },
        );
    }

    fn apply_send_receipt(
        &mut self,
        id: &str,
        outcome: Option<crate::host::receipts::Outcome>,
        cx: &mut Context<Self>,
    ) {
        self.apply_send_receipt_result(id, outcome, cx);
        self.dispatch_prepared_uploads(cx);
    }

    fn apply_send_receipt_result(
        &mut self,
        id: &str,
        outcome: Option<crate::host::receipts::Outcome>,
        cx: &mut Context<Self>,
    ) {
        use crate::host::receipts::Outcome;
        let Some(send) = self.unresolved_sends.get_mut(id) else {
            return;
        };
        if outcome.is_some() {
            send.outcome = outcome.clone();
        }
        match outcome {
            Some(Outcome::Finished(Ok(_))) => {
                self.unresolved_sends.remove(id);
                self.notice = Some(UiText::key("chat-host-received"));
            }
            Some(Outcome::Missing | Outcome::Interrupted | Outcome::Finished(Err(_))) => {
                let Some(send) = self.unresolved_sends.get(id) else {
                    return;
                };
                // Never overwrite text typed since the uncertain send,
                // or restore a draft into another task/computer.
                if !send.from_composer {
                    self.unresolved_sends.remove(id);
                    return;
                }
                let empty = self
                    .composer
                    .as_ref()
                    .is_some_and(|c| c.read(cx).text_ref().trim().is_empty())
                    && self.draft_attachments.is_empty();
                if self.selected_session.as_deref() == Some(&send.session) && empty {
                    let send = self.unresolved_sends.remove(id).unwrap();
                    if let Some(composer) = self.composer.clone() {
                        composer.update(cx, |input, cx| input.set_text(&send.text, cx));
                    }
                    self.draft_attachments = send.attachments;
                    self.notice = Some(if matches!(outcome, Some(Outcome::Interrupted)) {
                        UiText::key("chat-send-interrupted-restored")
                    } else {
                        UiText::key("chat-send-failed-restored")
                    });
                } else {
                    self.notice = Some(if matches!(outcome, Some(Outcome::Interrupted)) {
                        UiText::key("chat-send-interrupted-retained")
                    } else {
                        UiText::key("chat-send-failed-retained")
                    });
                }
            }
            _ => {
                self.notice = Some(UiText::key("chat-send-unknown"));
            }
        }
    }

    fn push_local_error(
        &mut self,
        title: &str,
        message: &str,
        presentation: UiText,
        cx: &mut Context<Self>,
    ) {
        let item = AgentTimelineItem {
            call_id: None,
            label: None,
            persisted: None,
            live: None,
            truncated: None,
            revision: 0,
            id: format!(
                "local-error-{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|elapsed| elapsed.as_millis())
                    .unwrap_or(0)
            ),
            item_type: "error".to_string(),
            role: None,
            title: Some(title.to_string()),
            text: Some(message.to_string()),
            status: Some("failed".to_string()),
            input: None,
            output: None,
            created_ms: 0,
            merge: "replace".to_string(),
        };
        if let Some(session) = self.selected_session.clone() {
            let id = item.id.clone();
            if matches!(
                self.apply_timeline_item(&session, item),
                TimelineItemOutcome::Applied(_)
            ) {
                // A failed send's message and status leave the slot under
                // the transcript as its error arrives: the error opens from
                // all of that space, so nothing above it jumps.
                if self.row_motion.slot_on_screen && !self.waiting_slot_shown() {
                    self.row_motion.slot_on_screen = false;
                    let space = self.row_motion.slot_height();
                    self.row_motion.open_from_more(&id, space);
                }
                self.local_error_text.insert(id, presentation);
            }
        }
        cx.notify();
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        let Some(run_id) = self.active_runs.get(&session_id).cloned() else {
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<()>("cancel_run", (&user_id, &run_id))
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            |this, result, cx| {
                if let Err(message) = result {
                    this.notice = Some(message.into());
                }
                cx.notify();
            },
        );
    }

    /// A question card without an input is unanswerable; make sure one
    /// exists whenever a question is showing.
    fn ensure_question_input(&mut self, cx: &mut Context<Self>) {
        if self.pending_question_input.is_some() {
            return;
        }
        let chat = cx.entity().downgrade();
        let question_chat = chat.clone();
        let application_vim_enabled = self.application_vim_enabled;
        // On a permission request the field is the other way to answer.
        let placeholder = if self.current_permission().is_some() {
            "chat-permission-note-placeholder"
        } else {
            "chat-answer-placeholder"
        };
        let input = cx.new(move |cx| {
            TextInput::localized(placeholder, cx)
                .application_vim(application_vim_enabled)
                .on_application_escape(move |window, cx| {
                    if let Some(chat) = question_chat.upgrade() {
                        chat.update(cx, |chat, cx| chat.focus_application_vim(window, cx));
                    }
                })
                .on_enter(move |text, _, cx| {
                    let _ = text;
                    let chat = chat.clone();
                    // submit_question reads this input; defer out of its
                    // update first.
                    cx.defer(move |cx| {
                        if let Some(chat) = chat.upgrade() {
                            chat.update(cx, |chat, cx| chat.submit_question(cx));
                        }
                    });
                })
        });
        self.pending_question_input = Some(input);
    }

    fn submit_question(&mut self, cx: &mut Context<Self>) {
        let Some(question) = self.current_question().cloned() else {
            return;
        };
        let step = self
            .question_step
            .min(question.questions.len().saturating_sub(1));
        // Record this step's answer: the picked option, else typed text.
        let answer = self.step_answer(&question, step, cx);
        self.question_step_answers.insert(step, answer);
        if step + 1 < question.questions.len() {
            // More questions in this batch: show the next one.
            self.question_step = step + 1;
            self.question_selected.clear();
            if let Some(input) = self.pending_question_input.clone() {
                input.update(cx, |input, cx| input.clear(cx));
            }
            self.question_focus_pending = true;
            cx.notify();
            return;
        }
        let composed = self.composed_question_answer(cx);
        self.answer_question(composed, cx);
    }

    /// The answer for one step: picked option label plus any typed text
    /// as a note, else typed text alone, else an explicit placeholder so
    /// the model sees it was skipped.
    fn step_answer(
        &self,
        question: &crate::backend::PendingQuestion,
        step: usize,
        cx: &mut Context<Self>,
    ) -> Vec<String> {
        let Some(entry) = question.questions.get(step) else {
            return vec!["(no answer provided)".to_string()];
        };
        let typed = self
            .pending_question_input
            .as_ref()
            .map(|input| input.read(cx).text())
            .unwrap_or_default();
        let typed = typed.trim();
        let mut answer: Vec<_> = self
            .question_selected
            .get(&step)
            .into_iter()
            .flat_map(|selection| &selection.picked)
            .filter_map(|index| entry.options.get(*index))
            .map(|option| option.label.clone())
            .collect();
        if !answer.is_empty() {
            if !typed.is_empty() {
                // The prefix keeps the note from reading as a second
                // picked option in the echoed answers array.
                answer.push(format!("Additional note: {typed}"));
            }
            return answer;
        }
        if !typed.is_empty() {
            return vec![typed.to_string()];
        }
        vec!["(no answer provided)".to_string()]
    }

    /// Deliver `answer` (free text, a picked option, or joined options).
    fn answer_question(&mut self, answer: String, cx: &mut Context<Self>) {
        let Some(question) = self.current_question().cloned() else {
            return;
        };
        if answer.trim().is_empty() {
            return;
        }
        let permission = self.permission_answer_intent(&answer);
        let request_id = question.request_id.clone();
        let callback_request_id = request_id.clone();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<bool>("answer_question", (&user_id, &request_id, answer))
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                this.finish_question_answer(callback_request_id, permission, result, cx);
            },
        );
    }

    /// Capture the call and what the encoded answer means to the host before
    /// sending. Neither is committed until `Ok(true)` comes back.
    fn permission_answer_intent(&self, answer: &str) -> Option<(String, bool)> {
        let call = self
            .waiting_step()
            .and_then(|step| self.timeline.get(step))?
            .id
            .clone();
        // Read the answer as the host's gate reads it, not from which option
        // index was picked: a typed "Allow once" also allows.
        Some((call, maple_agent::agent::permission_answer_allows(answer)))
    }

    /// Complete one answer's RPC. Keep a rejected or failed submission
    /// intact; a late reply from an earlier card must not erase a newer one.
    fn finish_question_answer(
        &mut self,
        request_id: String,
        permission: Option<(String, bool)>,
        result: Result<bool, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(true) => {
                if let Some((call, allowed)) = permission {
                    self.settle_permission(call, allowed);
                }
                let displayed = self
                    .current_question()
                    .is_some_and(|question| question.request_id == request_id);
                self.pending_questions
                    .retain(|question| question.request_id != request_id);
                if displayed {
                    self.reset_question_card(cx);
                }
                self.sync_sidebar_activity(cx);
            }
            Ok(false) => {
                log::warn!("answer for question {request_id} matched nothing pending");
                self.notice = Some(UiText::key("chat-no-longer-waiting"));
            }
            Err(message) => {
                log::warn!("answer for question {request_id} failed: {message:?}");
                self.notice = Some(UiText::context(
                    "chat-answer-failed",
                    "message",
                    message.into(),
                ));
            }
        }
        cx.notify();
    }

    /// Dismiss a question: cancel the run like the Stop button and
    /// unblock the tool with an empty answer if it is still waiting.
    pub(super) fn toggle_question_collapsed(&mut self, cx: &mut Context<Self>) {
        self.question_collapsed = !self.question_collapsed;
        if !self.question_collapsed {
            self.question_focus_pending = true;
        }
        cx.notify();
    }

    fn skip_question(&mut self, cx: &mut Context<Self>) {
        let Some(question) = self.current_question().cloned() else {
            return;
        };
        self.pending_questions
            .retain(|queued| queued.request_id != question.request_id);
        self.reset_question_card(cx);
        self.sync_sidebar_activity(cx);
        cx.notify();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        {
            let request_id = question.request_id.clone();
            let answer_backend = backend.clone();
            let answer_user = user_id.clone();
            self.call_semantic(
                async move {
                    answer_backend
                        .call_presented::<bool>(
                            "answer_question",
                            (&answer_user, &request_id, String::new()),
                        )
                        .await
                        .map_err(UiFailure::from)
                },
                cx,
                |_this, _result, _cx| {},
            );
        }
        if let Some(run_id) = self.active_runs.get(&question.session_id).cloned() {
            self.call_semantic(
                async move {
                    backend
                        .call_presented::<()>("cancel_run", (&user_id, &run_id))
                        .await
                        .map_err(UiFailure::from)
                },
                cx,
                |this, result, cx| {
                    if let Err(message) = result {
                        this.notice = Some(message.into());
                    }
                    cx.notify();
                },
            );
        }
    }

    /// Pick an option, replacing earlier choices only for single-select questions.
    fn select_question_option(
        &mut self,
        question_index: usize,
        option_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(question) = self
            .current_question()
            .and_then(|q| q.questions.get(question_index))
        else {
            return;
        };
        if option_index >= question.options.len() {
            return;
        }
        let multi_select = question.multi_select;
        let selection = self.question_selected.entry(question_index).or_default();
        selection.cursor = Some(option_index);
        if !multi_select {
            selection.picked.clear();
        }
        selection.picked.insert(option_index);
        cx.notify();
    }

    /// Vim navigation moves the cursor without checking multi-select options.
    fn focus_question_option(&mut self, step: usize, index: usize, cx: &mut Context<Self>) {
        // Keys never change a choice the user cannot see.
        self.question_collapsed = false;
        if self
            .current_question()
            .and_then(|q| q.questions.get(step))
            .is_some_and(|q| q.multi_select)
        {
            self.question_selected.entry(step).or_default().cursor = Some(index);
            cx.notify();
        } else {
            self.select_question_option(step, index, cx);
        }
    }

    /// Click handler for an option. On a single choice or a permission card
    /// the click is the whole decision, so it answers; moving the keyboard
    /// selection never is, and Enter still confirms that. On a multi-select
    /// it checks the option, or clears it when it was checked.
    fn toggle_question_option(
        &mut self,
        question_index: usize,
        option_index: usize,
        cx: &mut Context<Self>,
    ) {
        let Some(entry) = self
            .current_question()
            .and_then(|question| question.questions.get(question_index))
        else {
            return;
        };
        if option_index >= entry.options.len() {
            return;
        }
        if !entry.multi_select {
            self.select_question_option(question_index, option_index, cx);
            self.submit_question(cx);
            return;
        }
        if let Some(selection) = self.question_selected.get_mut(&question_index)
            && selection.picked.remove(&option_index)
        {
            if selection.picked.is_empty() {
                self.question_selected.remove(&question_index);
            } else {
                selection.cursor = Some(option_index);
            }
            cx.notify();
        } else {
            self.select_question_option(question_index, option_index, cx);
        }
    }

    /// Codex response JSON assembled from the recorded step answers.
    fn composed_question_answer(&mut self, cx: &mut Context<Self>) -> String {
        let Some(question) = self.current_question() else {
            return String::new();
        };
        let mut answers = serde_json::Map::new();
        for step in 0..question.questions.len() {
            let entry = &question.questions[step];
            let answer = self
                .question_step_answers
                .get(&step)
                .cloned()
                .unwrap_or_else(|| self.step_answer(question, step, cx));
            answers.insert(entry.id.clone(), serde_json::json!({ "answers": answer }));
        }
        // This is only the payload. Keep every saved answer, ordinal and
        // draft until the host accepts it (or the request resolves elsewhere).
        serde_json::json!({ "answers": answers }).to_string()
    }

    pub(crate) fn sign_out(&mut self, cx: &mut Context<Self>) {
        if self.sign_out_pending {
            return;
        }
        self.sign_out_pending = true;
        // Pending upload completions cannot admit a prompt while saving the
        // account's final presentation edits before sign-out. Those edits are
        // best effort: a failed flush must never keep an account signed in.
        self.accept_send_results = false;
        self.call(
            async {
                match tokio::time::timeout(
                    std::time::Duration::from_secs(10),
                    crate::settings::flush_pending(),
                )
                .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        log::warn!("Could not save UI preferences before sign-out: {error}")
                    }
                    Err(_) => log::warn!("Saving UI preferences before sign-out timed out"),
                }
                Ok(())
            },
            cx,
            |this, _, cx| this.sign_out_after_settings_flush(cx),
        );
    }

    fn sign_out_failed(&mut self, message: String, cx: &mut Context<Self>) {
        self.sign_out_pending = false;
        self.accept_send_results = true;
        self.notice = Some(message.clone().into());
        cx.emit(SignOutFailed {
            user_id: self.user_id.clone(),
            message,
        });
        cx.notify();
    }

    fn sign_out_after_settings_flush(&mut self, cx: &mut Context<Self>) {
        // A logout during upload must win before prompt admission, even while
        // the host is still shutting down an earlier run.
        self.accept_send_results = false;
        let uploads: Vec<_> = self.attachment_uploads.keys().cloned().collect();
        for id in uploads {
            self.cancel_attachment_send(&id, cx);
        }
        self.attachment_uploads.clear();
        self.draft_attachments.clear();
        self.unresolved_sends.clear();
        self.sending_previews.clear();
        self.stop_speech(cx);
        if self.recording {
            self.recording = false;
            self.audio.cancel_recording();
        }
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call(
            async move {
                backend.stop_runtime(&user_id).await?;
                backend.logout_and_clear(&user_id).await
            },
            cx,
            |this, result, cx| match result {
                Ok(()) => {
                    this.sign_out_pending = false;
                    crate::settings::retire_sidebar_account(&this.user_id);
                    cx.emit(LoggedOut);
                }
                Err(message) => this.sign_out_failed(message, cx),
            },
        );
    }

    /// Pick the model of the next message, in a task or a new one. A pick
    /// on New Task is remembered for new tasks, starting at the model's own
    /// level unless it is the model already remembered; a task's pick is
    /// the task's alone.
    fn pick_model(&mut self, model: String, cx: &mut Context<Self>) {
        if self.selected_model.as_deref() != Some(model.as_str()) {
            self.forget_model_usage(cx);
        }
        self.selected_model = Some(model.clone());
        if self.selected_session.is_none() {
            if self.default_model.as_deref() != Some(model.as_str()) {
                self.thinking_cache.invalidate_defaults();
                // The level remembered with the previous model goes with
                // it: this one starts at its recommendation.
                self.new_task_level_known = true;
            }
            self.default_model = Some(model.clone());
            // Remember the choice across launches via the agent config.
            let backend = self.backend.clone();
            let user_id = self.user_id.clone();
            self.call(
                async move { backend.save_default_model(&user_id, model).await },
                cx,
                |_this, _result, _cx| {},
            );
        }
        self.refresh_thinking(cx);
        self.popup.close(cx);
        cx.notify();
        self.refresh_model_catalog(cx);
        self.refresh_context_usage(cx);
    }

    /// Point the composer at `model` without changing the account default.
    fn set_composer_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        if self.selected_model == model {
            return;
        }
        self.forget_model_usage(cx);
        self.selected_model = model;
        self.refresh_model_catalog(cx);
        self.refresh_context_usage(cx);
    }

    /// The composer's model is changing: the bar's limit, share and Compact
    /// offer were the last model's, so they go until the new model's read
    /// lands. A failed read leaves the bar empty rather than wrong; only a
    /// refresh for the same task and model keeps what it shows.
    fn forget_model_usage(&mut self, cx: &mut Context<Self>) {
        self.forget_context_reads();
        self.apply_context_usage(0, 0, cx);
    }

    /// The composer left the task, model or host the context reads on
    /// their way asked about: none of their answers lands, even when a
    /// newer read fails, so an answer from before a compaction cannot
    /// bring its share back.
    fn forget_context_reads(&mut self) {
        self.context_read_landed = self.context_reads.get();
    }

    /// New Task and drafts use the account default, not the last opened
    /// task's model.
    fn restore_default_model(&mut self, cx: &mut Context<Self>) {
        self.set_composer_model(self.default_model.clone(), cx);
        self.refresh_thinking(cx);
    }

    /// A started task opens on the model it last used.
    fn apply_session_model(&mut self, session: &AgentSessionSummary, cx: &mut Context<Self>) {
        match session.model.clone().filter(|_| session.message_count > 0) {
            Some(model) => {
                self.set_composer_model(Some(model), cx);
                self.refresh_thinking(cx);
            }
            None => self.restore_default_model(cx),
        }
    }

    fn model_label<'a>(&'a self, model: &'a str) -> &'a str {
        self.model_labels.get(model).map_or(model, String::as_str)
    }

    /// Re-measure one row after it changed in place. The list keeps the
    /// row's last height as a hint and the scroll position as it was, so
    /// neither the scroll range nor the view moves before the next paint.
    fn remeasure_item(&mut self, index: usize) {
        self.list_state.remeasure_items(index..index + 1);
    }

    /// Apply a timeline item using Maple's merge contract: `append` extends
    /// message/thinking text on the item with the same id; otherwise merge
    /// fields, keeping the previous value when the incoming field is absent.
    ///
    /// Apply, ignore, or defer an incoming occurrence while history is open.
    fn apply_timeline_item(
        &mut self,
        session_id: &str,
        item: AgentTimelineItem,
    ) -> TimelineItemOutcome {
        let item = paging::normalize(item);
        let alias_index = item.live.as_ref().and_then(|live| {
            self.timeline
                .iter()
                .position(|row| row.live.as_ref() == Some(live))
        });
        if item.revision > 0 && item.revision <= self.snapshot_revision {
            return TimelineItemOutcome::Ignored;
        }
        if self.pages.after && !self.timeline_index.contains_key(&item.id) && alias_index.is_none()
        {
            // Forward history restores committed rows. Track the deferred
            // occurrence through later opens instead of losing it at the tail.
            self.pages.note_missed_live(item.revision);
            self.bump_timeline_revision(session_id);
            // A row the view did not take in: the run can no longer be
            // timed, as when its task is not the one on screen.
            if let Some(timed) = self.run_clocks.get_mut(session_id) {
                timed.stop_timing();
            }
            return TimelineItemOutcome::DeferredLive;
        }
        if let Some(index) = alias_index
            && self.timeline[index].id != item.id
        {
            if item.revision > 0 && self.timeline[index].revision >= item.revision {
                return TimelineItemOutcome::Ignored;
            }
            if let (Some(old), Some(new)) = (&self.timeline[index].persisted, &item.persisted)
                && old.update_seq > new.update_seq
            {
                return TimelineItemOutcome::Ignored;
            }
            let old = self.timeline[index].id.clone();
            self.local_error_text.remove(&old);
            self.pages.weights.remove(&old);
            self.timeline_index.remove(&old);
            self.timeline[index].id = item.id.clone();
            self.timeline_index.insert(item.id.clone(), (index, 0));
            self.rekey_summary(&old, &item.id);
            self.row_motion.rekey(&old, &item.id);
            self.rekey_turn(&old, &item.id);
        }
        if let Some((index, _)) = self.timeline_index.get(&item.id)
            && let (Some(old), Some(new)) = (&self.timeline[*index].persisted, &item.persisted)
            && old.update_seq > new.update_seq
        {
            return TimelineItemOutcome::Ignored;
        }
        if item.revision > 0 {
            if let Some((index, _)) = self.timeline_index.get(&item.id)
                && self.timeline[*index].revision >= item.revision
            {
                return TimelineItemOutcome::Ignored;
            }
            if item.revision <= self.snapshot_revision {
                return TimelineItemOutcome::Ignored;
            }
        }
        // A real row update replaces any view-only failure for the same row.
        self.local_error_text.remove(&item.id);
        // Streaming delivers one of these per chunk; move the payload
        // rather than copy it.
        let position = match self.timeline_index.get_mut(&item.id) {
            Some((index, revision)) => {
                *revision += 1;
                Some(*index)
            }
            None => None,
        };
        let index = match position {
            Some(index) => {
                let AgentTimelineItem {
                    label: incoming_label,
                    persisted: incoming_persisted,
                    live: incoming_live,
                    truncated: incoming_truncated,
                    revision: incoming_revision,
                    call_id: incoming_call_id,
                    created_ms: incoming_created,
                    item_type: incoming_type,
                    role: incoming_role,
                    title: incoming_title,
                    text: incoming_text,
                    status: incoming_status,
                    input: incoming_input,
                    output: incoming_output,
                    merge: incoming_merge,
                    ..
                } = item;
                let existing = &mut self.timeline[index];
                let part = turn::part(existing);
                let step_before = turn::step_info(existing);
                existing.revision = incoming_revision;
                if let Some(label) = incoming_label {
                    match &mut existing.label {
                        Some(previous) => previous.merge_from(label),
                        None => existing.label = Some(label),
                    }
                }
                existing.persisted = incoming_persisted.or_else(|| existing.persisted.take());
                existing.live = incoming_live.or_else(|| existing.live.take());
                existing.call_id = incoming_call_id.or_else(|| existing.call_id.take());
                existing.truncated = incoming_truncated;
                // The virtualized list caches item heights; tell it this
                // one changed. A remeasure keeps the previous height as a
                // hint and leaves the scroll position alone, so a stream
                // never collapses the scroll range or re-pins the view.
                self.list_state.remeasure_items(index..index + 1);
                let append = incoming_merge == "append"
                    && matches!(incoming_type.as_str(), "message" | "thinking")
                    && incoming_text.is_some();
                if append {
                    let addition = incoming_text.unwrap_or_default();
                    existing
                        .text
                        .get_or_insert_with(String::new)
                        .push_str(&addition);
                } else {
                    existing.created_ms = incoming_created;
                    existing.item_type = incoming_type;
                    existing.role = incoming_role.or_else(|| existing.role.take());
                    existing.title = incoming_title.or_else(|| existing.title.take());
                    existing.text = incoming_text.or_else(|| existing.text.take());
                    existing.status = incoming_status.or_else(|| existing.status.take());
                    existing.input = incoming_input.or_else(|| existing.input.take());
                    existing.output = incoming_output.or_else(|| existing.output.take());
                    existing.merge = incoming_merge;
                }
                if turn::part(&self.timeline[index]) != part {
                    self.turns.rebuild(&self.timeline);
                    // A changed boundary can merge or split an earlier
                    // header. Remeasure without moving the scroll anchor.
                    self.list_state.remeasure_items(0..self.timeline.len());
                } else if let Some(lead) = self.turns.update_step(
                    index,
                    step_before,
                    turn::step_info(&self.timeline[index]),
                ) {
                    self.list_state.remeasure_items(lead..lead + 1);
                }
                index
            }
            None => {
                let index = self.timeline.len();
                self.timeline_index.insert(item.id.clone(), (index, 0));
                self.row_motion.arrive(
                    &item.id,
                    motion::now(),
                    self.list_state.is_following_tail(),
                );
                // A message from the user ends the turn before it, whose
                // reply may now carry the card of what the turn changed.
                let settled = self.turns.tail_reply().filter(|_| turn::starts_turn(&item));
                self.turns.push(&item);
                self.timeline.push(item);
                self.list_state.splice(index..index, 1);
                if let Some(reply) = settled {
                    self.list_state.remeasure_items(reply..reply + 1);
                }
                // The step before a new one loses the gap under it, so
                // the rail joins them: its height changed too.
                if index > 0
                    && matches!(self.turns.row(index), turn::TurnRow::Step(_))
                    && self.turns.row(index - 1) != turn::TurnRow::Plain
                {
                    self.list_state.remeasure_items(index - 1..index);
                }
                if let turn::TurnRow::Step(lead) = self.turns.row(index) {
                    self.list_state.remeasure_items(lead..lead + 1);
                }
                self.time_arrival(session_id, index);
                index
            }
        };
        *self
            .timeline_revisions
            .entry(session_id.to_string())
            .or_insert(0) += 1;
        // A step that arrived or changed may change what its turn's card
        // lists.
        if self.turns.row(index) != turn::TurnRow::Plain
            && let Some(lead) = self.turns.turn_of(index)
        {
            self.turn_changes.forget(&self.timeline[lead].id);
        }
        let id = self.timeline[index].id.clone();
        let anchor = self.scroll_anchor();
        let count = self.timeline.len();
        self.bound_after_row_change(index, self.list_state.is_following_tail());
        if self.timeline.len() != count {
            self.rebuild_window(anchor);
        }
        self.timeline_index
            .get(&id)
            .map(|(index, _)| TimelineItemOutcome::Applied(*index))
            .unwrap_or(TimelineItemOutcome::Ignored)
    }

    /// Insert or replace a session row, heard now; returns whether
    /// anything changed. A reply to a request from an earlier connection
    /// is admitted by that connection first (`admit_session`).
    fn upsert_session(&mut self, mut session: AgentSessionSummary, cx: &mut Context<Self>) -> bool {
        self.admit_session(&mut session, self.host_recovery.epoch, cx);
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.apply_live_summary(session.clone(), cx)
        });
        // An archived row shows no indicator; drop a marker it may carry.
        if session.state == AgentTaskState::Archived {
            self.mark_seen(&session.id);
        }
        let shown_mode = self.shown_permission_mode(&session);
        if let Some(existing) = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session.id)
        {
            if session_summary_eq(existing, &session) {
                return false;
            }
            let mut switched = None;
            if self.selected_session.as_deref() == Some(session.id.as_str()) {
                self.permission_mode = shown_mode;
                // Follow a switch the task made, here or on another surface;
                // a pick waiting for the next message stays.
                if existing.model != session.model {
                    switched = Some(session.clone());
                }
            }
            *existing = session;
            if let Some(switched) = switched {
                self.apply_session_model(&switched, cx);
            }
        } else {
            // A selected task without a row yet still follows its computer's answer.
            if self.selected_session.as_deref() == Some(session.id.as_str()) {
                self.permission_mode = shown_mode;
            }
            self.sessions.insert(0, session);
        }
        self.sync_sidebar(cx);
        true
    }

    /// Empty the composer as its message goes out. The box gets shorter by
    /// the rows it held beyond the first, on the frame this runs; the slot
    /// the sent message then shows in opens from that height, so the
    /// transcript between them holds still instead of dropping.
    fn clear_composer_for_send(&mut self, cx: &mut Context<Self>) {
        self.set_composer_draft(self.composer_draft_target.clone(), "", true);
        let Some(composer) = self.composer.clone() else {
            return;
        };
        let freed = composer.read(cx).height_beyond_one_row();
        composer.update(cx, |input, cx| input.clear(cx));
        self.row_motion.open_slot_from(freed);
    }

    /// Whether the slot under the transcript shows something: the message
    /// being sent or the turn's line.
    fn waiting_slot_shown(&self) -> bool {
        self.has_send_feedback() || (self.awaiting_first_token && self.is_run_active())
    }

    /// One timeline item arrived for the selected session.
    fn apply_incoming_item(
        &mut self,
        session_id: &str,
        item: AgentTimelineItem,
        cx: &mut Context<Self>,
    ) {
        if item.role.as_deref() != Some("user") {
            self.awaiting_first_token = false;
        }
        // Cheap gates first so the common streaming chunk does no extra
        // work; the summary checks read the stored item after the merge.
        let completed = item.status.as_deref() == Some("completed");
        let is_tool = matches!(item.item_type.as_str(), "tool" | "toolCall");
        let new_row = !self.timeline_index.contains_key(&item.id);
        self.load_attachment_images_for(&item, cx);
        let plan = plan_entries(&item);
        let index = match self.apply_timeline_item(session_id, item) {
            TimelineItemOutcome::Applied(index) => index,
            TimelineItemOutcome::Ignored => return,
            TimelineItemOutcome::DeferredLive => {
                // Deferring the transcript occurrence must not hide its plan.
                if let Some(plan) = plan {
                    self.update_live_plan(plan, cx);
                }
                return;
            }
        };
        // A finished reply that names pictures learns their saved copies.
        self.read_reply_pictures(index, cx);
        // The turn's line (or the sent message's status) leaves the slot
        // under the transcript as this row arrives: the row opens from that
        // height, so nothing above it jumps.
        if new_row && self.row_motion.slot_on_screen && !self.waiting_slot_shown() {
            self.row_motion.slot_on_screen = false;
            let id = self.timeline[index].id.clone();
            self.row_motion
                .open_from_more(&id, transcript::WAITING_ROW_HEIGHT);
        }
        if self
            .sidebar_plan
            .as_ref()
            .is_some_and(crate::billing::PlanUsage::on_extra_credits)
            && let Some(row) = self.timeline.get(index)
            && transcript::is_usage_limit(row)
        {
            self.refused_on_credits = Some(row.id.clone());
        }
        if let Some(plan) = plan {
            self.update_live_plan(plan, cx);
        }
        self.follow_application_stream();
        // A newer item after a thinking block finalizes the block; that is
        // when its header summary is requested (it has no status of its
        // own). Streaming chunks merge in place, so `index` stays put and
        // the request-once gate makes repeats cheap.
        if let Some(previous) = index.checked_sub(1)
            && self
                .timeline
                .get(previous)
                .is_some_and(|item| matches!(item.item_type.as_str(), "thinking" | "reasoning"))
        {
            self.maybe_summarize_thinking(previous, cx);
        }
        // A tool call is summarized from its input as soon as the call
        // starts; the request-once gate makes later updates cheap.
        if is_tool && self.summaries_enabled {
            self.maybe_summarize_tool(index, cx);
        }
        if !self.unsaved_summaries.is_empty() {
            self.save_summary(index, cx);
        }
        if completed {
            // A finished item marks a turn boundary: the usage ledger has
            // a new row.
            self.refresh_context_usage(cx);
        }
    }

    /// Pushes that crossed a reconnect rebuild the transcript; they do not
    /// enter like live rows.
    fn replay_after_reconnect(&mut self, events: Vec<AgentServiceEvent>, cx: &mut Context<Self>) {
        self.row_motion.set_quiet(true);
        self.handle_service_events(events, cx);
        self.row_motion.set_quiet(false);
    }

    pub fn handle_service_events(
        &mut self,
        events: Vec<AgentServiceEvent>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = false;
        for event in events {
            changed |= self.apply_service_event(event, cx);
        }
        if changed {
            cx.notify();
        }
    }

    /// Route one backend service event into UI state.
    #[cfg(test)]
    pub fn handle_service_event(&mut self, event: AgentServiceEvent, cx: &mut Context<Self>) {
        if self.apply_service_event(event, cx) {
            cx.notify();
        }
    }

    /// Password maintenance stops the runtime without disconnecting IPC. Keep
    /// this computer's parked chat, but stop admitting sends until the desktop
    /// has verified that the same store is Open again.
    pub(crate) fn begin_store_maintenance(&mut self, cx: &mut Context<Self>) {
        if self.host_recovery.store_maintenance || self.host_recovery.ended {
            return;
        }
        self.host_recovery.store_maintenance = true;
        self.begin_host_epoch(cx);
        self.host_recovery.unavailable = true;
        self.host_recovery.events = None;
        self.booting = true;
        if self.first_send_waiting_for_mcp {
            self.fail_new_session(
                "Message not sent: local data is being updated. Send again when Maple is ready."
                    .into(),
                cx,
            );
        }
        if self.draft {
            self.draft_mcp_defaults = None;
        }
        self.begin_reconnect_navigation();
        self.runtime_error_reason = None;
        self.runtime_error = Some(UiText::key("chat-store-updating"));
        cx.emit(NavigationChanged);
        cx.notify();
    }

    /// Success, rejection and cancellation can all stop the runtime. Its readiness
    /// is independent of the password result; recover once from current host
    /// state, and never retry a prompt as part of restoring that runtime.
    pub(crate) fn end_store_maintenance(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.host_recovery.store_maintenance) || self.host_recovery.ended {
            return;
        }
        self.recover_host(cx);
    }

    /// Rebuild presentation from the owner, preserving the composer and
    /// selection. Buffer a bounded stream while loading, then apply it after
    /// the snapshot. Overflow asks for another snapshot, never a bigger queue.
    fn recover_host(&mut self, cx: &mut Context<Self>) {
        if self.host_recovery.store_maintenance {
            return;
        }
        self.invalidate_turn_timing();
        self.begin_host_epoch(cx);
        let epoch = self.host_recovery.epoch;
        self.host_recovery.unavailable = true;
        self.host_recovery.events = Some(Vec::new());
        self.host_recovery.overflow = false;
        self.begin_reconnect_navigation();
        let selection = self.selection_generation;
        let backend = self.backend.clone();
        let user = self.user_id.clone();
        let selected = self.selected_session.clone();
        let subscription_intent = backend.next_subscription_intent();
        self.runtime_error_reason = None;
        self.runtime_error = None;
        self.call_semantic(
            async move {
                let boot = backend
                    .call_presented::<crate::backend::NavigationBootstrap>(
                        "navigation_bootstrap",
                        (&user,),
                    )
                    .await
                    .map_err(UiFailure::from)?;
                let selected = match selected {
                    Some(task) => Some(
                        backend
                            .open_task_presented(
                                &user,
                                crate::backend::OpenTaskPageRequest {
                                    task,
                                    limit_rows: None,
                                    limit_bytes: None,
                                },
                                subscription_intent,
                            )
                            .await
                            .map_err(UiFailure::from)?,
                    ),
                    None => None,
                };
                Ok::<_, UiFailure>((boot, selected))
            },
            cx,
            move |this, result, cx| {
                if this.host_recovery.epoch != epoch {
                    return;
                }
                if this.host_recovery.overflow {
                    this.recover_host(cx);
                    return;
                }
                match result {
                    Ok((boot, selected)) => {
                        this.persistence_status = boot.persistence_status.clone();
                        let status = boot.runtime_status.clone();
                        let selected_page = selected.as_ref().map(|detail| {
                            (
                                detail.before.is_some(),
                                detail.rows_epoch,
                                detail.plan.clone(),
                                detail.summaries.clone(),
                                detail.live_has_more,
                            )
                        });
                        let selected =
                            selected.map(|detail| maple_agent::agent::AgentSessionDetail {
                                timeline_revision: detail.timeline_revision,
                                session: detail.session,
                                timeline: detail
                                    .timeline
                                    .into_iter()
                                    .map(paging::normalize)
                                    .collect(),
                                queue: detail.queue,
                                mcp_errors: detail.mcp_errors,
                            });
                        let snapshot = crate::backend::RecoverySnapshot {
                            status,
                            selected,
                            bootstrap: crate::backend::LocalBootstrap {
                                project_root: boot.project_root,
                                sessions: Vec::new(),
                                recent_roots: sidebar::bootstrap_projects(
                                    boot.recent_projects,
                                    boot.default_project,
                                ),
                                latest: None,
                                questions: boot.pending_questions,
                            },
                        };
                        let events = this.host_recovery.events.take().unwrap_or_default();
                        let running = events
                            .iter()
                            .rev()
                            .find_map(|event| match event {
                                AgentServiceEvent::RuntimeStatus(status) => Some(status.running),
                                _ => None,
                            })
                            .unwrap_or(snapshot.status.running);
                        if this.selection_generation == selection
                            && let Some((_, _, _, summaries, _)) = &selected_page
                        {
                            this.tool_summaries.extend(
                                summaries
                                    .iter()
                                    .map(|(key, value)| (key.clone(), value.clone().into())),
                            );
                        }
                        // Metadata outside this bounded snapshot may have
                        // changed offline. Drop those projection caches before
                        // applying it, then replay newer buffered pushes below.
                        this.prepare_project_cache_for_recovery(
                            &snapshot.bootstrap.recent_roots,
                            cx,
                        );
                        this.apply_recovery_snapshot(snapshot, selection, cx);
                        if this.selection_generation == selection
                            && let Some((before, epoch, plan, _, live_has_more)) = selected_page
                        {
                            this.pages.generation += 1;
                            this.pages.before = before;
                            this.pages.epoch = Some(epoch);
                            this.pages.after = false;
                            this.pages.loading = false;
                            this.pages.snapshot_partial = live_has_more;
                            if let Some(plan) = plan.and_then(|item| plan_entries(&item)) {
                                this.set_plan(plan);
                            }
                        }
                        this.refresh_sessions(cx);
                        this.replay_after_reconnect(events, cx);
                        this.host_recovery.unavailable = false;
                        this.runtime_error_reason = None;
                        this.runtime_error = None;
                        this.booting = !running;
                        this.check_unresolved_sends(cx);
                        this.dispatch_prepared_uploads(cx);
                        cx.emit(NavigationChanged);
                        // Warm connected computers before their first click.
                        // Catalog mode still suppresses transcript selection and
                        // execution events; warming never opens or runs a task.
                        if this.booting {
                            // A host another client restarted may not have a
                            // runtime yet. Restore catalog/tool availability;
                            // this never replays an admitted prompt. Prepared
                            // uploads still wait for this readiness result.
                            this.start_runtime(cx);
                        } else {
                            this.refresh_models(cx);
                            this.refresh_roots(cx);
                            this.refresh_slash_commands(cx);
                            this.refresh_sidebar_plan(cx);
                            this.refresh_audio_capabilities(cx);
                        }
                        this.finish_navigation_bootstrap(cx);
                    }
                    Err(error) => {
                        this.host_recovery.events = None;
                        this.runtime_error_reason = None;
                        this.runtime_error = Some(UiText::context(
                            "chat-host-reload-failed",
                            "error",
                            error.into(),
                        ));
                    }
                }
                cx.notify();
            },
        );
    }

    fn prepare_project_cache_for_recovery(
        &mut self,
        roots: &[RecentProjectRoot],
        cx: &mut Context<Self>,
    ) {
        self.sidebar.update(cx, |sidebar, _| {
            sidebar.prepare_project_cache_for_recovery(roots)
        });
    }

    fn apply_recovery_snapshot(
        &mut self,
        snapshot: crate::backend::RecoverySnapshot,
        selection: u64,
        cx: &mut Context<Self>,
    ) {
        let workspace = snapshot
            .bootstrap
            .recent_roots
            .iter()
            .find(|root| root.is_default_workspace)
            .cloned();
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.reconcile_default_project(workspace, cx)
        });
        // Revisions are scoped to a host incarnation. Even a restarted host
        // with lower revision numbers must supersede the old partial rows.
        self.pages.reset_live_recovery();
        self.snapshot_revision = 0;
        for item in &mut self.timeline {
            item.revision = 0;
        }
        self.loading_timeline.clear();
        self.finished_runs.clear();
        self.active_runs = snapshot.status.active_runs;
        // The snapshot does not say which runs compact, and a compaction's
        // end may have come while this window was away: forget them all
        // rather than leave one Compacting until its run ends. One that
        // started since comes back with the buffered events replayed next.
        self.compacting_runs.clear();
        // Reads asked of the connection before may answer for what the
        // host had then.
        self.forget_context_reads();
        self.pending_questions.clear();
        self.question_selected.clear();
        // Mode numbers started over with this connection
        // (`begin_host_epoch`), so this snapshot orders from here.
        self.modes_heard.extend(
            snapshot
                .bootstrap
                .sessions
                .iter()
                .chain(snapshot.selected.iter().map(|detail| &detail.session))
                .map(|session| session.id.clone()),
        );
        self.adopt_sessions(snapshot.bootstrap.sessions, self.host_recovery.epoch, cx);
        self.apply_recent_roots(snapshot.bootstrap.recent_roots, cx);
        if self.navigation_only {
            self.project_root = snapshot.bootstrap.project_root;
            self.refresh_project_caption(cx);
        }
        self.handle_service_events(snapshot.bootstrap.questions, cx);
        if self.selection_generation == selection {
            if let Some(detail) = snapshot.selected {
                self.snapshot_revision = detail.timeline_revision;
                // The sidebar keeps this row across the drop; a refused mode step returns to it.
                self.upsert_session(detail.session.clone(), cx);
                self.set_active_session(detail.session, detail.timeline, HashMap::new(), cx);
                self.set_queue(detail.queue.items);
            } else if let Some(deleted) = self.selected_session.clone() {
                // The selected task was deleted while this client was away.
                self.discard_session_draft(&deleted, cx);
                self.new_session(cx);
            }
        }
        self.sync_sidebar(cx);
        if self.draft {
            self.refresh_draft_mcp(cx);
        }
        // A read of a task's mode that was on its way may be lost with
        // the connection.
        self.read_unconfirmed_modes(cx);
        self.send_carried_picks(cx);
    }

    /// Apply one event; returns false when nothing visible changed.
    fn apply_service_event(&mut self, event: AgentServiceEvent, cx: &mut Context<Self>) -> bool {
        use maple_agent::agent::AgentRunEvent;
        if let AgentServiceEvent::PersistenceFailureChanged { status } = &event {
            if self.persistence_status.store_id.is_some()
                && (self.persistence_status.store_id != status.store_id
                    || self.persistence_status.revision > status.revision)
            {
                return false;
            }
            let changed = self.persistence_status != *status;
            self.persistence_status = status.clone();
            return changed;
        }
        // A computer that has not been opened needs navigation state only.
        // Do this before the recovery buffer: a busy transcript must not make
        // the summary snapshot overflow and reload forever.
        if self.navigation_only
            && match &event {
                AgentServiceEvent::TimelineItem { .. }
                | AgentServiceEvent::ThinkingChanged { .. }
                | AgentServiceEvent::SideQuestion { .. } => true,
                AgentServiceEvent::Run { event, .. } => !matches!(
                    event,
                    AgentRunEvent::Started
                        | AgentRunEvent::Finished(_)
                        | AgentRunEvent::SessionUpdated(_)
                ),
                _ => false,
            }
        {
            return false;
        }
        match event {
            AgentServiceEvent::HostReconnecting => {
                self.begin_host_epoch(cx);
                self.host_recovery.unavailable = true;
                self.host_recovery.events = None;
                if self.first_send_waiting_for_mcp {
                    // Nothing was sent. Keep the text, but never resume this
                    // action automatically when a new connection arrives.
                    self.fail_new_session(
                        "Message not sent: the Maple host disconnected. Send again after reconnecting.".into(),
                        cx,
                    );
                }
                if self.draft {
                    self.draft_mcp_defaults = None;
                }
                self.begin_reconnect_navigation();
                self.runtime_error_reason = None;
                // Recovery runs by itself: the header spinner shows it.
                self.runtime_error = None;
                cx.emit(NavigationChanged);
                return true;
            }
            AgentServiceEvent::HostReconnected => {
                self.recover_host(cx);
                return true;
            }
            AgentServiceEvent::RemoteAccessEnded(reason) => {
                self.begin_host_epoch(cx);
                self.host_recovery.unavailable = true;
                self.host_recovery.ended = true;
                self.host_recovery.events = None;
                self.runtime_error_reason = Some(reason.clone());
                self.runtime_error = Some(reason.into());
                cx.emit(NavigationChanged);
                return true;
            }
            AgentServiceEvent::HostDisconnected => {
                if self.host_recovery.ended {
                    return true;
                }
                self.host_recovery.ended = true;
                self.begin_host_epoch(cx);
                self.host_recovery.unavailable = true;
                self.host_recovery.events = None;
                self.runtime_error_reason = None;
                self.runtime_error = Some(UiText::key("chat-host-unavailable"));
                cx.emit(NavigationChanged);
                return true;
            }
            _ => {}
        }
        if let Some(events) = &mut self.host_recovery.events {
            if events.len() < 256 {
                events.push(event);
            } else {
                self.host_recovery.overflow = true;
            }
            return false;
        }
        let row = match &event {
            AgentServiceEvent::TimelineItem {
                session_id, item, ..
            } => Some((session_id, item)),
            AgentServiceEvent::Run {
                session_id,
                event:
                    maple_agent::agent::AgentRunEvent::TimelineItem(item)
                    | maple_agent::agent::AgentRunEvent::Error(item)
                    | maple_agent::agent::AgentRunEvent::QueuePromoted { item, .. },
                ..
            } => Some((session_id, item)),
            _ => None,
        };
        if let Some((session_id, item)) = row
            && self.loading_session.as_ref() == Some(session_id)
        {
            self.loading_timeline.insert(item.id.clone(), item.clone());
        }
        match event {
            AgentServiceEvent::LocalApiChanged
            | AgentServiceEvent::AccountChanged(_)
            | AgentServiceEvent::StoreStateChanged { .. }
            | AgentServiceEvent::PersistenceFailureChanged { .. } => {
                return false;
            }
            AgentServiceEvent::ProjectsChanged { user_id, roots } => {
                if user_id != self.user_id {
                    return false;
                }
                return self.merge_project_metadata(roots, cx);
            }
            AgentServiceEvent::ProjectRemoved {
                user_id,
                project_root,
            } => {
                if user_id != self.user_id {
                    return false;
                }
                self.recent_roots.retain(|root| root.path != project_root);
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.forget_project(&project_root, cx));
                cx.emit(NavigationChanged);
                return true;
            }
            AgentServiceEvent::HistoryReplaced { session_id, .. } => {
                if self.selected_session.as_deref() == Some(session_id.as_str()) {
                    self.reload_timeline(&session_id, cx);
                }
            }
            AgentServiceEvent::QuestionResolved { request_id } => {
                let showing = self
                    .current_question()
                    .is_some_and(|question| question.request_id == request_id);
                self.pending_questions
                    .retain(|question| question.request_id != request_id);
                // A different request's resolution must not discard a
                // draft. Resolving the shown request resets every stage,
                // including saved steps, free text and its placeholder.
                if showing {
                    self.reset_question_card(cx);
                }
                self.sync_sidebar_activity(cx);
            }
            AgentServiceEvent::ThinkingChanged { session_id, state } => {
                self.apply_thinking_changed(&session_id, state);
            }
            AgentServiceEvent::RemoteAccessEnded(_)
            | AgentServiceEvent::HostDisconnected
            | AgentServiceEvent::HostReconnecting
            | AgentServiceEvent::HostReconnected => return false,
            AgentServiceEvent::RuntimeStatus(mut status) => {
                // A runtime that just started points Goose at the account's
                // skills, which the first scan ran before; ask again.
                if status.running && !self.runtime_running_seen && !self.navigation_only {
                    self.runtime_running_seen = true;
                    self.refresh_slash_commands(cx);
                }
                // The status snapshot is authoritative for active runs; one
                // that repeats the known state changes nothing. A snapshot
                // raced with a terminal event must not resurrect that run.
                status
                    .active_runs
                    .retain(|_, run_id| !self.finished_runs.contains(run_id));
                if self.active_runs == status.active_runs {
                    return false;
                }
                self.active_runs = status.active_runs;
                self.retain_running_compactions();
                // Run membership decides the inbox sections: a task woken
                // from elsewhere moves the moment the snapshot lands.
                self.sync_sidebar(cx);
            }
            AgentServiceEvent::SessionCreated(session) => {
                return self.upsert_session(session, cx);
            }
            AgentServiceEvent::SessionUpdated { session, .. } => {
                self.note_reported_session(&session);
                let selected = self.is_selected(&session.id);
                let changed = self.upsert_session(session, cx);
                // A compaction asked for elsewhere, without a run, ends with
                // this update alone; the task's context may have moved.
                if selected {
                    self.refresh_context_usage(cx);
                }
                return changed;
            }
            AgentServiceEvent::TimelineItem {
                session_id,
                run_id,
                item,
            } => {
                self.observe_send_projection(&session_id, run_id.as_deref(), &item);
                if self.selected_session.as_deref() == Some(session_id.as_str()) {
                    self.apply_incoming_item(&session_id, item, cx);
                } else {
                    self.bump_timeline_revision(&session_id);
                    return false;
                }
            }
            AgentServiceEvent::Question {
                session_id,
                request_id,
                questions,
            } => {
                if self
                    .pending_questions
                    .iter()
                    .any(|queued| queued.request_id == request_id)
                {
                    return false;
                }
                // A permission request is worded here, not by the runtime's
                // English fallback in `question`.
                let permission = questions
                    .first()
                    .and_then(|question| question.permission.as_ref());
                self.notify_desktop(
                    &session_id,
                    &tr(if permission.is_some() {
                        "chat-notification-permission"
                    } else {
                        "chat-notification-question"
                    }),
                    &tr("chat-notification-respond"),
                    || match permission {
                        Some(prompt) => transcript::permission_notification_body(prompt),
                        None => questions
                            .first()
                            .map(|question| question.question.chars().take(140).collect())
                            .unwrap_or_default(),
                    },
                    cx,
                );
                // Questions queue per session; one for a task that is not
                // on screen shows its card when the user switches there.
                let shows_now = self.current_question().is_none()
                    && self.selected_session.as_deref() == Some(session_id.as_str());
                self.pending_questions.push(PendingQuestion {
                    session_id,
                    request_id,
                    questions,
                });
                self.sync_sidebar_activity(cx);
                if shows_now {
                    // A fresh question takes the card; follow-ups queue
                    // behind it and keep the user's picks on this one.
                    self.question_selected.clear();
                    self.question_collapsed = false;
                    self.ensure_question_input(cx);
                    self.question_focus_pending = true;
                }
            }
            AgentServiceEvent::Run {
                session_id,
                run_id,
                event,
            } => return self.handle_run_event(&session_id, &run_id, event, cx),
            AgentServiceEvent::SideQuestion {
                request_id, event, ..
            } => {
                let Some(btw) = self.btw.as_mut() else {
                    return false;
                };
                if btw.request_id != request_id {
                    // A closed or replaced question; its stream is ignored.
                    return false;
                }
                match event {
                    SideQuestionEvent::Chunk(text) => {
                        if let Some(turn) = btw.turns.last_mut() {
                            turn.answer.push_str(&text);
                        }
                        btw.revision += 1;
                    }
                    SideQuestionEvent::Finished => btw.pending = false,
                    SideQuestionEvent::Error(message) => {
                        btw.pending = false;
                        btw.error = Some(message.into());
                    }
                }
            }
        }
        true
    }

    fn is_selected(&self, session_id: &str) -> bool {
        self.selected_session.as_deref() == Some(session_id)
    }

    /// Count a timeline event for a session that is not on screen. A
    /// snapshot load for that session in flight sees the moved revision
    /// and fetches again, so chunks that land while it loads are not lost.
    fn bump_timeline_revision(&mut self, session_id: &str) {
        *self
            .timeline_revisions
            .entry(session_id.to_string())
            .or_insert(0) += 1;
        // A run whose rows this view did not take in is no longer one it
        // can time: it cannot tell where the run's turns began.
        if let Some(timed) = self.run_clocks.get_mut(session_id) {
            timed.stop_timing();
        }
    }

    /// Drop every queued question of a session whose run ended.
    fn clear_session_questions(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let before = self.pending_questions.len();
        self.pending_questions
            .retain(|question| question.session_id != session_id);
        if self.pending_questions.len() != before {
            if self.is_selected(session_id) {
                self.reset_question_card(cx);
            }
            self.sync_sidebar_activity(cx);
        }
    }

    fn handle_run_event(
        &mut self,
        session_id: &str,
        run_id: &str,
        event: maple_agent::agent::AgentRunEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        use maple_agent::agent::AgentRunEvent;
        if let AgentRunEvent::TimelineItem(item) | AgentRunEvent::QueuePromoted { item, .. } =
            &event
        {
            self.observe_send_projection(session_id, Some(run_id), item);
        }
        match event {
            AgentRunEvent::SessionUpdated(session) => {
                self.note_reported_session(&session);
                return self.upsert_session(session, cx);
            }
            AgentRunEvent::Started => {
                self.active_runs
                    .insert(session_id.to_string(), run_id.to_string());
                // A run begun on another surface must not make the previous
                // turn live before this turn's canonical user row arrives.
                if self.is_selected(session_id) {
                    self.awaiting_first_token = true;
                }
                self.run_began(session_id, run_id, cx);
                // The sections read `active_runs`; keep them in step.
                self.sync_sidebar(cx);
                self.start_usage_poller(session_id.to_string(), cx);
                self.refresh_context_usage(cx);
            }
            AgentRunEvent::TimelineItem(item) => {
                if self.is_selected(session_id) {
                    self.apply_incoming_item(session_id, item, cx);
                } else {
                    self.bump_timeline_revision(session_id);
                    return false;
                }
            }
            AgentRunEvent::SubagentStarted {
                id,
                task,
                background,
                external,
            } => {
                if !self.is_selected(session_id) {
                    return false;
                }
                self.start_subagent(id, task, background, external, cx);
            }
            AgentRunEvent::SubagentActivity { id, tool } => {
                if !self.is_selected(session_id) {
                    return false;
                }
                let Some(subagent) = self.subagents.iter_mut().find(|subagent| subagent.id == id)
                else {
                    return false;
                };
                let tool = SharedString::from(tool);
                if subagent.activity.as_ref() == Some(&tool) {
                    return false;
                }
                subagent.activity = Some(tool);
            }
            AgentRunEvent::SubagentFinished { id } => {
                if !self.is_selected(session_id) {
                    return false;
                }
                let before = self.subagents.len();
                self.subagents.retain(|subagent| subagent.id != id);
                if self.subagents.len() == before {
                    return false;
                }
                self.subagent_epoch += 1;
            }
            AgentRunEvent::SetupWarning(message) => {
                if self.is_selected(session_id) {
                    self.notice = Some(message.into());
                }
            }
            // The reload that follows shows the compaction's notice; the
            // frame says it is under way meanwhile. Each task keeps its own,
            // so leaving and coming back mid-compaction still shows it.
            AgentRunEvent::Compacting => {
                if !self.compacting_runs.insert(session_id.to_string())
                    || !self.is_selected(session_id)
                {
                    return false;
                }
            }
            AgentRunEvent::Compacted => {
                self.compacting_runs.remove(session_id);
                if !self.is_selected(session_id) {
                    return false;
                }
                self.refresh_context_usage(cx);
            }
            AgentRunEvent::CompactionStopped => {
                if !self.compacting_runs.remove(session_id) || !self.is_selected(session_id) {
                    return false;
                }
            }
            AgentRunEvent::HistoryReplaced => {
                if self.is_selected(session_id) {
                    // Replace history only; the run keeps flowing.
                    let session_id = session_id.to_string();
                    self.reload_timeline(&session_id, cx);
                }
            }
            AgentRunEvent::Error(item) => {
                if self.is_selected(session_id) {
                    // Like any reply, an error ends the wait: the waiting
                    // row leaves and the error opens from its space.
                    self.apply_incoming_item(session_id, item, cx);
                } else {
                    self.bump_timeline_revision(session_id);
                    return false;
                }
            }
            AgentRunEvent::Finished(terminal) => {
                self.finish_send_preview(session_id, run_id);
                if self.finished_runs.len() >= FINISHED_RUNS_KEPT {
                    self.finished_runs.pop_front();
                }
                self.finished_runs.push_back(run_id.to_string());
                // Only retire the run that actually finished; a late
                // Finished from a cancelled run must not clear a newer one.
                let owns_session = self
                    .active_runs
                    .get(session_id)
                    .is_none_or(|active| active == run_id);
                if owns_session {
                    self.active_runs.remove(session_id);
                    // A compaction cannot outlive its run, whatever its
                    // own end said or failed to say.
                    self.compacting_runs.remove(session_id);
                    // The markers follow the latest terminal: a completion
                    // or a failure off screen sets one; a stop sets none.
                    // Opening the task (`set_active_session`) is the only
                    // other writer.
                    self.mark_seen(session_id);
                    if !(self.visible && self.is_selected(session_id)) {
                        match terminal {
                            maple_agent::agent::AgentRunTerminal::Completed => {
                                self.completed_unread_sessions
                                    .insert(session_id.to_string());
                            }
                            maple_agent::agent::AgentRunTerminal::Failed => {
                                self.failed_unread_sessions.insert(session_id.to_string());
                            }
                            maple_agent::agent::AgentRunTerminal::Cancelled => {}
                        }
                    }
                    // Waking or retiring a run moves a task between
                    // sections; the entries must follow the same frame.
                    self.sync_sidebar(cx);
                    // A subagent the run was waiting for ended with it. A
                    // background one works on and is collected by a later
                    // turn, so its row stays.
                    if self.is_selected(session_id) {
                        let before = self.subagents.len();
                        self.subagents.retain(|subagent| subagent.background);
                        if self.subagents.len() != before {
                            self.subagent_epoch += 1;
                        }
                    }
                    // The run that asked is gone (stopped or failed): its
                    // questions would block the composer forever.
                    self.clear_session_questions(session_id, cx);
                }
                if self.is_selected(session_id) {
                    // Another task finishing must not hide the line for
                    // the send that is still waiting here.
                    self.awaiting_first_token = false;
                    self.refresh_context_usage(cx);
                    // A run that ended mid-thought leaves the thinking
                    // block newest; the run's end finalizes it.
                    if let Some(last) = self.timeline.len().checked_sub(1) {
                        self.maybe_summarize_thinking(last, cx);
                    }
                }
                self.notify_desktop(
                    session_id,
                    "Maple",
                    &tr("chat-notification-finished"),
                    || {
                        let title = self
                            .sessions
                            .iter()
                            .find(|session| session.id == session_id)
                            .map(|session| session.title.as_str())
                            .map(str::to_owned)
                            .unwrap_or_else(|| tr("chat-task").to_string());
                        self.messages
                            .get("chat-notification-task-finished", [("title", title.into())])
                            .to_string()
                    },
                    cx,
                );
                self.refresh_sidebar_plan(cx);
                // One quiet catch-up per finished run; partial output alone
                // must never start a refresh loop while the run is active.
                if owns_session
                    && self.is_selected(session_id)
                    && !self.pages.after
                    && self.pages.has_live_gap()
                    && self.list_state.is_following_tail()
                {
                    self.recover_paged_latest(cx);
                }
            }
            AgentRunEvent::QueueChanged(snapshot) => {
                if !self.is_selected(session_id) {
                    return false;
                }
                self.set_queue(snapshot.items);
            }
            AgentRunEvent::QueuePromoted { snapshot, item, .. } => {
                if !self.is_selected(session_id) {
                    return false;
                }
                self.set_queue(snapshot.items);
                // The promoted message is a user turn like any other: its
                // attachments load and the plan and summaries follow it.
                self.apply_incoming_item(session_id, item, cx);
            }
        }
        true
    }
}

impl EventEmitter<crate::update::UpdateRequested> for ChatScreen {}
impl EventEmitter<LoggedOut> for ChatScreen {}
impl EventEmitter<SignOutFailed> for ChatScreen {}

impl EventEmitter<OpenSettings> for ChatScreen {}
impl EventEmitter<OpenSettingsSection> for ChatScreen {}
impl EventEmitter<crate::ui::store_gate::RetryStorePersistence> for ChatScreen {}

/// Height hint for transcript rows that have not been measured yet, so a
/// freshly opened task has a scrollbar of about the right size on its
/// first frame. Rows are measured as they scroll into view.
const TRANSCRIPT_ROW_ESTIMATE: gpui::Pixels = px(96.);

/// The transcript list: bottom-aligned, following its tail so streaming
/// content stays in view until the user scrolls up, with enough overdraw
/// that a fast wheel scroll lands on measured rows.
fn same_timeline_occurrence(a: &AgentTimelineItem, b: &AgentTimelineItem) -> bool {
    match (&a.persisted, &b.persisted) {
        (Some(a), Some(b)) => {
            a.task_id == b.task_id && a.rows_epoch == b.rows_epoch && a.row_seq == b.row_seq
        }
        _ => match (&a.live, &b.live) {
            (Some(a), Some(b)) => a == b,
            _ => {
                a.persisted.is_none()
                    && b.persisted.is_none()
                    && a.live.is_none()
                    && b.live.is_none()
                    && a.id == b.id
            }
        },
    }
}

fn transcript_list_state() -> gpui::ListState {
    let state = gpui::ListState::new(0, gpui::ListAlignment::Bottom, px(1024.));
    state.set_follow_mode(gpui::FollowMode::Tail);
    state
}

impl ChatScreen {
    /// Refresh only presentation derived from locale; keep task, draft, search,
    /// scroll anchors and all backend generations untouched.
    fn refresh_locale(&mut self, cx: &mut Context<Self>) {
        let locale = crate::ui::i18n::current_locale();
        if self.locale == locale {
            return;
        }
        self.locale = locale;
        self.refresh_project_caption(cx);
        self.derived.clear();
        if let Some(composer) = &self.composer {
            let text = composer.read(cx).text_ref();
            self.slash_entries = match text.strip_prefix('/') {
                Some(token) if !token.contains(char::is_whitespace) && !token.contains('/') => {
                    slash_entries_for(token, &self.slash_commands)
                }
                _ => Vec::new(),
            };
        }
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.refresh_locale(cx));
        self.list_state.remeasure_items(0..self.timeline.len());
    }
}

/// The largest size at which a picture of `natural` pixels shows whole
/// inside `bounds`; `bounds` itself while the picture's size is unknown.
fn fit_within(
    natural: Option<gpui::Size<gpui::DevicePixels>>,
    bounds: gpui::Size<gpui::Pixels>,
) -> gpui::Size<gpui::Pixels> {
    let Some(natural) = natural.filter(|size| size.width.0 > 0 && size.height.0 > 0) else {
        return bounds;
    };
    let (width, height) = (natural.width.0 as f32, natural.height.0 as f32);
    let scale = (bounds.width.as_f32() / width).min(bounds.height.as_f32() / height);
    gpui::size(px(width * scale), px(height * scale))
}

impl Render for ChatScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.release_pictures(window, cx);
        self.refresh_locale(cx);
        // Refreshed every frame; activation changes force a redraw, so
        // this tracks focus closely enough to gate notifications.
        self.window_active = window.is_window_active();
        let vim_in_sidebar = self.application_vim_enabled
            && self.application_vim.region == self::navigation::ChatRegion::Sidebar;
        self.sidebar
            .update(cx, |sidebar, cx| sidebar.set_vim_active(vim_in_sidebar, cx));
        // First, so a dialog's focus request below wins over a menu handing
        // focus back.
        self.popup.sync_focus(window, cx);
        self.sync_lightbox_focus(window, cx);
        if let Some(dialog) = self
            .project_folder_dialog
            .clone()
            .filter(|_| self.lightbox.is_none())
        {
            self.sidebar
                .update(cx, |sidebar, cx| sidebar.sync_popup_focus(window, cx));
            dialog.update(cx, |dialog, cx| dialog.sync_focus(window, cx));
        }
        if self.dialog_focus_pending
            && self.project_folder_dialog.is_none()
            && self.lightbox.is_none()
        {
            self.dialog_focus_pending = false;
            if let Some(handle) = self.dialog_focus.clone() {
                window.focus(&handle, cx);
            }
        }
        // A window with no focused element has no dispatch path: menu
        // items validate as unavailable and shortcuts fall through. The
        // login screen's fields leaving, or a rename field closing, can
        // leave it that way; the screen takes focus back.
        if window.focused(cx).is_none() {
            self.screen_focus_pending = true;
        }
        if self.screen_focus_pending
            && self.project_folder_dialog.is_none()
            && self.lightbox.is_none()
        {
            self.screen_focus_pending = false;
            if self.application_vim_enabled {
                if let Some(handle) = self.application_focus.clone() {
                    window.focus(&handle, cx);
                }
            } else if let Some(composer) = self.composer.clone() {
                let handle = composer.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
        }
        if self.question_focus_pending
            && self.project_folder_dialog.is_none()
            && self.lightbox.is_none()
        {
            self.question_focus_pending = false;
            if self.application_vim_enabled {
                if let Some(handle) = self.application_focus.clone() {
                    window.focus(&handle, cx);
                }
            } else if self.current_question().is_some()
                && let Some(input) = self.pending_question_input.clone()
            {
                let handle = input.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
            }
        }
        if self.lightbox.is_none() {
            self.focus_feedback(window, cx);
        }
        // A trust response can arrive while an image is open. Keep other
        // dialogs pending until the image releases its modal focus.
        let feedback = self
            .lightbox
            .is_none()
            .then(|| self.render_feedback(cx))
            .flatten();
        let confirm = self
            .confirm
            .clone()
            .filter(|_| self.lightbox.is_none())
            .map(|dialog| self.render_confirm(&dialog, cx));
        let trust_prompt = self
            .trust_prompt
            .clone()
            .filter(|_| self.lightbox.is_none())
            .map(|status| {
                self.render_trust_prompt(&status, cx)
                    .debug_selector(|| "trust-backdrop".to_string())
            });
        let empty = self.shows_empty_state();
        let sidebar_expansion = self.sidebar_expansion(window, cx);
        let rise = gpui::point(px(0.), motion::RISE);
        let composer_resize = self.composer_resize_frame(window, cx);
        let main = if empty {
            // No slot under a transcript here; rows opening from it start at
            // 0, and the next slot to appear comes with a send.
            self.row_motion.show_empty_state();
            self.render_empty_state(composer_resize, window, cx)
        } else {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .h_full()
                .min_w_0()
                // Whatever the pointer is over, a wheel that nothing there
                // takes scrolls the transcript.
                .on_scroll(cx.listener(Self::scroll_transcript_from_pane))
                .child(self.render_transcript(window, cx))
                .children(self.render_under_transcript(window, cx))
                .when_some(self.current_question(), |container, question| {
                    let input = self.pending_question_input.clone();
                    let step = self.question_step;
                    let enter = gpui::ElementId::Name(
                        format!("question-card-enter-{}", question.request_id).into(),
                    );
                    // Each option shows the key bound to it right now. One
                    // keymap lookup per option on show; a card has a handful.
                    let key_labels = question
                        .questions
                        .get(step.min(question.questions.len().saturating_sub(1)))
                        .filter(|entry| entry.permission.is_none())
                        .map(|entry| {
                            (0..entry.options.len().min(9))
                                .map(|index| question_key_label(index, window))
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    // Same column and gutter as the composer under it. Like
                    // the cards above the composer, a new question rises in
                    // and leaves at once.
                    container.child(motion::slide_in(
                        div().w_full().max_w(CONTENT_WIDTH).mx_auto().px_6().child(
                            render_question_card(
                                question,
                                step,
                                self.question_collapsed,
                                input,
                                &self.question_selected,
                                &key_labels,
                                &self.messages,
                                cx,
                            ),
                        ),
                        enter,
                        motion::ENTER,
                        rise,
                    ))
                })
                .child(
                    div()
                        .relative()
                        .w_full()
                        .max_w(CONTENT_WIDTH)
                        .mx_auto()
                        .px_6()
                        .pb_4()
                        .map(|wrap| match composer_resize {
                            // Easing between its text's height and expanded.
                            Some((_, height)) => {
                                wrap.flex_none().h(height).min_h_0().flex().flex_col()
                            }
                            None if self.composer_expanded => wrap
                                .flex_none()
                                .h(gpui::relative(composer::EXPANDED_SHARE))
                                .min_h_0()
                                .flex()
                                .flex_col(),
                            None => wrap,
                        })
                        // The composer, its cards and the palette keep their
                        // own wheel; the space beside them scrolls the
                        // transcript.
                        .on_scroll(|_, _, cx| cx.stop_propagation())
                        // Cards above the composer rise in when they appear
                        // and leave at once.
                        .children(self.render_btw_card(cx).map(|card| {
                            motion::slide_in(card, "btw-card-enter", motion::ENTER, rise)
                        }))
                        .children(self.render_subagents_card(cx).map(|card| {
                            motion::slide_in(card, "subagents-card-enter", motion::ENTER, rise)
                        }))
                        .children(self.render_plan_card(cx).map(|card| {
                            motion::slide_in(card, "plan-card-enter", motion::ENTER, rise)
                        }))
                        .child(self.render_composer(window, cx))
                        .children(self.render_slash_palette(cx))
                        .children(self.render_persistence_failure(cx))
                        .child(composer::measure(
                            &self.composer_frame,
                            |frame, bounds, _| {
                                frame.region = Some(bounds.size.height);
                            },
                        )),
                )
                // Expanded, the composer region takes `EXPANDED_SHARE` of this
                // column.
                .child(composer::measure(
                    &self.composer_frame,
                    |frame, bounds, _| {
                        frame.room = Some(bounds.size.height * composer::EXPANDED_SHARE);
                    },
                ))
        };
        div()
            .key_context(self.application_vim_context())
            .when_some(
                self.application_vim_enabled
                    .then(|| self.application_focus.clone())
                    .flatten(),
                |root, focus| root.track_focus(&focus),
            )
            .on_action(cx.listener(Self::chat_escape))
            .on_action(cx.listener(Self::copy_selection))
            .on_action(cx.listener(Self::new_task_action))
            .on_action(cx.listener(Self::focus_search))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(Self::toggle_archived))
            .on_action(cx.listener(Self::open_app_settings))
            .on_action(cx.listener(Self::choose_project))
            .on_action(cx.listener(Self::previous_task))
            .on_action(cx.listener(Self::next_task))
            .on_action(cx.listener(Self::pick_question_option))
            .on_action(cx.listener(Self::select_all_transcript))
            .on_action(cx.listener(Self::app_vim_next))
            .on_action(cx.listener(Self::app_vim_previous))
            .on_action(cx.listener(Self::app_vim_first))
            .on_action(cx.listener(Self::app_vim_last))
            .on_action(cx.listener(Self::app_vim_activate))
            .on_action(cx.listener(Self::app_vim_collapse))
            .on_action(cx.listener(Self::app_vim_expand))
            .on_action(cx.listener(Self::app_vim_copy))
            .on_action(cx.listener(Self::app_vim_search))
            .on_action(cx.listener(Self::app_vim_escape))
            .on_action(cx.listener(Self::app_vim_composer))
            .on_action(cx.listener(Self::app_vim_newest_assistant))
            .on_action(cx.listener(Self::app_vim_next_assistant))
            .on_action(cx.listener(Self::app_vim_previous_assistant))
            .on_action(cx.listener(Self::app_vim_next_annotation))
            .on_action(cx.listener(Self::app_vim_previous_annotation))
            .on_action(cx.listener(Self::app_vim_count))
            .on_action(cx.listener(Self::app_vim_move_region))
            .on_key_down(cx.listener(Self::type_into_composer))
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .bg(gpui::rgb(theme::bg_app()))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(self.render_sidebar(sidebar_expansion, window, cx))
                    .child(
                        div()
                            .relative()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .h_full()
                            .min_w_0()
                            .bg(gpui::rgb(theme::bg_app()))
                            .child(
                                // The header is the window's title bar; a wheel
                                // over it scrolls nothing.
                                self.render_header(sidebar_expansion, window, cx)
                                    .on_scroll(|_, _, cx| cx.stop_propagation()),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "task-content".to_string())
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
                                    .bg(gpui::rgb(theme::bg_app()))
                                    .child(main),
                            ),
                    ),
            )
            .when_some(self.lightbox.clone(), |root, image| {
                self.drawn_pictures
                    .borrow_mut()
                    .insert(Arc::as_ptr(&image) as usize);
                // The card is the picture and nothing more, so a click
                // beside it lands on the backdrop and closes the preview.
                // Until the picture has decoded its shape is unknown and
                // the card takes all the room it may.
                let viewport = window.viewport_size();
                let card = fit_within(
                    Arc::clone(&image)
                        .use_render_image(window, cx)
                        .filter(|picture| picture.frame_count() > 0)
                        .map(|picture| picture.size(0)),
                    gpui::size(viewport.width * 0.9, viewport.height * 0.9),
                );
                root.child(
                    div()
                        .id("lightbox")
                        .debug_selector(|| "lightbox".to_string())
                        .role(gpui::Role::Dialog)
                        .aria_label(tr("chat-attachment-image"))
                        .track_focus(&self.lightbox_focus)
                        .key_context("Dialog")
                        // Covers the screen: pointer and keyboard input reach
                        // nothing underneath, including during its entrance.
                        .occlude()
                        .absolute()
                        .size_full()
                        .top_0()
                        .left_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_key_down(cx.listener(
                            |this, event: &gpui::KeyDownEvent, _window, cx| {
                                if event.keystroke.key == "escape" {
                                    this.close_lightbox(cx);
                                }
                                cx.stop_propagation();
                            },
                        ))
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.close_lightbox(cx);
                        }))
                        .child(widgets::dialog_scrim())
                        .child(widgets::dialog_card(
                            div()
                                .id("lightbox-card")
                                .relative()
                                // Explicit dimensions keep intrinsic screenshot
                                // sizes out of layout. Contain preserves the
                                // whole image at every window size.
                                .w(card.width)
                                .h(card.height)
                                .on_click(|_, _, cx| cx.stop_propagation())
                                .child(
                                    gpui::img(gpui::ImageSource::Image(image))
                                        // GPUI plays a GIF only for an image with an id.
                                        .id("lightbox-image")
                                        .debug_selector(|| "lightbox-image".to_string())
                                        .size_full()
                                        .aspect_ratio(card.width / card.height)
                                        .object_fit(gpui::ObjectFit::Contain),
                                ),
                        ))
                        .child(
                            div().absolute().top_3().right_3().child(
                                widgets::icon_button(
                                    "lightbox-close",
                                    "x",
                                    tr("chat-close"),
                                    px(16.),
                                    theme::on_accent(),
                                )
                                .debug_selector(|| "lightbox-close".to_string())
                                .size_8()
                                .rounded_full()
                                .bg(theme::overlay_hover())
                                .on_click(cx.listener(
                                    |this, _event, _window, cx| {
                                        this.close_lightbox(cx);
                                        cx.stop_propagation();
                                    },
                                )),
                            ),
                        ),
                )
            })
            .children(confirm)
            .children(feedback)
            .children(trust_prompt)
            .children(
                self.project_folder_dialog
                    .clone()
                    .filter(|_| self.lightbox.is_none())
                    .map(|dialog| {
                        embed_cached_view(
                            dialog,
                            gpui::StyleRefinement::default()
                                .absolute()
                                .inset_0()
                                .size_full(),
                            window.is_a11y_active(),
                        )
                    }),
            )
    }
}

/// Embed `view` as a cached view, or render it every frame while an
/// accessibility client is connected.
///
/// GPUI builds its accessibility tree during prepaint and paint, and a cached
/// view that reuses its last frame runs neither. Each tree update replaces the
/// whole tree, so any repaint elsewhere in the window would remove the view's
/// nodes, focus, and action handlers until the view next re-rendered.
fn embed_cached_view<V: Render>(
    view: Entity<V>,
    style: gpui::StyleRefinement,
    a11y_active: bool,
) -> gpui::AnyElement {
    if a11y_active {
        let mut wrapper = div();
        *wrapper.style() = style;
        wrapper.child(view).into_any_element()
    } else {
        view.cached(style).into_any_element()
    }
}

/// The empty state's title. It is the pane's one heading, so screen readers
/// hear it as a level 1 heading. GPUI leaves plain text out of the
/// accessibility tree, so the label carries the same words.
fn empty_title(text: SharedString) -> gpui::Stateful<Div> {
    div()
        .id("empty-title")
        .role(gpui::Role::Heading)
        .aria_level(1)
        .aria_label(text.clone())
        .debug_selector(|| "empty-title".to_string())
        // Its own space and the gap to the composer.
        .mb_12()
        .font_family(crate::assets::FONT_DISPLAY)
        .text_size(px(36.))
        .line_height(px(48.))
        .text_color(gpui::rgb(theme::display_text()))
        .child(text)
}

fn update_mark(failed: bool) -> Div {
    div()
        .flex_none()
        .size(px(28.))
        .rounded(theme::RADIUS_SM)
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui::rgb(if failed {
            theme::bg_sidebar_pill()
        } else {
            theme::accent_container()
        }))
        .child(icon(
            if failed { "circle-alert" } else { "download" },
            px(16.),
            if failed {
                theme::text_muted()
            } else {
                theme::accent_ink()
            },
        ))
}

impl ChatScreen {
    fn render_sidebar(
        &mut self,
        expansion: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let width = SIDEBAR_RAIL_WIDTH + (SIDEBAR_WIDTH - SIDEBAR_RAIL_WIDTH) * expansion;
        div()
            .relative()
            .flex_none()
            .w(width)
            .h_full()
            .bg(gpui::rgb(theme::bg_sidebar()))
            // Clip only during motion: settled sidebar menus may extend
            // into the content pane as before.
            .when(expansion > 0. && expansion < 1., |column| {
                column.overflow_hidden()
            })
            .when(expansion < 1., |column| {
                column.child(self.render_sidebar_rail(cx))
            })
            .when(expansion > 0., |column| {
                column.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(SIDEBAR_WIDTH)
                        .h_full()
                        .opacity(expansion)
                        // Fixed bounds keep labels from wrapping as the
                        // outer column narrows; settled frames stay cached.
                        .child(embed_cached_view(
                            self.sidebar.clone(),
                            gpui::StyleRefinement::default()
                                .w(SIDEBAR_WIDTH)
                                .h_full()
                                .flex_none(),
                            window.is_a11y_active(),
                        )),
                )
            })
            .child(self.render_sidebar_settings(expansion, window, cx))
    }

    /// The Settings chevron: points up at the menu above while closed, and
    /// turns down once it is open.
    fn settings_menu_chevron(open: bool) -> motion::Animated {
        motion::animated(
            "settings-menu-chevron",
            if open { 1. } else { 0. },
            motion::TOGGLE,
            |open| {
                icon("chevron-down", px(12.), theme::text_muted())
                    .with_transformation(gpui::Transformation::rotate(gpui::radians(
                        std::f32::consts::PI * (1. - open),
                    )))
                    .into_any_element()
            },
        )
    }

    fn render_sidebar_settings(
        &mut self,
        expansion: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let expanded = expansion > 0.95;
        let open = self.popup.is_open(&ChatPopup::Settings);
        let notice = self.update_notice();
        let inline = expanded && notice.is_some();
        let stacked = !expanded && notice.is_some();
        let retryable = notice.as_ref().is_some_and(|(_, _, failed)| *failed);
        let update_button = notice.map(|(title, _, failed)| {
            let ready = self.update.state == crate::update::State::Ready;
            let label = if ready {
                tr("chat-update-ready-detail")
            } else {
                title
            };
            widgets::ghost_button("settings-update")
                .debug_selector(|| "settings-update".to_string())
                .aria_label(label.clone())
                .a11y_synthetic_children(move |tree| {
                    if ready {
                        tree.parent_node()
                            .set_has_popup(gpui::accesskit::HasPopup::Dialog);
                    }
                })
                .tooltip(widgets::tooltip(label, None))
                .tooltip_show_delay(widgets::ICON_TOOLTIP_DELAY)
                .flex_none()
                .p_0()
                .size(px(32.))
                .rounded(theme::RADIUS_SM)
                .tab_index(if expanded { 7 } else { 6 })
                .on_key_down(Self::sidebar_button_key_down)
                .child(update_mark(failed))
                .when(!failed, |button| {
                    button.on_click(cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.popup.close(cx);
                        this.open_update(cx);
                    }))
                })
        });
        // A failure has nothing to do in one click, so its mark opens the
        // menu, where the header says what failed and offers Retry.
        let update_button = update_button.map(|button| {
            if retryable {
                self.popup
                    .trigger(ChatPopup::Settings, button, cx, |this, _, cx| {
                        this.popup.toggle(ChatPopup::Settings, cx);
                    })
                    .into_any_element()
            } else {
                button.into_any_element()
            }
        });
        let button = if inline {
            // The row owns the hover plate; keep Settings' separate target transparent.
            div()
                .id("open-settings")
                .role(gpui::Role::Button)
                .flex()
                .items_center()
                .py_2()
                .text_sm()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::rgb(theme::text_secondary()))
                .cursor_pointer()
                .focus_visible(widgets::focus_ring)
                .hover(|style| style.text_color(gpui::rgb(theme::text_primary())))
                // The same type as the button below, with no plate of its own.
                .hover_bg(gpui::transparent_black())
                .highlighted(false)
        } else {
            widgets::ghost_button("open-settings")
        };
        let button = button
            // After a failure nothing is available; the mark beside it says so.
            .aria_label(if self.update.show_banner && !retryable {
                tr("chat-settings-menu-update")
            } else {
                tr("chat-settings-menu")
            })
            .a11y_synthetic_children(|tree| {
                tree.parent_node()
                    .set_has_popup(gpui::accesskit::HasPopup::Menu);
            })
            .debug_selector(|| "open-settings".to_string())
            .when(!inline, |button| button.w_full())
            .h(px(40.))
            .px_2()
            .rounded(theme::RADIUS_SM)
            .tab_index(if stacked { 7 } else { 6 })
            .on_key_down(Self::sidebar_button_key_down)
            .when(open && !inline, |button| {
                button.bg(gpui::rgb(theme::bg_sidebar_row_hover()))
            })
            .child(icon("settings", px(16.), theme::text_secondary()))
            .when(expanded, |button| {
                button
                    .justify_start()
                    .gap_2()
                    .child(gpui::text!(tr("chat-settings")))
                    .when(!inline, |button| {
                        button
                            .child(div().flex_1())
                            .child(Self::settings_menu_chevron(open))
                    })
            });
        let button = self
            .popup
            .trigger(ChatPopup::Settings, button, cx, |this, _, cx| {
                this.popup.toggle(ChatPopup::Settings, cx);
            });
        let controls = if expanded {
            let row = div()
                .id("settings-controls")
                .debug_selector(|| "settings-controls".to_string())
                .w_full()
                .h(px(40.))
                .rounded(theme::RADIUS_SM)
                .flex()
                .items_center()
                .gap(px(2.))
                .when(open, |row| row.bg(gpui::rgb(theme::bg_sidebar_row_hover())));
            if inline {
                // Extend Settings' pointer target without another keyboard stop.
                let tail = div()
                    .id("settings-pointer-extension")
                    .debug_selector(|| "settings-pointer-extension".to_string())
                    .flex_1()
                    .h_full()
                    .pr_2()
                    .flex()
                    .items_center()
                    .justify_end()
                    .cursor_pointer()
                    .child(Self::settings_menu_chevron(open));
                let tail = self
                    .popup
                    .trigger(ChatPopup::Settings, tail, cx, |this, _, cx| {
                        this.popup.toggle(ChatPopup::Settings, cx);
                    });
                // One plate for the whole row, eased like every other hover.
                row.active(|style| style.bg(gpui::rgb(theme::bg_sidebar_pill())))
                    .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
                    .child(button)
                    .children(update_button)
                    .child(tail)
                    .into_any_element()
            } else {
                row.child(button).children(update_button).into_any_element()
            }
        } else {
            div()
                .w_full()
                .flex()
                .flex_col()
                .items_center()
                .children(update_button.map(|button| {
                    div()
                        .w_full()
                        .h(px(40.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(button)
                }))
                .child(button)
                .into_any_element()
        };
        let mut footer = div()
            .absolute()
            .bottom_0()
            .left_0()
            .w(if expanded {
                SIDEBAR_WIDTH
            } else {
                SIDEBAR_RAIL_WIDTH
            })
            .h(px(if stacked { 94. } else { 54. }))
            .px_2()
            .py(px(6.))
            .border_t_1()
            .border_color(gpui::rgb(theme::border_subtle()))
            .bg(gpui::rgb(theme::bg_sidebar()))
            .child(controls);
        if open {
            let usage_label = self.sidebar_plan.as_ref().map_or_else(
                || tr("chat-usage-unavailable-label"),
                |plan| {
                    let percent = ("percent", plan.percent_used.into());
                    let plan_name = (
                        "plan",
                        crate::ui::settings::presentation::plan_name(plan, &self.messages)
                            .to_string()
                            .into(),
                    );
                    let reset = (
                        "reset",
                        crate::ui::settings::presentation::reset_date(plan, &self.messages)
                            .to_string()
                            .into(),
                    );
                    match plan.extra_credits() {
                        Some(credits) => self.messages.get(
                            "chat-usage-label-credits",
                            [
                                percent,
                                plan_name,
                                reset,
                                ("credits", crate::billing::format_count(credits).into()),
                            ],
                        ),
                        None => self
                            .messages
                            .get("chat-usage-label", [percent, plan_name, reset]),
                    }
                },
            );
            let usage = div()
                .w_full()
                .py_2()
                .flex()
                .flex_col()
                .gap_2()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(icon("gauge", px(14.), theme::text_secondary()))
                        .child(
                            div()
                                .flex_1()
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .child(tr("chat-usage")),
                        )
                        .children(self.sidebar_plan.as_ref().map(|plan| {
                            div()
                                .text_xs()
                                .text_color(gpui::rgb(theme::text_secondary()))
                                .child(self.messages.get(
                                    "chat-usage-percent",
                                    [("percent", plan.percent_used.into())],
                                ))
                        }))
                        .child(icon("chevron-right", px(12.), theme::text_muted())),
                )
                .when_some(self.sidebar_plan.as_ref(), |usage, plan| {
                    usage
                        .child(
                            div()
                                .debug_selector(|| "settings-usage-meter".to_string())
                                .h(px(6.))
                                .w_full()
                                .rounded_full()
                                .bg(gpui::rgb(theme::border()))
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui::relative(
                                            (f32::from(plan.percent_used) / 100.).clamp(0., 1.),
                                        ))
                                        .rounded_full()
                                        // Nothing is wrong once credits cover the
                                        // used-up plan, so the bar goes quiet.
                                        .bg(gpui::rgb(if plan.on_extra_credits() {
                                            theme::text_faint()
                                        } else {
                                            theme::accent()
                                        })),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .gap_2()
                                .text_xs()
                                .text_color(gpui::rgb(theme::text_muted()))
                                .child(crate::ui::settings::presentation::plan_name(
                                    plan,
                                    &self.messages,
                                ))
                                .child(
                                    self.messages.get(
                                        "chat-usage-reset",
                                        [(
                                            "reset",
                                            crate::ui::settings::presentation::reset_date(
                                                plan,
                                                &self.messages,
                                            )
                                            .to_string()
                                            .into(),
                                        )],
                                    ),
                                ),
                        )
                        .children(
                            plan.extra_credits()
                                .map(|credits| self.render_plan_credits(plan, credits)),
                        )
                })
                .when(self.sidebar_plan.is_none(), |usage| {
                    usage.child(
                        div()
                            .debug_selector(|| "settings-usage-unavailable".to_string())
                            .text_xs()
                            .text_color(gpui::rgb(theme::text_muted()))
                            .child(tr("chat-usage-unavailable")),
                    )
                });
            let mut menu = Menu::new("settings-menu", SIDEBAR_WIDTH - px(16.))
                .label(tr("chat-settings"))
                .application_vim(self.application_vim_enabled);
            if let Some((title, detail, failed)) = self.update_notice() {
                let content = div()
                    .py_1()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    // As tall with one line as with two, so the menu does
                    // not change height while a retry checks.
                    .when(failed, |content| content.min_h(px(50.)))
                    .child(update_mark(failed))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(gpui::text!(title.clone())),
                            )
                            .children(detail.map(|detail| {
                                div()
                                    .text_xs()
                                    .text_color(gpui::rgb(theme::text_muted()))
                                    .child(gpui::text!(detail))
                            })),
                    )
                    .when(!failed, |content| {
                        content.child(icon("chevron-right", px(12.), theme::text_muted()))
                    });
                let header =
                    MenuItem::new("settings-menu-update", title, |this: &mut Self, _, cx| {
                        this.open_update(cx);
                    })
                    .content(content);
                // A failed update can be tried again from here; the row
                // itself still opens About for the full message.
                let header = if !failed {
                    header
                } else if self.update.state == crate::update::State::Checking {
                    header.trailing(spinner(
                        "settings-menu-update-checking",
                        px(14.),
                        theme::text_muted(),
                    ))
                } else {
                    header.trailing(
                        widgets::default_button("settings-menu-update-retry")
                            .debug_selector(|| "settings-menu-update-retry".to_string())
                            .text_xs()
                            .py_1()
                            .px_3()
                            .child(gpui::text!(tr("settings-settings-retry")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.update_retry = true;
                                cx.emit(crate::update::UpdateRequested(
                                    crate::update::UpdateAction::Check,
                                ));
                                cx.notify();
                            })),
                    )
                };
                menu = menu.item(header).separator();
            }
            let menu = menu
                .item(
                    MenuItem::new("settings-menu-usage", usage_label, |_: &mut Self, _, cx| {
                        cx.emit(OpenSettingsSection(Section::Usage));
                    })
                    .content(usage),
                )
                .separator()
                .item(
                    // Shows the label of the Settings section it opens.
                    MenuItem::new(
                        "settings-menu-account",
                        tr("settings-section-account"),
                        |_: &mut Self, _, cx| {
                            cx.emit(OpenSettingsSection(Section::Account));
                        },
                    )
                    .icon("shield-user"),
                )
                .item(
                    MenuItem::new(
                        "settings-menu-all",
                        tr("chat-all-settings"),
                        |this: &mut Self, window, cx| {
                            this.execute_command(ChatCommand::OpenSettings, window, cx);
                        },
                    )
                    .icon("settings"),
                )
                .item(
                    MenuItem::new(
                        "send-feedback",
                        tr("chat-feedback-send"),
                        |this: &mut Self, window, cx| {
                            this.open_feedback(window, cx);
                        },
                    )
                    .icon("message-square"),
                );
            footer = footer.child(self.popup.render(menu, Placement::AboveStart, window, cx));
        }
        footer
    }

    /// Keep unsaved-work feedback beside the composer that produced it.
    /// The desktop owns retries so the local store's lifecycle guards still apply.
    fn render_persistence_failure(&self, cx: &mut Context<Self>) -> Option<Div> {
        let failure = self.persistence_status.failure.as_ref()?;
        let remote = self.backend.remote_host().is_some();
        Some(
            div()
                .debug_selector(|| "chat-persistence-feedback".to_string())
                .w_full()
                .pt_2()
                .child(
                    widgets::banner(
                        widgets::Tone::Error,
                        div()
                            .flex()
                            .flex_col()
                            .gap_0p5()
                            .child(gpui::text!(
                                crate::ui::host_errors::persistence_text(failure).resolve()
                            ))
                            .when(remote, |message| {
                                message.child(
                                    div()
                                        .text_color(gpui::rgb(theme::text_muted()))
                                        .child(gpui::text!(tr("chat-retry-save-remote"))),
                                )
                            }),
                    )
                    .when(!remote, |panel| {
                        panel.child(
                            widgets::secondary_button("retry-local-store-persistence")
                                .flex_none()
                                .debug_selector(|| "retry-local-store-persistence".to_string())
                                .child(gpui::text!(tr("chat-retry-save")))
                                .on_click(cx.listener(|_this, _event, _window, cx| {
                                    cx.emit(crate::ui::store_gate::RetryStorePersistence);
                                })),
                        )
                    }),
                ),
        )
    }

    /// Tab moves among the rail and header buttons. Space presses the
    /// focused button on release, rather than typing into the composer.
    fn sidebar_button_key_down(
        event: &gpui::KeyDownEvent,
        window: &mut Window,
        cx: &mut gpui::App,
    ) {
        if event.keystroke.key == "space" {
            cx.stop_propagation();
        } else if event.keystroke.key == "tab"
            && event
                .keystroke
                .modifiers
                .is_subset_of(&gpui::Modifiers::shift())
        {
            if event.keystroke.modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            cx.stop_propagation();
        }
    }

    /// The collapsed sidebar: a slim rail in the sidebar's color whose
    /// Maple mark shows the sidebar again.
    fn render_sidebar_rail(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let mark_padding = (titlebar::SIDEBAR_ROW_HEIGHT - sidebar::WORDMARK_HEIGHT) / 2.;
        let rail = titlebar::drag_region(
            div()
                .id("sidebar-rail")
                .debug_selector(|| "sidebar-rail".to_string())
                .relative()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .bg(gpui::rgb(theme::bg_sidebar())),
        )
        .child(
            div()
                .id("show-sidebar")
                .debug_selector(|| "show-sidebar".to_string())
                .absolute()
                .left(sidebar::WORDMARK_LEFT - mark_padding)
                .top(titlebar::sidebar_row_top() - titlebar::TITLE_BAR_HEIGHT)
                .role(gpui::Role::Button)
                .aria_label(tr("chat-show-sidebar"))
                // The search field's place in the tab order, which the rail
                // holds while the sidebar is collapsed.
                .tab_index(2)
                .flex_none()
                .size(titlebar::SIDEBAR_ROW_HEIGHT)
                .overflow_hidden()
                .flex()
                .items_center()
                .pl(mark_padding)
                .rounded(theme::RADIUS_SM)
                .focus_visible(widgets::focus_ring)
                .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
                .hover(|style| style.cursor_pointer())
                .active(|style| style.bg(gpui::rgb(theme::bg_sidebar_row_selected())))
                // Inside a drag region: a press here is a click, not a drag.
                .on_mouse_down(gpui::MouseButton::Left, |_event, _window, cx| {
                    cx.stop_propagation();
                })
                .on_key_down(Self::sidebar_button_key_down)
                .tooltip_show_delay(widgets::ICON_TOOLTIP_DELAY)
                .tooltip(widgets::tooltip_for_action(
                    tr("chat-show-sidebar"),
                    &ToggleSidebar,
                ))
                .on_click(cx.listener(|this, _event, window, cx| {
                    this.execute_command(ChatCommand::ToggleSidebar, window, cx);
                }))
                .child(
                    crate::ui::icons::wordmark(sidebar::WORDMARK_HEIGHT, theme::text_sidebar())
                        .path("icons/maple-mark.svg")
                        .debug_selector(|| "sidebar-rail-mark".to_string()),
                ),
        );
        div()
            .id("sidebar-rail-column")
            .flex_none()
            .w(SIDEBAR_RAIL_WIDTH)
            .h_full()
            .flex()
            .flex_col()
            .child(titlebar::drag_region(
                div()
                    .id("sidebar-rail-titlebar")
                    .h(titlebar::TITLE_BAR_HEIGHT)
                    .flex_none()
                    .bg(gpui::rgb(theme::bg_sidebar())),
            ))
            .child(rail)
    }

    /// Hero layout for a task with no messages: display heading, composer,
    /// and privacy note centered in the pane (mirrors EmptyAgentState).
    /// Expanded, the composer fills the pane; while it eases there and
    /// back (`composer_resize`), the heading and the note fold away and
    /// fade with it so the column never jumps.
    fn render_empty_state(
        &mut self,
        composer_resize: Option<(f32, gpui::Pixels)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let expanded = self.composer_expanded;
        let fills = self.composer_fills();
        let hero = match composer_resize {
            Some((progress, _)) => 1. - progress,
            None if expanded => 0.,
            None => 1.,
        };
        let measured = self.composer_frame.get();
        // At rest a block records its height. On the way it is drawn at
        // `hero` of that height while its content keeps its full size, held
        // against the composer (the heading at the block's foot, the note at
        // its head) and fading, never clipped: text rides with the composer
        // instead of being cut by the folding box. The content keeps
        // recording its height, so a block first drawn mid-fold folds from
        // the next frame. Each block carries the spacing beside it as its
        // content's margin (padding would not fold), so nothing is left
        // behind.
        let fold =
            |content: Div, rest: Option<gpui::Pixels>, foot: bool, record: composer::Record| {
                let content = content
                    .relative()
                    .child(composer::measure(&self.composer_frame, record));
                if composer_resize.is_some() {
                    // Squared, so text nearing the pane's edge, where the
                    // pane clips it, is already faint.
                    let content = content.absolute().left_0().right_0().opacity(hero * hero);
                    div()
                        .relative()
                        .w_full()
                        .flex_none()
                        .h(rest.unwrap_or_default() * hero)
                        .child(if foot {
                            content.bottom_0()
                        } else {
                            content.top_0()
                        })
                } else {
                    content
                }
            };
        let title = (hero > 0.).then(|| {
            fold(
                div()
                    .w_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .child(empty_title(tr("chat-empty-title"))),
                measured.title,
                true,
                |frame, bounds, _| frame.title = Some(bounds.size.height),
            )
        });
        let privacy = (hero > 0.).then(|| {
            fold(
                div().w_full().flex().justify_center().child(
                    div()
                        .mt_6()
                        .flex()
                        .items_center()
                        .gap_1()
                        .text_xs()
                        .text_color(gpui::rgb(theme::text_muted()))
                        .child(icon("lock", px(12.), theme::text_muted()))
                        .child(tr("chat-empty-private")),
                ),
                measured.privacy,
                false,
                |frame, bounds, _| frame.privacy = Some(bounds.size.height),
            )
        });
        let body = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .items_center()
            .justify_center()
            .px_6()
            .when(fills, |pane| {
                pane.py(gpui::rems(composer::EMPTY_PANE_PADDING_REMS))
            })
            // The folding heading rides above its shrinking box; in a short
            // pane it would reach past the pane's top edge and draw faintly
            // over the title bar, so the pane clips while the composer moves.
            .when(composer_resize.is_some(), |pane| pane.overflow_hidden())
            // Expanded, the composer region takes the pane less its padding.
            .child(composer::measure(
                &self.composer_frame,
                |frame, bounds, window| {
                    frame.room = Some(
                        bounds.size.height
                            - window.rem_size() * composer::EMPTY_PANE_PADDING_REMS * 2.,
                    );
                },
            ))
            .child(
                div()
                    .w_full()
                    .max_w(CONTENT_WIDTH)
                    .px_2()
                    .flex()
                    .flex_col()
                    .items_center()
                    .when(fills, |column| column.h_full().min_h_0().justify_center())
                    .children(title)
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .map(|wrap| match composer_resize {
                                // Grows into the free space up to this
                                // frame's height.
                                Some((_, height)) => {
                                    wrap.flex_1().min_h_0().max_h(height).flex().flex_col()
                                }
                                None if expanded => wrap.flex_1().min_h_0().flex().flex_col(),
                                None => wrap,
                            })
                            .child(self.render_composer(window, cx))
                            .children(self.render_slash_palette(cx))
                            .child(composer::measure(
                                &self.composer_frame,
                                |frame, bounds, _| {
                                    frame.region = Some(bounds.size.height);
                                },
                            )),
                    )
                    .children(privacy)
                    .when_some(self.runtime_error.clone(), |column, error| {
                        column.child(widgets::banner(widgets::Tone::Error, error).mt_6())
                    })
                    .children(
                        self.render_persistence_failure(cx)
                            .map(|failure| failure.mt_6()),
                    )
                    .children(self.render_notice(cx).map(|notice| notice.mt_6())),
            );
        div()
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .min_w_0()
            .child(body)
    }

    /// Replace the plan and the completed count the card header shows.
    /// A finished plan from history shows no card.
    fn set_plan(&mut self, plan: Vec<PlanEntry>) {
        self.plan_done = plan
            .iter()
            .filter(|entry| entry.status == PlanStatus::Completed)
            .count();
        self.plan = plan;
        self.plan_hold = None;
    }

    /// Replace the plan from a live update. When the update finishes the
    /// plan on screen, the card keeps the final check for
    /// `PLAN_DONE_HOLD`, then goes; the finished list stays in the
    /// transcript.
    fn update_live_plan(&mut self, plan: Vec<PlanEntry>, cx: &mut Context<Self>) {
        let showing = self.plan_card_visible();
        // A repeat of the finished list keeps the running hold.
        let hold = self.plan_hold.take();
        self.set_plan(plan);
        if showing && plan_finished(&self.plan) {
            self.plan_hold = hold.or_else(|| {
                Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(PLAN_DONE_HOLD).await;
                    this.update(cx, |this, cx| {
                        this.plan_hold = None;
                        cx.notify();
                    })
                    .ok();
                }))
            });
        }
    }

    /// The pinned card shows an unfinished plan, and a finished one only
    /// while it holds its final check.
    fn plan_card_visible(&self) -> bool {
        !self.plan.is_empty() && (self.plan_done < self.plan.len() || self.plan_hold.is_some())
    }

    /// Replace the session's MCP servers and what the composer shows of
    /// them.
    fn set_session_mcp(&mut self, servers: Vec<AgentSessionMcpServer>) {
        self.session_mcp = servers;
        self.count_enabled_integrations();
    }

    /// The count of integrations that are on, and their names for the
    /// tooltip, worked out when they change rather than in render.
    fn count_enabled_integrations(&mut self) {
        let enabled = self.session_mcp.iter().filter(|server| server.enabled);
        self.mcp_enabled_count = enabled.clone().count();
        self.integrations_on_names = enabled
            .map(|server| server.display_name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
            .into();
    }

    /// Raise a desktop notification when enabled and the window is not
    /// focused. `tag` names the task, so a later alert about the same task
    /// replaces the earlier one instead of stacking.
    fn notify_desktop(
        &self,
        tag: &str,
        title: &str,
        generic_body: &str,
        details: impl FnOnce() -> String,
        cx: &gpui::App,
    ) {
        if !self.notify_enabled {
            log::info!("desktop notification skipped (disabled): {title}");
            return;
        }
        if self.window_active {
            log::info!("desktop notification skipped (window active): {title}");
            return;
        }
        log::info!("desktop notification sent: {title}");
        let tag = match self.backend.remote_host() {
            Some(host) => format!("remote-task:{host}:{tag}"),
            None => format!("task:{tag}"),
        };
        let body = notification_body(self.notify_details, generic_body, details);
        crate::notify::notify(cx, tag, title, &body, &[]);
    }

    /// Load the usage preview from the Maple billing API. Failures keep
    /// the previous value; without one, the menu shows usage as unavailable.
    fn refresh_sidebar_plan(&mut self, cx: &mut Context<Self>) {
        self.plan_requested_at = Some(std::time::Instant::now());
        self.plan_generation += 1;
        let generation = self.plan_generation;
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        self.call(
            async move { backend.plan_usage(&user_id).await },
            cx,
            move |this, result: Result<Option<crate::billing::PlanUsage>, String>, cx| {
                if this.plan_generation != generation {
                    return;
                }
                match result {
                    Ok(plan) => {
                        this.sidebar_plan = plan;
                        cx.notify();
                    }
                    Err(error) => {
                        log::warn!("plan usage unavailable: {error}");
                        // Let the next return ask again rather than wait out
                        // the interval on a failed read.
                        this.plan_requested_at =
                            std::time::Instant::now().checked_sub(PLAN_RETURN_REFRESH);
                    }
                }
            },
        );
    }

    /// Coming back to the chat is when credits bought in the browser or a
    /// plan changed in Settings would show up. Asks again once the first
    /// reading is in and the last one is older than [`PLAN_RETURN_REFRESH`].
    pub(crate) fn refresh_plan_on_return(&mut self, cx: &mut Context<Self>) {
        if self
            .plan_requested_at
            .is_some_and(|at| at.elapsed() >= PLAN_RETURN_REFRESH)
        {
            self.refresh_sidebar_plan(cx);
        }
    }

    /// The extra credits under the plan in the Settings menu: the balance,
    /// and whether tasks spend it now or once the allowance runs out.
    fn render_plan_credits(&self, plan: &crate::billing::PlanUsage, credits: i64) -> Div {
        let when = if plan.on_extra_credits() {
            tr("chat-usage-credits-in-use")
        } else {
            tr("chat-usage-credits-next")
        };
        div()
            .debug_selector(|| "settings-usage-credits".to_string())
            .mt_0p5()
            .pt_2p5()
            .border_t_1()
            .border_color(gpui::rgb(theme::border_subtle()))
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .child(
                        div()
                            .flex_none()
                            .size_5()
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .bg(gpui::rgb(theme::accent_container()))
                            .child(icon("coins", px(13.), theme::accent_ink())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(gpui::rgb(theme::text_primary()))
                            .child(tr("chat-usage-extra-credits")),
                    )
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(gpui::rgb(theme::text_heading()))
                            .child(self.messages.get(
                                "chat-usage-credits-left",
                                [("credits", crate::billing::format_count(credits).into())],
                            )),
                    ),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(when),
            )
    }
}

/// Section heading in the sidebar.
fn section_label(text: impl Into<SharedString>) -> Div {
    let text: SharedString = text.into();
    div()
        .text_sm()
        .text_color(gpui::rgb(theme::text_muted()))
        .child(text)
}
