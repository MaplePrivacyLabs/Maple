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

mod action_intents;
mod attachments;
mod cache;
mod changes;
mod commands;
mod composer;
mod composer_frame;
mod composer_policy;
#[cfg(test)]
mod composer_ui_tests;
pub(crate) mod computers;
use computers::{Computer, Destination, Navigate, NavigationChanged};
mod dialogs;
mod drafts;
mod effort;
mod fast_mode;
mod holiday;
pub(crate) use holiday::HolidayResponse;
mod feedback;
mod navigation;
mod paging;
#[cfg(test)]
mod permission_ui_tests;
mod project_folder;
mod queue;
mod recovery;
mod sending;
mod settings_state;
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
/// The Settings button's bar along the sidebar's foot.
const SIDEBAR_FOOTER_HEIGHT: gpui::Pixels = px(54.);
/// The footer while the collapsed rail stacks an update button over
/// Settings.
const SIDEBAR_FOOTER_STACKED_HEIGHT: gpui::Pixels = px(94.);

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
/// Refresh the model list on window return unless it was refreshed recently.
const MODEL_RETURN_REFRESH: std::time::Duration = std::time::Duration::from_secs(5 * 60);
/// Refresh the model list when opening the model picker unless it was
/// refreshed within this cooldown.
const MODEL_OPEN_REFRESH: std::time::Duration = std::time::Duration::from_secs(60);

const COMPOSER_PLACEHOLDER: &str = "chat-composer-placeholder";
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
    /// Ids of the rows a rewind may start from, as of the last timeline
    /// change: user messages with a saved identity, at or below the last
    /// compaction notice.
    rewind_rows: &'a HashSet<String>,
    /// Whether the task could be rewound at all right now, independent of
    /// the row.
    rewind_available: bool,
}

/// Text-to-speech progress for one message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpeechState {
    pub item_id: String,
    /// False while the first chunk is still being synthesized.
    pub playing: bool,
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
    /// `+`'s attach popover.
    Attach,
    /// The model chip's panel: the models a task can use, and under them
    /// the selected model's effort slider. `/model` opens it too.
    Model,
    Integrations,
    /// The composer chip's permission modes.
    Mode,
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
    queue_edit_restore: Option<action_intents::QueueEditRestore>,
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
    pending_navigation: Option<(u64, Destination)>,
    sessions: Vec<AgentSessionSummary>,
    selected_session: Option<String>,
    timeline: Vec<AgentTimelineItem>,
    /// View-only semantic failures; raw timeline and receipt payloads remain untouched.
    local_error_text: HashMap<String, UiText>,
    pages: paging::TranscriptPages,
    /// Active run per session id, kept across selection changes.
    active_runs: HashMap<String, String>,
    /// Sessions currently compacting (manual `/compact` or mid-run auto-compaction).
    compacting_sessions: HashSet<String>,
    /// Uniform client-side versioned settings reducer (Strict CAS + conditional retirement).
    settings_store: settings_state::SettingsStore,
    /// Application-level connection and bootstrap recovery supervisor.
    recovery: recovery::RecoverySupervisor,
    /// Plain composer view-local animation, sizing, and dictation state.
    composer_view: composer::ComposerViewState,
    /// Whether a paired remote host advertises `task_settings_v1` (always `Some(true)` locally).
    remote_task_settings_supported: Option<bool>,
    /// Whether the selected computer advertises `task_rewind_v1`, cached
    /// per connection. `None` until the probe answers; a failed probe
    /// keeps the previous answer, so a stale `Some(false)` clears on the
    /// next successful probe.
    remote_task_rewind_supported: Option<bool>,
    /// The task whose rewind is in flight, if any. Blocks a second rewind
    /// and the composer's submit while it is set.
    rewind_in_flight: Option<String>,
    /// Rows a rewind may start from, as of the last timeline change:
    /// user messages with a saved identity at or below the last
    /// compaction notice. Rebuilt when the timeline changes.
    rewindable_rows: HashSet<String>,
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
    /// Save clicks in order, coalescing changes that have not started yet.
    project_mcp_saves: std::collections::VecDeque<ProjectMcpSave>,
    project_mcp_save_pending: bool,
    /// An ask_user question waiting for the user's text answer.
    /// Questions waiting for the user, oldest first. The model can issue
    /// several ask_user calls in one turn; every card must be answerable.
    pending_questions: Vec<PendingQuestion>,
    /// Lazily created answer input for the question card.
    pending_question_input: Option<Entity<TextInput>>,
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
    /// Public billing model prices for computing live Fast-mode cost multipliers.
    usage_prices: Option<crate::billing::UsagePrices>,
    usage_prices_loading: bool,
    /// Precomputed Fast-mode composer toggle state; rebuilt when selection,
    /// catalog, prices, or locale change so render never scans or formats.
    fast_mode_ui: Option<fast_mode::FastModePresentation>,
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
    invitation: holiday::Invitation,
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
    locale: unic_langid::LanguageIdentifier,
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
    models_generation: u64,
    models_refreshed_at: Option<std::time::Instant>,
    /// The controls were held back on the last frame; the next frame that
    /// shows them fades them in.
    controls_held: bool,
    /// When the held-back controls were revealed, and a counter that gives
    /// each reveal its own animation.
    controls_revealed: Option<(std::time::Instant, u32)>,
    /// MCP servers with their enabled state for the selected task.
    session_mcp: Vec<AgentSessionMcpServer>,
    /// Count of enabled servers in `session_mcp`, for the composer chip.
    mcp_enabled_count: usize,
    /// Comma-separated enabled integration names for the strip tooltip.
    integrations_on_names: SharedString,
    /// True when the new-task draft's integrations list failed to load.
    draft_mcp_failed: bool,
    /// Composer fills the pane (fullscreen editing).
    composer_expanded: bool,
    /// How far the composer is from the height of its text (0) toward
    /// expanded (1) while it eases between them; `None` at rest.
    composer_resize: Option<motion::Tween>,
    /// Heights that transition eases between, measured last frame.
    composer_frame: std::rc::Rc<std::cell::Cell<self::composer::ComposerFrame>>,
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
    /// Tasks whose pinned subagents card is expanded to show each agent row.
    /// Starts collapsed so the card stack stays compact until opened.
    subagents_expanded: HashSet<String>,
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
    /// The notice the user opened to read in full. Keyed by the notice,
    /// so a different one arrives folded; an open one is not dismissed.
    notice_expanded: Option<UiText>,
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
    /// The exact reasoning snapshot and finality of each thinking request.
    thinking_inflight: HashMap<u64, summaries::ThinkingSummaryInflight>,
    next_summary_token: u64,
    /// Tool rows the host could not summarize from their input; each is
    /// summarized from its output once it completes.
    output_summaries: HashSet<String>,
    /// Thinking rows whose single early summary was attempted. There are
    /// deliberately no intermediate refresh requests.
    streaming_thinking_requests: HashSet<String>,
    /// Entries in `tool_summaries` that are still memory-only early labels.
    provisional_summaries: HashSet<String>,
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
/// How long a task may take to open before the header shows a spinner;
/// a faster open never flashes one.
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
        if !(self
            .recovery
            .shows_reconnect_spinner(self.runtime_error.is_some())
            || (self.host_recovery.unavailable
                && !self.host_recovery.ended
                && self.runtime_error.is_none()))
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
                self.sessions = self.sidebar.read(cx).navigation_sessions();
                self.select_session(&id, cx);
            }
            SidebarEvent::SessionChanged(session) => {
                self.upsert_session(session, cx);
                cx.notify();
            }
            SidebarEvent::SetState { session_id, state } => {
                self.sessions = self.sidebar.read(cx).navigation_sessions();
                self.set_session_state(&session_id, state, cx)
            }
            SidebarEvent::DeleteTask(id) => {
                self.sessions = self.sidebar.read(cx).navigation_sessions();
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
        self.composer_view.draft_generation = self.composer_view.draft_generation.wrapping_add(1);
        if has_text != self.composer_has_text || entries_changed {
            self.composer_has_text = has_text;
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
        let peer_seed = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            backend.remote_host().hash(&mut hasher);
            user_id.hash(&mut hasher);
            hasher.finish()
        };
        let remote_task_settings_supported = backend.remote_host().is_none().then_some(true);
        let remote_task_rewind_supported = backend.remote_host().is_none().then_some(true);
        Self {
            backend,
            user_id,
            sidebar,
            computers: Arc::new(Vec::new()),
            navigation_ready: false,
            navigation_only: false,
            visible: true,
            pending_navigation: None,
            sessions: Vec::new(),
            selected_session: None,
            timeline: Vec::new(),
            local_error_text: HashMap::new(),
            pages: paging::TranscriptPages::default(),
            active_runs: HashMap::new(),
            compacting_sessions: HashSet::new(),
            settings_store: settings_state::SettingsStore::new(),
            recovery: recovery::RecoverySupervisor::new(std::time::Instant::now(), peer_seed),
            composer_view: composer::ComposerViewState::default(),
            remote_task_settings_supported,
            remote_task_rewind_supported,
            rewind_in_flight: None,
            rewindable_rows: HashSet::new(),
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
            project_mcp_saves: std::collections::VecDeque::new(),
            project_mcp_save_pending: false,
            pending_questions: Vec::new(),
            pending_question_input: None,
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
            slash_entries: Vec::new(),
            models: Vec::new(),
            selected_model: None,
            default_model: None,
            thinking: None,
            thinking_cache: thinking::ThinkingCache::default(),
            thinking_catalog: None,
            usage_prices: None,
            usage_prices_loading: false,
            fast_mode_ui: None,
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
            invitation: holiday::Invitation::read(&settings),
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
            models_generation: 0,
            models_refreshed_at: None,
            controls_held: false,
            controls_revealed: None,
            session_mcp: Vec::new(),
            mcp_enabled_count: 0,
            integrations_on_names: SharedString::default(),
            draft_mcp_failed: false,
            composer_expanded: false,
            composer_resize: None,
            composer_frame: std::rc::Rc::default(),
            permission_mode: settings.new_task_permission_mode.unwrap_or_default(),
            new_task_permission_mode: settings.new_task_permission_mode.unwrap_or_default(),
            markdown_cache: MarkdownCache::default(),
            notice_dismiss_pending: std::cell::Cell::new(false),
            notice_expanded: None,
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
            thinking_inflight: HashMap::new(),
            next_summary_token: 0,
            output_summaries: HashSet::new(),
            streaming_thinking_requests: HashSet::new(),
            provisional_summaries: HashSet::new(),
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
            subagents_expanded: HashSet::new(),
            subagents: Vec::new(),
            subagent_tick_pending: std::cell::Cell::new(false),
            runtime_running_seen: false,
            subagent_epoch: 0,
            audio: Arc::new(crate::audio::AudioEngine::new()),
            audio_caps: maple_agent::agent::AudioCapabilities::default(),
            recording: false,
            recording_starting: false,
            transcribing: false,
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
        self.refresh_remote_rewind_support(cx);
        let backend = self.backend.clone();
        let user = self.user_id.clone();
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
            |this, result, cx| {
                match result {
                    Ok(boot) => {
                        this.persistence_status = boot.persistence_status.clone();
                        this.observe_remote_capability_from_incarnation(
                            boot.store_incarnation.as_deref(),
                        );
                        this.observe_incarnation_and_settings(
                            boot.store_incarnation.as_deref(),
                            None,
                            cx,
                        );
                        this.active_runs = boot.runtime_status.active_runs;
                        this.reconcile_compacting_sessions(
                            &boot.runtime_status.compacting_sessions,
                        );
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
    fn apply_bootstrap(
        &mut self,
        boot: crate::backend::LocalBootstrap,
        summaries: HashMap<String, String>,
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
        self.sessions = boot.sessions;
        self.sync_sidebar(cx);
        if let Some(detail) = boot
            .latest
            .filter(|_| self.selected_session.is_none() && !self.draft)
        {
            let summaries = summaries
                .into_iter()
                .map(|(id, summary)| (id, SharedString::from(summary)))
                .collect();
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

    /// The root changed: update the project chip, then read its branch
    /// and watch its git dir.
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
                ChatPopup::Model => {
                    self.reset_effort_input();
                    self.refresh_models_if_stale(MODEL_OPEN_REFRESH, cx);
                }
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
        self.models_refreshed_at = Some(std::time::Instant::now());
        self.models_generation += 1;
        let generation = self.models_generation;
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
                if this.models_generation != generation {
                    return;
                }
                this.models_loading = false;
                if let Ok((mut models, saved, catalog)) = result {
                    if let Some(catalog) = &catalog {
                        this.model_labels = maple_agent::agent::catalog_model_labels(catalog);
                        let mut sections = composer::ModelSections::from_catalog(catalog);
                        sections.retain_fast_bases_from(&this.model_sections);
                        this.model_sections = sections;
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
                    let offered = |model: &String| models.is_empty() || models.contains(model);
                    let fallback_for = |model: String| -> Option<String> {
                        if offered(&model) {
                            return Some(model);
                        }
                        this.model_sections
                            .resolve_unavailable_fast_base(&model, &models)
                            .map(str::to_string)
                    };
                    if this
                        .default_model
                        .as_ref()
                        .is_none_or(|model| !offered(model))
                    {
                        // Env override wins, then the user's last pick while
                        // it is still offered (or its base model if a fast
                        // tier is no longer available), then the host's default.
                        this.default_model = env_model
                            .or_else(|| saved.and_then(&fallback_for))
                            .or_else(|| this.default_model.clone().and_then(&fallback_for))
                            .or_else(|| models.first().cloned());
                    }
                    if this.selected_model.is_none() {
                        this.selected_model = this.default_model.clone();
                    } else if let Some(current) = this.selected_model.clone()
                        && !offered(&current)
                    {
                        if let Some(base) = this
                            .model_sections
                            .resolve_unavailable_fast_base(&current, &models)
                            .map(str::to_string)
                        {
                            this.selected_model = Some(base);
                        } else if this.selected_session.is_none()
                            && this.default_model.as_ref() != Some(&current)
                        {
                            this.selected_model = this.default_model.clone();
                        }
                    }
                    this.models = models;
                    if catalog.is_some() {
                        this.thinking_catalog = catalog;
                    }
                    this.refresh_fast_mode_ui();
                    this.refresh_usage_prices_if_needed(cx);
                    this.refresh_model_catalog(cx);
                    this.refresh_thinking(cx);
                    this.read_new_task_thinking(cx);
                } else {
                    this.models_refreshed_at = None;
                }
                cx.notify();
            },
        );
    }

    /// Refresh the model list if it has not been refreshed within `max_age`
    /// (or has not loaded yet).
    pub(super) fn refresh_models_if_stale(
        &mut self,
        max_age: std::time::Duration,
        cx: &mut Context<Self>,
    ) {
        if self.booting {
            return;
        }
        if self.models.is_empty() {
            if !self.models_loading {
                self.refresh_models(cx);
            }
            return;
        }
        if self
            .models_refreshed_at
            .is_none_or(|at| at.elapsed() >= max_age)
        {
            self.refresh_models(cx);
        }
    }

    pub(crate) fn refresh_models_on_return(&mut self, cx: &mut Context<Self>) {
        self.refresh_models_if_stale(MODEL_RETURN_REFRESH, cx);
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
        self.sessions = sessions;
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
        let trigger = if action.steer() {
            composer_policy::SubmitTrigger::SteerShortcut
        } else {
            composer_policy::SubmitTrigger::Enter
        };
        self.send_text_with_trigger(text, trigger, cx);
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
                        cx,
                    );
                }
                Err(message) => this.fail_new_session(message.into(), cx),
            },
        );
    }

    /// A create does not select the connection's transcript subscription. Wait
    /// for that acknowledgement and the task's actual integration state
    /// before any first send can emit message rows.
    fn subscribe_new_session(
        &mut self,
        session: AgentSessionSummary,
        selection_generation: u64,
        subscription_intent: u64,
        cx: &mut Context<Self>,
    ) {
        if self.selection_generation != selection_generation {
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
                    this.settle_new_session(session, task_mcp, selection_generation, cx);
                }
                Err(message) => {
                    this.fail_new_session_setup(session, message.into(), selection_generation, cx)
                }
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
    /// meant to run without a server never runs with it.
    fn settle_new_session(
        &mut self,
        session: AgentSessionSummary,
        task_mcp: Vec<AgentSessionMcpServer>,
        selection_generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.selection_generation != selection_generation {
            // The user left; the draft's chips no longer describe this task.
            self.finish_new_session(session, selection_generation, cx);
            return;
        }
        let changes = self.new_session_changes(&session, &task_mcp);
        if changes.is_empty() {
            self.finish_new_session(session, selection_generation, cx);
            return;
        }
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let fallback = session.clone();
        let known_incarnation = self.settings_store.current_incarnation().map(str::to_owned);
        self.call_semantic(
            async move {
                let mut session = session;
                let mut task_mcp = task_mcp;
                let mut observed_snapshot: Option<maple_agent::agent::TaskSettingsSnapshot> = None;
                if let Some(mode) = changes.mode {
                    let incarnation = match known_incarnation {
                        Some(incarnation) => incarnation,
                        None => {
                            let boot = match backend
                                .call_presented::<crate::backend::NavigationBootstrap>(
                                    "navigation_bootstrap",
                                    (&user_id,),
                                )
                                .await
                            {
                                Ok(boot) => boot,
                                Err(err) => return Ok(Err((UiFailure::from(err), None))),
                            };
                            let Some(incarnation) = boot.store_incarnation else {
                                return Ok(Err((
                                    UiFailure::from(crate::backend::HostFailure::new(
                                        "remote-task-settings-unsupported",
                                        "Update Maple on the remote computer to change task settings or send messages.",
                                    )),
                                    None,
                                )));
                            };
                            incarnation
                        }
                    };
                    let base_revision = session.config_revision.unwrap_or(0);
                    let request = maple_agent::agent::AgentUpdateTaskSettingsRequest {
                        session_id: session.id.clone(),
                        expected_incarnation: incarnation.clone(),
                        base_revision,
                        operation_id: Some(format!("new-task-{}", uuid::Uuid::new_v4())),
                        patch: maple_agent::agent::TaskSettingsPatch::permission_mode(mode),
                    };
                    let outcome = match backend
                        .update_task_settings_presented(&user_id, request)
                        .await
                    {
                        Ok(outcome) => outcome,
                        Err(err) => {
                            let failure = UiFailure::from(err);
                            let uncertain = !Self::is_definite_settings_refusal(failure.host_code());
                            let fallback = failure
                                .raw_message()
                                .map(|raw| format!("Could not change the mode: {raw}"));
                            return Ok(Err((
                                failure.with_context("chat-mode-change-error", vec![], fallback),
                                uncertain.then_some((incarnation, base_revision, mode)),
                            )));
                        }
                    };
                    match outcome {
                        maple_agent::agent::AgentUpdateTaskSettingsResult::Applied {
                            snapshot,
                            session: updated,
                        } => {
                            session = updated;
                            observed_snapshot = Some(snapshot);
                        }
                        maple_agent::agent::AgentUpdateTaskSettingsResult::Conflict {
                            current,
                            ..
                        } => {
                            return Ok(Err((
                                UiFailure::Local(
                                    "chat-mode-changed-elsewhere",
                                    "This task changed on another computer before the first send.",
                                )
                                .with_context(
                                    "chat-mode-changed-elsewhere",
                                    vec![(
                                        "mode",
                                        tr(composer::mode_label(current.settings.permission_mode))
                                            .to_string(),
                                    )],
                                    None,
                                ),
                                None,
                            )));
                        }
                    }
                }
                for change in &changes.mcp {
                    task_mcp = match backend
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
                    {
                        Ok(mcp) => mcp,
                        Err(err) => {
                            let message = UiFailure::from(err);
                            let fallback = message
                                .raw_message()
                                .map(|raw| format!("Could not change {}: {raw}", change.name));
                            return Ok(Err((
                                message.with_context(
                                    "chat-integration-change-error",
                                    vec![("name", change.name.clone())],
                                    fallback,
                                ),
                                None,
                            )));
                        }
                    };
                }
                Ok::<_, UiFailure>(Ok((session, task_mcp, observed_snapshot)))
            },
            cx,
            move |this, result, cx| match result {
                Ok(Ok((session, task_mcp, snapshot))) => {
                    if let Some(snapshot) = snapshot {
                        let effects = this.settings_store.observe_snapshot(&session.id, snapshot);
                        this.execute_settings_effects(effects, cx);
                    } else {
                        this.observe_session_settings(&session, cx);
                    }
                    this.settle_new_session(session, task_mcp, selection_generation, cx);
                }
                Ok(Err((message, uncertain))) => {
                    if matches!(
                        message.host_code(),
                        Some("remote-update-required" | "remote-task-settings-unsupported")
                    ) {
                        this.remote_task_settings_supported = Some(false);
                    }
                    if let Some((incarnation, base_rev, lost_mode)) = uncertain {
                        let base = maple_agent::agent::TaskSettingsSnapshot {
                            incarnation,
                            revision: base_rev,
                            settings: maple_agent::agent::TaskSettingsValues {
                                permission_mode: fallback.permission_mode,
                            },
                        };
                        let effects = this.settings_store.register_uncertain_write(
                            &fallback.id,
                            base,
                            lost_mode,
                            motion::now(),
                            !this.is_host_unavailable(),
                        );
                        this.execute_settings_effects(effects, cx);
                    }
                    this.fail_new_session_setup(fallback, message.into(), selection_generation, cx)
                }
                Err(message) => {
                    if let Some(mode) = changes.mode
                        && let Some(incarnation) =
                            this.settings_store.current_incarnation().map(str::to_owned)
                    {
                        let base = maple_agent::agent::TaskSettingsSnapshot {
                            incarnation,
                            revision: fallback.config_revision.unwrap_or(0),
                            settings: maple_agent::agent::TaskSettingsValues {
                                permission_mode: fallback.permission_mode,
                            },
                        };
                        let effects = this.settings_store.register_uncertain_write(
                            &fallback.id,
                            base,
                            mode,
                            motion::now(),
                            !this.is_host_unavailable(),
                        );
                        this.execute_settings_effects(effects, cx);
                    }
                    this.fail_new_session_setup(fallback, message.into(), selection_generation, cx)
                }
            },
        );
    }

    /// The create failed: nothing exists, so the draft stays as it was,
    /// with the message still in the composer (or, if the user left the
    /// draft meanwhile, in the history).
    fn fail_new_session(&mut self, message: UiText, cx: &mut Context<Self>) {
        self.session_setup_pending = false;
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
    /// error, for the user to fix the setting and send again.
    fn fail_new_session_setup(
        &mut self,
        session: AgentSessionSummary,
        message: UiText,
        selection_generation: u64,
        cx: &mut Context<Self>,
    ) {
        if self.selection_generation != selection_generation {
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
        if self.selection_generation != selection_generation {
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
        self.set_active_session(session, Vec::new(), HashMap::new(), cx);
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
                this.observe_remote_capability_from_incarnation(
                    detail.store_incarnation.as_deref(),
                );
                this.observe_incarnation_and_settings(
                    detail.store_incarnation.as_deref(),
                    Some(&detail.session),
                    cx,
                );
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
                    LoadMode::Reload | LoadMode::Recover => {
                        this.merge_stored_summaries(summaries);
                        this.replace_timeline(detail.timeline);
                        this.warm_markdown(cx);
                        this.load_attachment_images(cx);
                        this.summarize_loaded_tools(cx);
                        cx.notify();
                    }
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
        self.rebuild_turns();
        self.refresh_rewindable_rows();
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
        self.invitation = holiday::Invitation::read(settings);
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

    fn compact_now(&mut self, cx: &mut Context<Self>) {
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let compacted = session_id.clone();
        self.compacting_sessions.insert(session_id.clone());
        self.notice = Some(UiText::key("chat-compacting"));
        cx.notify();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<()>("compact_session", (&user_id, &session_id))
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                this.compacting_sessions.remove(&compacted);
                match result {
                    Ok(()) => {
                        this.notice = Some(UiText::key("chat-compacted"));
                        // Reload the task that was compacted, not whatever is
                        // selected by the time the call returns.
                        if this.is_selected(&compacted) {
                            this.reload_timeline(&compacted, cx);
                        }
                        cx.notify();
                    }
                    Err(message) => {
                        this.notice = match message.host_code() {
                            Some("nothing-to-compact" | "already-compacting") => {
                                Some(message.into())
                            }
                            _ => Some(UiText::context(
                                "chat-compaction-failed",
                                "message",
                                message.into(),
                            )),
                        };
                        cx.notify();
                    }
                }
            },
        );
    }

    /// Open the rewind confirmation for the prompt at `row_id`, if the
    /// row and the task are still rewindable right now.
    fn request_rewind_for_row(&mut self, row_id: &str, cx: &mut Context<Self>) {
        if self.rewind_in_flight.is_some() || self.confirm.is_some() {
            return;
        }
        let Some(session_id) = self.selected_session.clone() else {
            return;
        };
        if !self.rewind_available() {
            return;
        }
        let Some(item) = self.timeline.iter().find(|item| item.id == row_id) else {
            return;
        };
        if !self.rewindable_rows.contains(&item.id) {
            return;
        }
        let Some(persisted) = item.persisted.clone() else {
            return;
        };
        let has_attachments = transcript::attachment_metadata(item).next().is_some();
        let has_draft = self
            .composer
            .as_ref()
            .is_some_and(|composer| !composer.read(cx).text_ref().trim().is_empty());
        self.open_confirm(
            dialogs::ConfirmDialog::Rewind {
                task: session_id,
                rows_epoch: persisted.rows_epoch,
                row_seq: persisted.row_seq,
                has_attachments,
                has_draft,
            },
            cx,
        );
    }

    /// Start the rewind the user confirmed. The host is the authority on
    /// whether the row still points where this dialog saw it; a refusal
    /// comes back coded.
    fn begin_rewind(
        &mut self,
        task: String,
        rows_epoch: i64,
        row_seq: i64,
        cx: &mut Context<Self>,
    ) {
        if self.rewind_in_flight.is_some() {
            return;
        }
        self.rewind_in_flight = Some(task.clone());
        cx.notify();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let rewound_task = task.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<maple_agent::agent::AgentRewound>(
                        "rewind_session",
                        (&user_id, &task, rows_epoch, row_seq),
                    )
                    .await
                    .map_err(crate::ui::task::Failure::from)
            },
            cx,
            move |this, result, cx| {
                this.rewind_in_flight = None;
                match result {
                    Ok(reply) => this.finish_rewind(&rewound_task, reply.text, cx),
                    Err(failure) => {
                        let code = failure.host_code().map(str::to_owned);
                        match code.as_deref() {
                            Some("rewind-target-changed") if this.is_selected(&rewound_task) => {
                                this.reload_timeline(&rewound_task, cx);
                            }
                            Some("remote-rewind-unsupported") => {
                                this.remote_task_rewind_supported = Some(false);
                            }
                            _ => {}
                        }
                        this.notice = Some(failure.into());
                        cx.notify();
                    }
                }
            },
        );
    }

    /// The host rewound the task: put the prompt's text back where the
    /// user can edit it, and reload the transcript. The cut transcript and
    /// the restored composer are the feedback, so no notice is set. If
    /// the user switched tasks while the rewind ran, the text waits as
    /// that task's draft.
    fn finish_rewind(&mut self, task: &str, text: String, cx: &mut Context<Self>) {
        let draft_target = crate::settings::ComposerDraftTarget::Session {
            id: task.to_string(),
        };
        if self.is_selected(task) {
            if let Some(composer) = self.composer.clone() {
                composer.update(cx, |input, cx| input.set_text(&text, cx));
            }
            self.reload_timeline(task, cx);
        }
        // The composer's observer saves the draft too, but don't depend on
        // when it flushes; the rewound prompt is the draft now.
        self.set_composer_draft(draft_target, &text, true);
        cx.notify();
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
        self.subagent_epoch += 1;
        self.subagents.clear();
        self.tool_summaries.clear();
        self.streaming_thinking_requests.clear();
        self.provisional_summaries.clear();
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
        self.thinking_inflight.clear();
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
        session: AgentSessionSummary,
        timeline: Vec<AgentTimelineItem>,
        stored_summaries: HashMap<String, SharedString>,
        cx: &mut Context<Self>,
    ) {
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
            // Same task, fresh snapshot (for example after reconnect): keep
            // any active queue edit intact for reconciliation against the
            // refreshed queue items instead of discarding the user's edit.
            self.reset_transcript_view(cx);
        }
        self.merge_stored_summaries(stored_summaries);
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
        self.observe_session_settings(&session, cx);
        self.sync_displayed_permission_mode();
        self.apply_session_model(&session, cx);
        self.replace_timeline(timeline);
        self.load_attachment_images(cx);
        self.refresh_subagents(cx);
        self.summarize_loaded_tools(cx);
        // Questions stay queued per session; the card for this session
        // starts on its first step with nothing picked.
        self.reset_question_card(cx);
        self.refresh_session_mcp(cx);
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
        let generation = self.draft_mcp_generation;
        let selection_generation = self.selection_generation;
        self.draft_mcp_failed = false;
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
                        this.draft_mcp_failed = false;
                        this.set_draft_mcp_defaults(rows);
                        if this.first_send_waiting_for_mcp {
                            this.first_send_waiting_for_mcp = false;
                            if let Some(action) = this.pending_first_send.take() {
                                this.create_for_first_send(action, cx);
                            }
                        }
                    }
                    Err(message) if this.first_send_waiting_for_mcp => {
                        this.draft_mcp_failed = true;
                        this.fail_new_session(
                            UiText::context(
                                "chat-project-integrations-load-failed",
                                "error",
                                message.into(),
                            ),
                            cx,
                        );
                    }
                    Err(message) => {
                        this.draft_mcp_failed = true;
                        log::debug!("mcp list failed: {message}");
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
            self.mcp_enabled_count = self
                .session_mcp
                .iter()
                .filter(|server| server.enabled)
                .count();
            self.refresh_integrations_on_names();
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

    /// Persist the mode for the selected task through [`settings_state::SettingsStore`]
    /// using uniform Strict CAS (`update_task_settings`) and conditional revision
    /// retirement (`resolve_task_settings_change`). On the draft it updates
    /// screen state and the new-task preference.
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
        let connected = !self.is_host_unavailable();
        let supported = self.remote_supports_task_settings();
        let effects = self.settings_store.pick_permission_mode(
            &session_id,
            mode,
            motion::now(),
            connected,
            supported,
        );
        self.sync_displayed_permission_mode();
        self.execute_settings_effects(effects, cx);
        self.schedule_mode_spinner_if_needed(&session_id, cx);
        cx.notify();
    }

    pub(super) fn remote_supports_task_settings(&self) -> bool {
        self.backend.remote_host().is_none() || self.remote_task_settings_supported != Some(false)
    }

    /// Whether the selected computer can rewind tasks. The local host
    /// always can; a paired computer must have advertised `task_rewind_v1`
    /// on a probe that got an answer. An unanswered probe proves nothing,
    /// so the button stays hidden until then.
    pub(super) fn remote_supports_task_rewind(&self) -> bool {
        self.backend.remote_host().is_none() || self.remote_task_rewind_supported == Some(true)
    }

    /// Ask the paired host whether it can rewind. A probe that fails
    /// proves nothing, so it leaves the cached answer alone and the button
    /// stays hidden; the failure is not remembered, so the next refresh
    /// asks again.
    fn refresh_remote_rewind_support(&self, cx: &mut Context<Self>) {
        if self.backend.remote_host().is_none() {
            return;
        }
        let backend = self.backend.clone();
        self.call_semantic(
            async move {
                Ok::<_, crate::ui::task::Failure>(backend.remote_supports_task_rewind().await)
            },
            cx,
            |this, result, cx| {
                if let Ok(Some(supported)) = result {
                    this.remote_task_rewind_supported = Some(supported);
                    cx.notify();
                }
            },
        );
    }

    /// Whether the selected task could rewind right now, before the
    /// per-row checks. Every way any task can be busy counts: a rewind of
    /// any task hides the button everywhere until it settles, the same
    /// rule the click handler applies.
    fn rewind_available(&self) -> bool {
        let Some(session_id) = self.selected_session.as_deref() else {
            return false;
        };
        if !self.remote_supports_task_rewind() {
            return false;
        }
        let acp = self
            .sessions
            .iter()
            .any(|session| session.id == session_id && session.acp);
        if acp
            || self.active_runs.contains_key(session_id)
            || self.compacting_sessions.contains(session_id)
            || self.send_pending()
            || self.current_question().is_some()
            || self.loading_session.is_some()
            || self.reload_pending
            || self.selected_mode_change_pending()
            || self.queue_edit.is_some()
        {
            return false;
        }
        self.rewind_in_flight.is_none()
    }

    /// Rebuild the saved set of rows a rewind may start from: user
    /// messages with a saved identity, at or below the last compaction
    /// notice. Runs when the timeline changes, not per render.
    fn refresh_rewindable_rows(&mut self) {
        let mut last_compaction = None;
        for (index, item) in self.timeline.iter().enumerate() {
            if item
                .label
                .as_ref()
                .is_some_and(|label| label.kind == "compacted")
            {
                last_compaction = Some(index);
            }
        }
        self.rewindable_rows = self
            .timeline
            .iter()
            .enumerate()
            .filter(|(index, item)| {
                item.item_type == "message"
                    && item.role.as_deref() == Some("user")
                    && item.persisted.is_some()
                    && last_compaction.is_none_or(|cut| *index > cut)
            })
            .map(|(_, item)| item.id.clone())
            .collect();
    }

    fn observe_remote_capability_from_incarnation(&mut self, incarnation: Option<&str>) {
        if self.backend.remote_host().is_some() {
            self.remote_task_settings_supported = Some(incarnation.is_some());
        }
    }

    fn permission_chip_view(&self) -> settings_state::PermissionChipView {
        self.settings_store.chip_view(
            self.selected_session.as_deref(),
            self.permission_mode,
            motion::now(),
            self.remote_supports_task_settings(),
        )
    }

    pub(super) fn selected_mode_change_pending(&self) -> bool {
        self.selected_session
            .as_deref()
            .is_some_and(|id| self.settings_store.is_pending(id))
    }

    pub(super) fn compacting(&self) -> bool {
        self.selected_session
            .as_deref()
            .is_some_and(|id| self.compacting_sessions.contains(id))
    }

    fn reconcile_compacting_sessions(
        &mut self,
        sessions: &[maple_agent::agent::AgentCompactingActivity],
    ) -> bool {
        let next: HashSet<String> = sessions
            .iter()
            .map(|entry| entry.session_id.clone())
            .collect();
        if self.compacting_sessions == next {
            return false;
        }
        self.compacting_sessions = next;
        true
    }

    fn sync_displayed_permission_mode(&mut self) {
        if self.selected_session.is_some() {
            self.permission_mode = self.permission_chip_view().displayed_mode;
        }
    }

    fn observe_incarnation_and_settings(
        &mut self,
        incarnation: Option<&str>,
        session: Option<&AgentSessionSummary>,
        cx: &mut Context<Self>,
    ) {
        if let Some(incarnation) = incarnation {
            let effects = self.settings_store.observe_incarnation(incarnation);
            self.execute_settings_effects(effects, cx);
        }
        if let Some(session) = session {
            self.observe_session_settings(session, cx);
        }
        self.sync_displayed_permission_mode();
    }

    fn observe_session_settings(&mut self, session: &AgentSessionSummary, cx: &mut Context<Self>) {
        let effects = self.settings_store.observe_session_summary(session);
        self.execute_settings_effects(effects, cx);
        self.sync_displayed_permission_mode();
    }

    fn schedule_mode_spinner_if_needed(&self, task_id: &str, cx: &mut Context<Self>) {
        let Some(due_at) = self.settings_store.spinner_due_at(task_id) else {
            return;
        };
        let now = motion::now();
        let Some(wait) = due_at.checked_duration_since(now) else {
            return;
        };
        let task_id = task_id.to_owned();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| {
                if this.settings_store.is_pending(&task_id) {
                    cx.notify();
                }
            })
            .ok();
        });
        crate::ui::task::retain(&self.bridged_tasks, task);
    }

    fn execute_settings_effects(
        &mut self,
        effects: Vec<settings_state::SettingsEffect>,
        cx: &mut Context<Self>,
    ) {
        self.execute_settings_effects_with_error(effects, None, cx);
    }

    fn execute_settings_effects_with_error(
        &mut self,
        effects: Vec<settings_state::SettingsEffect>,
        mut save_error: Option<UiText>,
        cx: &mut Context<Self>,
    ) {
        use settings_state::SettingsEffect;
        for effect in effects {
            match effect {
                SettingsEffect::SendUpdate(request) => {
                    let backend = self.backend.clone();
                    let user_id = self.user_id.clone();
                    let task_id = request.session_id.clone();
                    let op_id = request.operation_id.clone().unwrap_or_default();
                    self.schedule_mode_spinner_if_needed(&task_id, cx);
                    self.call_semantic(
                        async move {
                            backend
                                .update_task_settings_presented(&user_id, request)
                                .await
                                .map_err(UiFailure::from)
                        },
                        cx,
                        move |this, result, cx| {
                            this.finish_task_settings_update(&task_id, &op_id, result, cx);
                        },
                    );
                }
                SettingsEffect::SendResolve(request) => {
                    let backend = self.backend.clone();
                    let user_id = self.user_id.clone();
                    let task_id = request.session_id.clone();
                    let op_id = request.operation_id.clone().unwrap_or_default();
                    self.schedule_mode_spinner_if_needed(&task_id, cx);
                    self.call_semantic(
                        async move {
                            backend
                                .resolve_task_settings_change_presented(&user_id, request)
                                .await
                                .map_err(UiFailure::from)
                        },
                        cx,
                        move |this, result, cx| {
                            this.finish_task_settings_resolve(&task_id, &op_id, result, cx);
                        },
                    );
                }
                SettingsEffect::ShowConflictNotice {
                    task_id,
                    authoritative,
                    ..
                } => {
                    if self.is_selected(&task_id) {
                        self.notice = Some(UiText::context(
                            "chat-mode-changed-elsewhere",
                            "mode",
                            UiText::key(composer::mode_label(authoritative)),
                        ));
                    }
                }
                SettingsEffect::ShowChangeNotSavedNotice {
                    task_id,
                    authoritative,
                } => {
                    if self.is_selected(&task_id) {
                        self.notice = Some(UiText::context(
                            "chat-mode-change-not-saved",
                            "mode",
                            UiText::key(composer::mode_label(authoritative)),
                        ));
                    }
                }
                SettingsEffect::ShowSaveError { task_id } => {
                    if self.is_selected(&task_id)
                        && let Some(inner) = save_error.take()
                    {
                        self.notice = Some(UiText::context("chat-mode-failed", "message", inner));
                    }
                }
                SettingsEffect::ShowDisconnectedNotice => {
                    self.notice = Some(UiText::key("chat-mode-pick-dropped"));
                }
                SettingsEffect::ShowUnsupportedRemoteHostNotice => {
                    self.notice = Some(UiText::key(
                        "runtime-error-remote-task-settings-unsupported",
                    ));
                }
                SettingsEffect::NeedSnapshot { task_id } => {
                    if self.is_selected(&task_id) && !self.is_host_unavailable() {
                        self.reload_timeline(&task_id, cx);
                    }
                }
            }
        }
        self.sync_displayed_permission_mode();
    }

    /// Fail-safe classification for settings writes: ONLY explicit pre-commit
    /// host refusals are definite; every timeout, disconnect, cancellation, or
    /// uncoded transport error is treated as uncertain so conditional revision
    /// retirement (`resolve_task_settings_change`) always runs.
    fn is_definite_settings_refusal(code: Option<&str>) -> bool {
        matches!(
            code,
            Some(
                "remote-update-required"
                    | "remote-task-settings-unsupported"
                    | "remote-permissions-unsupported"
                    | "deletion-account-changed"
                    | "storage-locked"
                    | "storage-setup"
                    | "storage-not-found"
                    | "storage-input"
                    | "storage-data"
                    | "storage-conflict"
            )
        )
    }

    fn finish_task_settings_update(
        &mut self,
        task_id: &str,
        operation_id: &str,
        result: Result<maple_agent::agent::AgentUpdateTaskSettingsResult, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        let connected = !self.is_host_unavailable();
        match result {
            Ok(maple_agent::agent::AgentUpdateTaskSettingsResult::Applied {
                snapshot,
                session,
            }) => {
                let effects = self.settings_store.on_update_applied(
                    task_id,
                    operation_id,
                    snapshot,
                    motion::now(),
                    connected,
                );
                self.upsert_session(session, cx);
                self.execute_settings_effects(effects, cx);
            }
            Ok(maple_agent::agent::AgentUpdateTaskSettingsResult::Conflict {
                reason,
                current,
                session,
            }) => {
                let effects =
                    self.settings_store
                        .on_update_conflict(task_id, operation_id, reason, current);
                self.upsert_session(session, cx);
                self.execute_settings_effects(effects, cx);
            }
            Err(failure) => {
                let code = failure.host_code();
                if matches!(
                    code,
                    Some("remote-update-required" | "remote-task-settings-unsupported")
                ) {
                    self.remote_task_settings_supported = Some(false);
                }
                let definite = !matches!(failure, UiFailure::Cancelled(_))
                    && Self::is_definite_settings_refusal(code);
                if !definite {
                    let effects =
                        self.settings_store
                            .on_update_uncertain(task_id, operation_id, connected);
                    self.execute_settings_effects(effects, cx);
                } else {
                    let rendered: UiText = failure.into();
                    let effects = self
                        .settings_store
                        .on_update_failed_definite(task_id, operation_id);
                    self.execute_settings_effects_with_error(effects, Some(rendered), cx);
                }
            }
        }
        cx.notify();
    }

    fn finish_task_settings_resolve(
        &mut self,
        task_id: &str,
        operation_id: &str,
        result: Result<maple_agent::agent::AgentResolveTaskSettingsResult, UiFailure>,
        cx: &mut Context<Self>,
    ) {
        let connected = !self.is_host_unavailable();
        match result {
            Ok(resolved) => {
                let session = resolved.session.clone();
                let effects = self.settings_store.on_resolve_result(
                    task_id,
                    operation_id,
                    resolved,
                    motion::now(),
                    connected,
                );
                self.upsert_session(session, cx);
                self.execute_settings_effects(effects, cx);
            }
            Err(failure) => {
                if matches!(
                    failure.host_code(),
                    Some("remote-update-required" | "remote-task-settings-unsupported")
                ) {
                    self.remote_task_settings_supported = Some(false);
                }
                self.settings_store.on_resolve_failed(task_id, operation_id);
                // Schedule an automatic retry so conditional retirement never wedges.
                let delay = recovery::RecoverySupervisor::retry_delay(0, 1);
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    this.update(cx, |this, cx| {
                        if !this.is_host_unavailable()
                            && this.settings_store.has_waiting_resolutions()
                        {
                            let effects = this.settings_store.flush_pending_resolutions();
                            this.execute_settings_effects(effects, cx);
                            cx.notify();
                        }
                    })
                    .ok();
                });
                crate::ui::task::retain(&self.bridged_tasks, task);
            }
        }
        cx.notify();
    }

    fn composer_inputs_for_text(&self, text: &str) -> composer_policy::ComposerInputs {
        let trimmed = text.trim();
        let palette = self.slash_palette_command(trimmed);
        let draft_kind = composer_policy::classify_draft_text(
            text,
            self.btw.is_some(),
            palette.as_deref(),
            |name| self.is_skill_command(name),
        );
        let active_run_id = self
            .selected_session
            .as_ref()
            .and_then(|id| self.active_runs.get(id))
            .cloned();
        composer_policy::ComposerInputs {
            selected_session: self.selected_session.clone(),
            active_run_id,
            draft_generation: self.composer_view.draft_generation,
            draft_kind,
            has_text: !trimmed.is_empty(),
            has_attachments: !self.draft_attachments.is_empty(),
            attachments_ready: self.draft_attachments.iter().all(DraftAttachment::ready),
            side_thread_open: self.btw.is_some(),
            editing_queue_id: self.queue_edit.as_ref().map(|edit| edit.queue_id.clone()),
            steer_active_run_messages: self.steer_active_run_messages,
            audio_transcription_available: self.audio_caps.transcription,
            fast_toggle_available: self.fast_mode_ui.is_some(),
            recording: self.recording,
            recording_op_id: self
                .composer_view
                .dictation_session
                .as_ref()
                .map(|session| session.op_id),
            recording_starting: self.recording_starting,
            transcribing: self.transcribing,
            loading_session: self.loading_session.is_some(),
            host_unavailable: self.is_host_unavailable(),
            booting: self.booting,
            session_setup_pending: self.session_setup_pending,
            send_pending: self.send_pending(),
            is_compacting: self.compacting(),
            is_rewinding: matches!(
                (&self.rewind_in_flight, self.selected_session.as_deref()),
                (Some(rewinding), Some(selected)) if rewinding == selected
            ),
            thinking_saving: self.thinking_saving,
            mode_change_pending: self.selected_mode_change_pending(),
            remote_task_settings_unsupported: !self.remote_supports_task_settings(),
            has_pending_question: self.current_question().is_some(),
        }
    }

    fn derived_composer_controls(&self, cx: &gpui::App) -> composer_policy::ComposerControls {
        let text = self
            .composer
            .as_ref()
            .map(|input| input.read(cx).text())
            .unwrap_or_default();
        composer_policy::derive_controls(&self.composer_inputs_for_text(&text))
    }

    fn derived_composer_controls_without_app(&self) -> composer_policy::ComposerControls {
        let text = if self.composer_has_text { "x" } else { "" };
        composer_policy::derive_controls(&self.composer_inputs_for_text(text))
    }

    pub(super) fn sync_composer_placeholder(&mut self, cx: &mut Context<Self>) {
        let key = self.derived_composer_controls(cx).placeholder_key;
        self.sync_composer_placeholder_key(key, cx);
    }

    pub(super) fn sync_composer_placeholder_key(
        &mut self,
        key: &'static str,
        cx: &mut Context<Self>,
    ) {
        if let Some(composer) = self.composer.clone() {
            composer.update(cx, |input, cx| input.set_placeholder_key(key, cx));
        }
    }

    pub(super) fn is_host_unavailable(&self) -> bool {
        self.host_recovery.unavailable || self.recovery.is_unavailable()
    }

    fn sync_host_recovery_from_supervisor(&mut self) {
        self.host_recovery.epoch = self.recovery.epoch();
        self.host_recovery.unavailable = self.recovery.is_unavailable();
        self.host_recovery.ended = self.recovery.is_terminal_ended();
        self.host_recovery.store_maintenance = self.recovery.store_maintenance();
    }

    fn execute_recovery_actions(
        &mut self,
        actions: Vec<recovery::RecoveryAction>,
        cx: &mut Context<Self>,
    ) {
        use recovery::RecoveryAction;
        for action in actions {
            match action {
                RecoveryAction::StartRecoverySnapshot => {
                    self.recover_host(cx);
                }
                RecoveryAction::ScheduleRetryAfter(delay) => {
                    let epoch = self.recovery.epoch();
                    let task = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(delay).await;
                        this.update(cx, |this, cx| {
                            if this.recovery.epoch() != epoch {
                                return;
                            }
                            let now = std::time::Instant::now();
                            let follow_ups = this.recovery.on_tick(
                                now,
                                this.navigation_only,
                                this.navigation_ready,
                                this.settings_store.has_waiting_resolutions(),
                                this.unresolved_sends
                                    .values()
                                    .any(UnresolvedSend::awaiting_receipt),
                            );
                            this.execute_recovery_actions(follow_ups, cx);
                            cx.notify();
                        })
                        .ok();
                    });
                    crate::ui::task::retain(&self.bridged_tasks, task);
                }
                RecoveryAction::ReconcileSettings => {
                    let effects = self.settings_store.flush_pending_resolutions();
                    self.execute_settings_effects(effects, cx);
                }
                RecoveryAction::CheckUnresolvedSends => {
                    self.check_unresolved_sends(cx);
                }
                RecoveryAction::DispatchPreparedUploads => {
                    self.dispatch_prepared_uploads(cx);
                }
                RecoveryAction::RefreshRoots => {
                    self.refresh_roots(cx);
                }
            }
        }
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

    #[cfg(test)]
    pub(crate) fn update_snapshot_for_test(&self) -> &crate::update::Snapshot {
        &self.update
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
        // A server's error output can run far past the notice's two
        // lines; pressing the message shows all of it.
        let expanded = self.notice_expanded.as_ref() == Some(&notice);
        Some(div().child(motion::slide_in(
            widgets::expandable_notice(
                "notice-close",
                "notice-message",
                text,
                expanded,
                cx.listener(|this, _event, _window, cx| {
                    this.notice_expanded = if this.notice_expanded == this.notice {
                        None
                    } else {
                        this.notice.clone()
                    };
                    cx.notify();
                }),
                cx.listener(|this, _event, _window, cx| {
                    this.notice = None;
                    this.notice_expanded = None;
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
                    if this.notice_expanded.as_ref() == Some(&shown) {
                        // Still being read. Folding it renders the notice
                        // again, which gives it a fresh timer.
                    } else if this.notice.as_ref() == Some(&shown) {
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
        self.send_text_with_trigger(text, composer_policy::SubmitTrigger::PrimaryButton, cx);
    }

    /// Send the given text; used by the composer Enter hook, which hands
    /// over the text and leaves the input to the send path.
    fn send_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.send_text_with_trigger(text, composer_policy::SubmitTrigger::Enter, cx);
    }

    /// Ctrl/Cmd+Enter: send into the active run instead of behind it.
    /// With no run active this is a plain send.
    fn steer_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.send_text_with_trigger(text, composer_policy::SubmitTrigger::SteerShortcut, cx);
    }

    fn send_text_with_trigger(
        &mut self,
        text: String,
        trigger: composer_policy::SubmitTrigger,
        cx: &mut Context<Self>,
    ) {
        use composer_policy::{SubmitDecision, resolve_submit};

        // A catalog would drop the reply's transcript rows. Leave it first
        // before deriving submit policy so startup/runtime gates apply cleanly.
        if self.loading_session.is_none() && !self.is_host_unavailable() {
            self.leave_catalog(cx);
        }

        let inputs = self.composer_inputs_for_text(&text);
        let palette = self.slash_palette_command(text.trim());
        let decision = resolve_submit(&inputs, trigger, &text, palette.as_deref(), |name| {
            self.is_skill_command(name)
        });
        let session_id = self.selected_session.clone();

        match decision {
            SubmitDecision::Blocked(reason) => {
                if let Some(key) = reason.notice_key() {
                    self.notice = Some(UiText::key(key));
                    if matches!(
                        reason,
                        composer_policy::SubmitBlockedReason::AttachmentsPreparing
                    ) && let Some(composer) = self.composer.clone()
                    {
                        composer.update(cx, |input, cx| input.set_text(&text, cx));
                    }
                    cx.notify();
                }
            }
            SubmitDecision::RedirectToQuestion => {
                self.notice = Some(UiText::key("chat-answer-first"));
                self.question_collapsed = false;
                self.question_focus_pending = true;
                cx.notify();
            }
            SubmitDecision::AskSideQuestion { question } => {
                self.slash_selected = None;
                if let Some(composer) = self.composer.clone() {
                    composer.update(cx, |input, cx| input.clear(cx));
                }
                match session_id {
                    Some(session_id) => self.ask_side_question(&session_id, &question, cx),
                    None => self.create_for_first_send(FirstSend::SideQuestion(question), cx),
                }
            }
            SubmitDecision::RunCommand {
                command_text,
                from_palette,
            } => {
                let first_send = session_id.is_none()
                    && Self::parse_command(&command_text)
                        .is_some_and(|(name, _)| self.command_needs_task(name));
                self.slash_selected = None;
                if (from_palette || !first_send)
                    && let Some(composer) = self.composer.clone()
                {
                    composer.update(cx, |input, cx| input.clear(cx));
                }
                self.try_command(session_id.as_deref(), &command_text, cx);
            }
            SubmitDecision::EditQueued {
                queue_id,
                text,
                steer,
            } => {
                if let Some(session_id) = session_id {
                    let action = if steer {
                        maple_agent::agent::MessageAction::SteerQueued {
                            queue_id,
                            run_id: self.active_runs.get(&session_id).cloned(),
                        }
                    } else {
                        maple_agent::agent::MessageAction::EditQueued { queue_id }
                    };
                    self.send_to_session_with_action(&session_id, text, action, cx);
                }
            }
            SubmitDecision::SendMessage { text, steer } => match session_id {
                Some(session_id) => {
                    let action = self.message_action_for_session(&session_id, steer);
                    self.send_to_session_with_action(&session_id, text, action, cx);
                }
                None => self.create_for_first_send(FirstSend::Message { text, steer }, cx),
            },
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
                let expected_settings = match self
                    .settings_store
                    .send_gate(&session_id, self.remote_supports_task_settings())
                {
                    settings_state::SendSettingsGate::Ready(precondition) => Some(precondition),
                    settings_state::SendSettingsGate::PendingChange => {
                        self.notice = Some(UiText::key("chat-mode-wait-before-send"));
                        cx.notify();
                        return true;
                    }
                    settings_state::SendSettingsGate::UnsupportedRemoteHost => {
                        self.notice = Some(UiText::key(
                            "runtime-error-remote-task-settings-unsupported",
                        ));
                        cx.notify();
                        return true;
                    }
                    settings_state::SendSettingsGate::UnconfirmedSnapshot => {
                        if self.backend.remote_host().is_some() {
                            self.notice = Some(UiText::key(
                                "runtime-error-remote-task-settings-unconfirmed",
                            ));
                            cx.notify();
                            return true;
                        }
                        None
                    }
                };
                // Capture immutable originating task context at submit time so
                // switching tasks while `resolve_slash_command` runs never steals
                // the newly selected task's model, attachments, or composer.
                let captured_attachments = std::mem::take(&mut self.draft_attachments);
                let skill_intent = action_intents::SkillIntent {
                    origin_session: session_id.clone(),
                    invocation: text.to_string(),
                    attachments: captured_attachments,
                    model: self.selected_model.clone(),
                    vision_capable: self.selected_model_supports_vision(),
                    context_limit: self.selected_model_context_window(),
                    expected_settings,
                };
                let backend = self.backend.clone();
                let user_id = self.user_id.clone();
                let working_dir = self.project_root.clone();
                let command = name.to_string();
                let arguments = args.to_string();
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
                            this.send_resolved_skill(skill_intent, prompt, cx);
                        }
                        Ok(None) => {
                            this.restore_failed_skill_intent(
                                skill_intent,
                                UiText::key("chat-skill-removed"),
                                cx,
                            );
                        }
                        Err(message) => {
                            this.restore_failed_skill_intent(skill_intent, message.into(), cx);
                        }
                    },
                );
                true
            }
        }
    }

    fn restore_failed_skill_intent(
        &mut self,
        skill: action_intents::SkillIntent<DraftAttachment>,
        notice: UiText,
        cx: &mut Context<Self>,
    ) {
        self.remember_prompt(&skill.invocation);
        let composer_empty = self
            .composer
            .as_ref()
            .is_some_and(|c| c.read(cx).text_ref().trim().is_empty());
        if self.is_selected(&skill.origin_session)
            && composer_empty
            && self.draft_attachments.is_empty()
        {
            self.fill_empty_composer(&skill.invocation, cx);
            self.draft_attachments = skill.attachments;
        } else if !skill.attachments.is_empty() {
            // Preserve staged attachments on the originating task without
            // overwriting the currently focused task's composer.
            let retain_id = format!("skill-failed-{}", uuid::Uuid::new_v4());
            self.unresolved_sends.insert(
                retain_id,
                UnresolvedSend {
                    backend: self.backend.clone(),
                    outcome: Some(crate::host::receipts::Outcome::Finished(Err(
                        "skill-resolution-failed".into(),
                    ))),
                    session: skill.origin_session.clone(),
                    text: skill.invocation,
                    attachments: skill.attachments,
                    from_composer: true,
                    queue_edit_restore: None,
                },
            );
        }
        if self.is_selected(&skill.origin_session) {
            self.notice = Some(notice);
        }
        cx.notify();
    }

    /// Skill expansion can finish after the user switches tasks or another
    /// message starts admission. Uses the immutable [`SkillIntent`] captured
    /// at submit time so it never reads or clears another task's composer.
    fn send_resolved_skill(
        &mut self,
        skill: action_intents::SkillIntent<DraftAttachment>,
        prompt: String,
        cx: &mut Context<Self>,
    ) {
        let origin_session = skill.origin_session.clone();
        let invocation = skill.invocation.clone();
        let attachments_backup = skill.attachments.clone();
        let run_active = self.active_runs.contains_key(&origin_session);
        let active_run_id = self.active_runs.get(&origin_session).cloned();
        let send_id = uuid::Uuid::new_v4().to_string();
        let intent = skill.into_action_intent(
            send_id,
            prompt,
            run_active,
            self.steer_active_run_messages,
            active_run_id,
        );
        if self.dispatch_action_intent(intent, false, cx) {
            return;
        }
        self.remember_prompt(&invocation);
        let restored =
            self.is_selected(&origin_session) && self.fill_empty_composer(&invocation, cx);
        if restored && self.draft_attachments.is_empty() {
            self.draft_attachments = attachments_backup;
        } else if !attachments_backup.is_empty() {
            let retain_id = format!("skill-retained-{}", uuid::Uuid::new_v4());
            self.unresolved_sends.insert(
                retain_id,
                UnresolvedSend {
                    backend: self.backend.clone(),
                    outcome: Some(crate::host::receipts::Outcome::Finished(Err(
                        "skill-not-sent".into(),
                    ))),
                    session: origin_session.clone(),
                    text: invocation,
                    attachments: attachments_backup,
                    from_composer: true,
                    queue_edit_restore: None,
                },
            );
        }
        self.notice = Some(if restored {
            UiText::key("chat-skill-send-restored")
        } else {
            UiText::key("chat-skill-send-retained")
        });
        cx.notify();
    }

    fn message_action_for_session(
        &self,
        session_id: &str,
        explicit_steer: bool,
    ) -> maple_agent::agent::MessageAction {
        if let Some(run_id) = self.active_runs.get(session_id) {
            if explicit_steer || self.steer_active_run_messages {
                maple_agent::agent::MessageAction::Steer {
                    run_id: Some(run_id.clone()),
                }
            } else {
                maple_agent::agent::MessageAction::Enqueue
            }
        } else {
            maple_agent::agent::MessageAction::Send
        }
    }

    /// Dispatch a message using an explicit [`MessageAction`] and uniform
    /// Strict CAS settings precondition.
    pub(super) fn send_to_session_with_action(
        &mut self,
        session_id: &str,
        text: String,
        action: maple_agent::agent::MessageAction,
        cx: &mut Context<Self>,
    ) -> bool {
        let expected_settings = match self
            .settings_store
            .send_gate(session_id, self.remote_supports_task_settings())
        {
            settings_state::SendSettingsGate::Ready(precondition) => Some(precondition),
            settings_state::SendSettingsGate::PendingChange => {
                self.notice = Some(UiText::key("chat-mode-wait-before-send"));
                cx.notify();
                return false;
            }
            settings_state::SendSettingsGate::UnsupportedRemoteHost => {
                self.notice = Some(UiText::key(
                    "runtime-error-remote-task-settings-unsupported",
                ));
                cx.notify();
                return false;
            }
            settings_state::SendSettingsGate::UnconfirmedSnapshot => {
                if self.backend.remote_host().is_some() {
                    self.notice = Some(UiText::key(
                        "runtime-error-remote-task-settings-unconfirmed",
                    ));
                    cx.notify();
                    return false;
                }
                None
            }
        };

        let is_queued_ref = matches!(
            action,
            maple_agent::agent::MessageAction::EditQueued { .. }
                | maple_agent::agent::MessageAction::SteerQueued { .. }
        );
        let editing_queue = match &action {
            maple_agent::agent::MessageAction::EditQueued { queue_id }
            | maple_agent::agent::MessageAction::SteerQueued { queue_id, .. } => self
                .queue_edit
                .as_ref()
                .filter(|edit| &edit.queue_id == queue_id)
                .map(|edit| action_intents::QueueEditRestore {
                    queue_id: edit.queue_id.clone(),
                    stashed_draft: edit.draft.clone(),
                }),
            _ => None,
        };
        let from_composer = !is_queued_ref || editing_queue.is_some();
        let drafts = if is_queued_ref {
            Vec::new()
        } else {
            std::mem::take(&mut self.draft_attachments)
        };
        let intent = action_intents::ActionIntent {
            send_id: uuid::Uuid::new_v4().to_string(),
            origin_session: session_id.to_owned(),
            text,
            restore_text: None,
            attachments: drafts,
            model: self.selected_model.clone(),
            vision_capable: self.selected_model_supports_vision(),
            context_limit: self.selected_model_context_window(),
            action,
            expected_settings,
            from_composer,
            queue_edit_restore: editing_queue,
        };
        self.dispatch_action_intent(intent, true, cx)
    }

    /// Dispatch an immutable [`action_intents::ActionIntent`] strictly against
    /// `intent.origin_session` without reading another task's composer state.
    fn dispatch_action_intent(
        &mut self,
        mut intent: action_intents::ActionIntent<DraftAttachment>,
        clear_active_composer: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let session_id = intent.origin_session.clone();
        if !intent.attachments.is_empty()
            && self
                .attachment_uploads
                .values()
                .any(|upload| upload.session == session_id && !upload.fence.handed_off())
        {
            if clear_active_composer
                && self.is_selected(&session_id)
                && self.draft_attachments.is_empty()
            {
                self.draft_attachments = intent.attachments;
            }
            self.notice = Some(UiText::key("chat-wait-upload"));
            cx.notify();
            return false;
        }
        if self
            .sending_previews
            .values()
            .any(|send| send.session.as_deref() == Some(session_id.as_str()) && send.admitting())
        {
            if clear_active_composer
                && self.is_selected(&session_id)
                && self.draft_attachments.is_empty()
            {
                self.draft_attachments = intent.attachments;
            }
            cx.notify();
            return false;
        }
        if self
            .unresolved_sends
            .values()
            .any(|send| send.session == session_id && send.awaiting_receipt())
        {
            if clear_active_composer
                && self.is_selected(&session_id)
                && self.draft_attachments.is_empty()
            {
                self.draft_attachments = intent.attachments;
            }
            self.notice = Some(UiText::key("chat-checking-send"));
            self.check_unresolved_sends(cx);
            cx.notify();
            return false;
        }
        let send_id = intent.send_id.clone();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let run_active = self.active_runs.contains_key(&session_id);
        for draft in &mut intent.attachments {
            draft.prepare_upload_for(&session_id);
        }
        let mut drafts = std::mem::take(&mut intent.attachments);
        let editing = intent.queue_edit_restore.is_some();
        let from_composer = intent.from_composer;
        let text = intent.text.clone();
        let retained_text = intent.restore_text.clone().unwrap_or_else(|| text.clone());
        let queue_edit_restore = intent.queue_edit_restore.clone();
        let mut request = intent.to_send_request(Vec::new());
        self.notice = None;

        if clear_active_composer && from_composer {
            self.remember_prompt(&retained_text);
            self.clear_composer_for_send(cx);
            self.composer_view.send_launched = Some(motion::now());
            self.composer_view.draft_generation =
                self.composer_view.draft_generation.wrapping_add(1);
        }
        if clear_active_composer && editing {
            // Defer restoring the stashed draft until the host admits the edit
            // so a Rejected/failed edit finds the composer empty and restores
            // the active queue edit cleanly.
            self.queue_edit = None;
            self.sync_composer_placeholder(cx);
        }
        // Sending closes any open menu.
        self.popup.close(cx);
        if self.is_selected(&session_id) {
            self.list_state.scroll_to_end();
            if !run_active {
                self.awaiting_first_token = true;
            }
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
            text: retained_text.clone(),
            attachments: drafts.clone(),
            from_composer,
            queue_edit_restore: queue_edit_restore.clone(),
        };
        let (upload_fence, progress) = self.begin_uploads(&send_id, &session_id, &drafts, cx);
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
                        text: retained_text,
                        attachments: drafts,
                        from_composer,
                        queue_edit_restore,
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
        if self.checking_sends || self.unresolved_sends.is_empty() || self.is_host_unavailable() {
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
                        backend.resolve_send_presented(id.clone()),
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

    fn handle_rejected_send(
        &mut self,
        send_id: &str,
        mut send: UnresolvedSend,
        _reason: maple_agent::agent::SendRejectionReason,
        current: maple_agent::agent::TaskSettingsSnapshot,
        cx: &mut Context<Self>,
    ) {
        let mode = current.settings.permission_mode;
        let effects = self
            .settings_store
            .observe_receipt_snapshot(&send.session, current);
        self.execute_settings_effects(effects, cx);
        self.sync_displayed_permission_mode();

        let composer_empty = self
            .composer
            .as_ref()
            .is_some_and(|c| c.read(cx).text_ref().trim().is_empty());
        let plan = action_intents::plan_draft_restoration(
            send.from_composer,
            self.selected_session.as_deref(),
            &send.session,
            composer_empty,
            self.draft_attachments.is_empty(),
        );
        let mode_ui = UiText::key(composer::mode_label(mode));
        let selected = self.is_selected(&send.session);
        match plan {
            action_intents::DraftRestorationPlan::DiscardNotFromComposer => {
                self.unresolved_sends.remove(send_id);
                if selected {
                    self.notice = Some(UiText::context(
                        "chat-send-mode-changed-retained",
                        "mode",
                        mode_ui,
                    ));
                }
            }
            action_intents::DraftRestorationPlan::RestoreIntoComposer => {
                self.unresolved_sends.remove(send_id);
                if let Some(edit) = send.queue_edit_restore {
                    self.restore_queue_edit(edit, &send.text, cx);
                } else if let Some(composer) = self.composer.clone() {
                    composer.update(cx, |input, cx| input.set_text(&send.text, cx));
                }
                self.draft_attachments = send.attachments;
                if selected {
                    self.notice = Some(UiText::context(
                        "chat-send-mode-changed-restored",
                        "mode",
                        mode_ui,
                    ));
                }
            }
            action_intents::DraftRestorationPlan::KeepRetained => {
                // Mark outcome settled so a retained rejection never blocks
                // future sends on this task, and record prompt history for
                // Up-arrow recall in an empty composer.
                if send.outcome.is_none() {
                    send.outcome = Some(crate::host::receipts::Outcome::Finished(Err(
                        "send-rejected-settings-mismatch".into(),
                    )));
                }
                self.remember_prompt(&send.text);
                self.unresolved_sends.insert(send_id.to_owned(), send);
                if selected {
                    self.notice = Some(UiText::context(
                        "chat-send-mode-changed-retained",
                        "mode",
                        mode_ui,
                    ));
                }
            }
        }
    }

    fn apply_send_receipt_result(
        &mut self,
        id: &str,
        outcome: Option<crate::host::receipts::Outcome>,
        cx: &mut Context<Self>,
    ) {
        use action_intents::{DecodedSendOutcome, DraftRestorationPlan, decode_receipt_outcome};

        let Some(send) = self.unresolved_sends.get_mut(id) else {
            return;
        };
        if outcome.is_some() {
            send.outcome = outcome.clone();
        }
        match decode_receipt_outcome(outcome) {
            DecodedSendOutcome::Admitted { .. } => {
                if let Some(admitted) = self.unresolved_sends.remove(id) {
                    if let Some(edit) = admitted.queue_edit_restore
                        && !edit.stashed_draft.is_empty()
                        && self.is_selected(&admitted.session)
                        && self.queue_edit.is_none()
                    {
                        self.fill_empty_composer(&edit.stashed_draft, cx);
                    }
                    if self.is_selected(&admitted.session) {
                        self.notice = Some(UiText::key("chat-host-received"));
                    }
                }
            }
            DecodedSendOutcome::Rejected { reason, current } => {
                let Some(send) = self.unresolved_sends.remove(id) else {
                    return;
                };
                self.handle_rejected_send(id, send, reason, current, cx);
            }
            DecodedSendOutcome::DefiniteFailure { interrupted, .. } => {
                let Some(send) = self.unresolved_sends.get(id) else {
                    return;
                };
                let composer_empty = self
                    .composer
                    .as_ref()
                    .is_some_and(|c| c.read(cx).text_ref().trim().is_empty());
                match action_intents::plan_draft_restoration(
                    send.from_composer,
                    self.selected_session.as_deref(),
                    &send.session,
                    composer_empty,
                    self.draft_attachments.is_empty(),
                ) {
                    DraftRestorationPlan::DiscardNotFromComposer => {
                        self.unresolved_sends.remove(id);
                    }
                    DraftRestorationPlan::RestoreIntoComposer => {
                        let send = self.unresolved_sends.remove(id).unwrap();
                        if let Some(edit) = send.queue_edit_restore {
                            self.restore_queue_edit(edit, &send.text, cx);
                        } else if let Some(composer) = self.composer.clone() {
                            composer.update(cx, |input, cx| input.set_text(&send.text, cx));
                        }
                        self.draft_attachments = send.attachments;
                        self.notice = Some(if interrupted {
                            UiText::key("chat-send-interrupted-restored")
                        } else {
                            UiText::key("chat-send-failed-restored")
                        });
                    }
                    DraftRestorationPlan::KeepRetained => {
                        self.notice = Some(if interrupted {
                            UiText::key("chat-send-interrupted-retained")
                        } else {
                            UiText::key("chat-send-failed-retained")
                        });
                    }
                }
            }
            DecodedSendOutcome::StillPending => {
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
        // A decision about one of the child's calls does not settle its turn.
        if self.current_permission()?.subagent.is_some() {
            return None;
        }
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
        let is_subagent = is_subagent_permission(&question);
        if !is_subagent && let Some(run_id) = self.active_runs.get(&question.session_id).cloned() {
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

    pub(super) fn refresh_fast_mode_ui(&mut self) {
        self.fast_mode_ui = fast_mode::build_presentation(
            self.selected_model.as_deref(),
            self.thinking_catalog.as_ref(),
            self.usage_prices.as_ref(),
            &self.messages,
        );
    }

    fn refresh_usage_prices_if_needed(&mut self, cx: &mut Context<Self>) {
        if self.usage_prices.is_some() || self.usage_prices_loading {
            return;
        }
        let has_fast_variant = self.thinking_catalog.as_ref().is_some_and(|catalog| {
            catalog
                .data
                .iter()
                .any(|model| model.fast_variant.is_some())
        });
        if !has_fast_variant {
            return;
        }
        self.usage_prices_loading = true;
        let backend = self.backend.clone();
        self.call(
            async move {
                backend
                    .call_presented::<crate::billing::UsagePrices>("usage_prices", ())
                    .await
                    .map_err(|failure| failure.message)
            },
            cx,
            |this, result, cx| {
                this.usage_prices_loading = false;
                if let Ok(prices) = result {
                    this.usage_prices = Some(prices);
                    this.refresh_fast_mode_ui();
                    cx.notify();
                }
            },
        );
    }

    /// Click or keyboard-activate the composer Fast toggle (`⚡`): switches
    /// between the base model and its fast variant when available, or opens
    /// Billing settings for Max upsell when locked.
    pub(super) fn activate_fast_toggle(&mut self, cx: &mut Context<Self>) {
        let Some(fast) = self.fast_mode_ui.clone() else {
            return;
        };
        if !fast.available {
            cx.emit(OpenSettingsSection(Section::Billing));
            return;
        }
        let target = if fast.active {
            fast.base_model_id
        } else {
            fast.fast_model_id
        };
        self.pick_model(target, cx);
    }

    /// Pick the model of the next message, in a task or a new one. A pick
    /// on New Task is remembered for new tasks, starting at the model's own
    /// level unless it is the model already remembered (or its base/fast
    /// pair); a task's pick is the task's alone.
    fn pick_model(&mut self, model: String, cx: &mut Context<Self>) {
        let previous = self.selected_model.clone();
        let is_fast_pair = previous.as_deref().is_some_and(|prev| {
            self.thinking_catalog.as_ref().is_some_and(|catalog| {
                maple_agent::agent::catalog_is_fast_pair(catalog, prev, &model)
            })
        });
        let carried_thinking = if is_fast_pair {
            self.thinking.clone()
        } else {
            None
        };
        self.selected_model = Some(model.clone());
        if self.selected_session.is_none() {
            let same_or_fast_pair = self.default_model.as_deref().is_some_and(|default| {
                default == model.as_str()
                    || self.thinking_catalog.as_ref().is_some_and(|catalog| {
                        maple_agent::agent::catalog_is_fast_pair(catalog, default, &model)
                    })
            });
            if !same_or_fast_pair {
                self.thinking_cache.invalidate_defaults();
                // The level remembered with the previous model goes with
                // it: this one starts at its recommendation.
                self.new_task_level_known = true;
            } else if let Some(state) = carried_thinking.clone() {
                self.thinking_cache.insert(
                    thinking::ThinkingKey {
                        session: None,
                        model: model.clone(),
                    },
                    state,
                );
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
        } else if let (Some(session), Some(state)) =
            (self.selected_session.clone(), carried_thinking)
        {
            self.thinking_cache.insert(
                thinking::ThinkingKey {
                    session: Some(session),
                    model,
                },
                state,
            );
        }
        self.refresh_fast_mode_ui();
        self.refresh_thinking(cx);
        self.popup.close(cx);
        cx.notify();
        self.refresh_model_catalog(cx);
    }

    /// Point the composer at `model` without changing the account default.
    fn set_composer_model(&mut self, model: Option<String>, cx: &mut Context<Self>) {
        if self.selected_model == model {
            self.refresh_fast_mode_ui();
            return;
        }
        self.selected_model = model;
        self.refresh_fast_mode_ui();
        self.refresh_model_catalog(cx);
    }

    /// New Task and drafts use the account default, not the last opened
    /// task's model.
    fn restore_default_model(&mut self, cx: &mut Context<Self>) {
        self.set_composer_model(self.default_model.clone(), cx);
        self.refresh_thinking(cx);
    }

    /// A started task opens on the model it last used. If a persisted fast
    /// model is no longer offered (e.g. after downgrading off Max or moving to
    /// Team), fall back to its offered base model; unrelated legacy model IDs
    /// remain intact so existing tasks never silently jump to a Fast default.
    fn apply_session_model(&mut self, session: &AgentSessionSummary, cx: &mut Context<Self>) {
        match session.model.clone().filter(|_| session.message_count > 0) {
            Some(model) => {
                let effective = self
                    .model_sections
                    .resolve_unavailable_fast_base(&model, &self.models)
                    .map(str::to_string)
                    .unwrap_or(model);
                self.set_composer_model(Some(effective), cx);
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
    fn apply_timeline_item(
        &mut self,
        session_id: &str,
        item: AgentTimelineItem,
    ) -> TimelineItemOutcome {
        let outcome = self.apply_timeline_item_inner(session_id, item);
        self.refresh_rewindable_rows();
        outcome
    }

    /// Apply, ignore, or defer an incoming occurrence while history is open.
    fn apply_timeline_item_inner(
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
                    self.rebuild_turns();
                    // A changed boundary can merge or split an earlier
                    // header. Remeasure without moving the scroll anchor.
                    self.list_state.remeasure_items(0..self.timeline.len());
                } else {
                    if let Some(lead) = self.turns.update_step(
                        index,
                        step_before,
                        turn::step_info(&self.timeline[index]),
                    ) {
                        self.list_state.remeasure_items(lead..lead + 1);
                    }
                    if let Some(lead) = self.refresh_chunk_summary(index) {
                        self.list_state.remeasure_items(lead..lead + 1);
                    }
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
                // The splice measures a new lead. An existing chunk's lead
                // is remeasured below, after the row count grows.
                let _ = self.refresh_chunk_summary(index);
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

    /// Insert or replace a session row; returns whether anything changed.
    fn upsert_session(&mut self, session: AgentSessionSummary, cx: &mut Context<Self>) -> bool {
        // Always feed the settings reducer first so revision-only advances
        // (such as conditional revision retirement) settle even when visible
        // summary fields did not change.
        self.observe_session_settings(&session, cx);
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.apply_live_summary(session.clone(), cx)
        });
        // An archived row shows no indicator; drop a marker it may carry.
        if session.state == AgentTaskState::Archived {
            self.mark_seen(&session.id);
        }
        if let Some(existing) = self
            .sessions
            .iter_mut()
            .find(|candidate| candidate.id == session.id)
        {
            if session_summary_eq(existing, &session) {
                return false;
            }
            let is_selected = self.selected_session.as_deref() == Some(session.id.as_str());
            // Follow a switch the task made, here or on another surface;
            // a pick waiting for the next message stays.
            let switched = if is_selected && existing.model != session.model {
                Some(session.clone())
            } else {
                None
            };
            *existing = session;
            if is_selected {
                self.sync_displayed_permission_mode();
            }
            if let Some(switched) = switched {
                self.apply_session_model(&switched, cx);
            }
        } else {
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
        let is_thinking = matches!(item.item_type.as_str(), "thinking" | "reasoning");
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
        // A growing thought gets one early summary after enough Unicode
        // characters have arrived. Repeated deltas are stopped by cheap
        // request-state gates before their contents are counted.
        if is_thinking {
            self.maybe_summarize_thinking(index, cx);
        }
        // A tool call is summarized from its input as soon as the call
        // starts; the request-once gate makes later updates cheap.
        if is_tool && self.summaries_enabled {
            self.maybe_summarize_tool(index, cx);
        }
        if !self.unsaved_summaries.is_empty() {
            self.save_summary(index, cx);
        }
        let _ = completed;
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
        self.recovery.set_store_maintenance(true);
        self.sync_host_recovery_from_supervisor();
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
        self.begin_navigation();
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
        self.recovery.set_store_maintenance(false);
        self.sync_host_recovery_from_supervisor();
        self.recover_host(cx);
    }

    /// Rebuild presentation from the owner, preserving the composer and
    /// selection. Buffer a bounded stream while loading, then apply it after
    /// the snapshot. Overflow asks for another snapshot, never a bigger queue.
    fn recover_host(&mut self, cx: &mut Context<Self>) {
        if self.host_recovery.store_maintenance || self.recovery.is_terminal_ended() {
            return;
        }
        self.invalidate_turn_timing();
        self.refresh_remote_rewind_support(cx);
        let epoch = self.recovery.begin_recovery_snapshot();
        self.sync_host_recovery_from_supervisor();
        self.host_recovery.events = Some(Vec::new());
        self.host_recovery.overflow = false;
        self.begin_navigation();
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
                    Some(task) => match backend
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
                    {
                        Ok(detail) => Some(detail),
                        // An offline-deleted selected task is authoritative
                        // absence, not a transport failure: complete recovery
                        // with `selected: None` instead of wedging in infinite
                        // retries.
                        Err(failure) if failure.code == "storage-not-found" => None,
                        Err(failure) => return Err(UiFailure::from(failure)),
                    },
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
                        let incarnation = selected
                            .as_ref()
                            .and_then(|detail| detail.store_incarnation.as_deref())
                            .or(boot.store_incarnation.as_deref())
                            .map(str::to_owned);
                        this.observe_remote_capability_from_incarnation(incarnation.as_deref());
                        this.observe_incarnation_and_settings(incarnation.as_deref(), None, cx);
                        let status = boot.runtime_status.clone();
                        this.reconcile_compacting_sessions(&status.compacting_sessions);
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
                            this.merge_stored_summaries(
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
                        let follow_ups = this
                            .recovery
                            .on_recovery_succeeded(epoch, std::time::Instant::now());
                        this.sync_host_recovery_from_supervisor();
                        this.runtime_error_reason = None;
                        this.runtime_error = None;
                        this.booting = !running;
                        this.execute_recovery_actions(follow_ups, cx);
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
                        let follow_ups = this
                            .recovery
                            .on_recovery_failed(epoch, std::time::Instant::now());
                        this.sync_host_recovery_from_supervisor();
                        this.runtime_error_reason = None;
                        this.runtime_error = Some(UiText::context(
                            "chat-host-reload-failed",
                            "error",
                            error.into(),
                        ));
                        // Automatically retry with capped exponential backoff + jitter
                        // for BOTH visible and background catalog screens.
                        this.execute_recovery_actions(follow_ups, cx);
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
        self.reconcile_compacting_sessions(&snapshot.status.compacting_sessions);
        self.pending_questions.clear();
        self.question_selected.clear();
        self.sessions = snapshot.bootstrap.sessions;
        self.apply_recent_roots(snapshot.bootstrap.recent_roots, cx);
        if self.navigation_only {
            self.project_root = snapshot.bootstrap.project_root;
            self.refresh_project_caption(cx);
        }
        self.handle_service_events(snapshot.bootstrap.questions, cx);
        if self.selection_generation == selection {
            if let Some(detail) = snapshot.selected {
                self.snapshot_revision = detail.timeline_revision;
                let session_id = detail.session.id.clone();
                let queue_items = detail.queue.items;
                self.set_active_session(detail.session, detail.timeline, HashMap::new(), cx);
                self.set_queue(queue_items.clone());
                self.reconcile_queue_edit_after_snapshot(&session_id, &queue_items, cx);
            } else if let Some(deleted) = self.selected_session.clone() {
                // The selected task was deleted while this client was away.
                // Preserve any unsent composer draft before moving to a clean
                // new task so user text is never silently lost.
                let unsent = self
                    .composer_text(cx)
                    .filter(|text| !text.trim().is_empty());
                self.settings_store.remove_task(&deleted);
                self.compacting_sessions.remove(&deleted);
                self.discard_session_draft(&deleted, cx);
                self.new_session(cx);
                if let Some(text) = unsent {
                    self.remember_prompt(&text);
                    self.fill_empty_composer(&text, cx);
                }
            }
        }
        self.sync_sidebar(cx);
        if self.draft {
            self.refresh_draft_mcp(cx);
        }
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
                self.recovery.on_host_reconnecting();
                self.sync_host_recovery_from_supervisor();
                self.host_recovery.events = None;
                self.settings_store.on_disconnected();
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
                self.begin_navigation();
                self.runtime_error_reason = None;
                // Recovery runs by itself: the header spinner shows it.
                self.runtime_error = None;
                cx.emit(NavigationChanged);
                return true;
            }
            AgentServiceEvent::HostReconnected => {
                let actions = self.recovery.on_host_reconnected();
                self.execute_recovery_actions(actions, cx);
                return true;
            }
            AgentServiceEvent::RemoteAccessEnded(reason) => {
                self.recovery.on_remote_access_ended(reason.clone());
                self.sync_host_recovery_from_supervisor();
                self.host_recovery.events = None;
                self.settings_store.on_disconnected();
                self.runtime_error_reason = Some(reason.clone());
                self.runtime_error = Some(reason.into());
                cx.emit(NavigationChanged);
                return true;
            }
            AgentServiceEvent::HostDisconnected => {
                if self.recovery.is_terminal_ended() {
                    return true;
                }
                // Non-terminal outage notice: transport keeps retrying in the
                // background and auto-recovers as soon as `HostReconnected` arrives.
                self.recovery.on_host_disconnected();
                self.sync_host_recovery_from_supervisor();
                self.host_recovery.events = None;
                self.settings_store.on_disconnected();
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
                // Reconcile compaction activity BEFORE the active-runs early
                // return so manual `/compact` state transitions are never dropped.
                let compacting_changed =
                    self.reconcile_compacting_sessions(&status.compacting_sessions);
                // The status snapshot is authoritative for active runs; one
                // that repeats the known state changes nothing. A snapshot
                // raced with a terminal event must not resurrect that run.
                status
                    .active_runs
                    .retain(|_, run_id| !self.finished_runs.contains(run_id));
                if self.active_runs == status.active_runs {
                    return compacting_changed;
                }
                // A status-driven run end can leave a thought at the tail
                // without a separate terminal event.
                let finalize_thinking = self.selected_session.as_ref().is_some_and(|session| {
                    self.active_runs.contains_key(session)
                        && !status.active_runs.contains_key(session)
                });
                self.active_runs = status.active_runs;
                if finalize_thinking && let Some(last) = self.timeline.len().checked_sub(1) {
                    self.maybe_summarize_thinking(last, cx);
                }
                // Run membership decides the inbox sections: a task woken
                // from elsewhere moves the moment the snapshot lands.
                self.sync_sidebar(cx);
            }
            AgentServiceEvent::SessionCreated(session) => {
                return self.upsert_session(session, cx);
            }
            AgentServiceEvent::SessionUpdated { session, .. } => {
                return self.upsert_session(session, cx);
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

    /// Drop every queued question of a session whose run ended, keeping
    /// approval cards raised by background subagents that outlive the turn.
    fn clear_session_questions(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let showing_removed = self.current_question().is_some_and(|current| {
            current.session_id == session_id && !is_subagent_permission(current)
        });
        let before = self.pending_questions.len();
        self.pending_questions.retain(|question| {
            question.session_id != session_id || is_subagent_permission(question)
        });
        if self.pending_questions.len() != before {
            if self.is_selected(session_id) && showing_removed {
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
            AgentRunEvent::Compacting => {
                return self.compacting_sessions.insert(session_id.to_string());
            }
            AgentRunEvent::Compacted => {
                return self.compacting_sessions.remove(session_id);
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
        self.refresh_fast_mode_ui();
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
        let winter = if empty {
            crate::ui::christmas::scene(false, window, cx)
        } else {
            None
        };
        let (sky, snow_control) = winter.map(|scene| (scene.backdrop, scene.control)).unzip();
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
                            .children(sky)
                            .child(
                                // The header is the window's title bar; a wheel
                                // over it scrolls nothing.
                                self.render_header(
                                    sidebar_expansion,
                                    snow_control.flatten(),
                                    window,
                                    cx,
                                )
                                .on_scroll(|_, _, cx| cx.stop_propagation()),
                            )
                            .child(
                                div()
                                    .debug_selector(|| "task-content".to_string())
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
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
                                    theme::on_scrim(),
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

/// Screen readers skip plain text, so the privacy note is static text with an id.
fn empty_private_note(text: SharedString) -> gpui::Text {
    gpui::text!(id = "empty-private", text)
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
            // The worn material's metal, under the rail, the list and the
            // footer, which leave their own backgrounds clear over it.
            .children(theme::sheet(px(0.), titlebar::page_height(window, cx)))
            // Clip only during motion: settled sidebar menus may extend
            // into the content pane as before.
            .when(expansion > 0. && expansion < 1., |column| {
                column.overflow_hidden()
            })
            .when(expansion < 1., |column| {
                column.child(self.render_sidebar_rail(cx))
            })
            .when(expansion > 0., |column| {
                // Keep the task list height fixed while the whole column fades.
                let invitation = self.holiday_notice(chrono::Local::now().date_naive(), cx);
                column.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .w(SIDEBAR_WIDTH)
                        .h_full()
                        .opacity(expansion)
                        .flex()
                        .flex_col()
                        // Fixed bounds keep labels from wrapping as the
                        // outer column narrows; settled frames stay cached.
                        .child(embed_cached_view(
                            self.sidebar.clone(),
                            gpui::StyleRefinement::default()
                                .w(SIDEBAR_WIDTH)
                                .flex_1()
                                .min_h_0(),
                            window.is_a11y_active(),
                        ))
                        .children(invitation)
                        .child(div().h(SIDEBAR_FOOTER_HEIGHT).flex_none()),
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
                .tab_index(if expanded { 9 } else { 8 })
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
            .tab_index(if stacked { 9 } else { 8 })
            .on_key_down(Self::sidebar_button_key_down)
            .when(open && !inline, |button| {
                button.bg(gpui::rgb(theme::bg_sidebar_row_hover()))
            })
            .child(if expanded && crate::ui::christmas::active() {
                icon("bauble", px(18.), theme::status_error())
            } else {
                icon("settings", px(16.), theme::text_secondary())
            })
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
        let height = titlebar::page_height(window, cx);
        let footer_height = if stacked {
            SIDEBAR_FOOTER_STACKED_HEIGHT
        } else {
            SIDEBAR_FOOTER_HEIGHT
        };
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
            .h(footer_height)
            .px_2()
            .py(px(6.))
            .border_t_1()
            .border_color(gpui::rgb(theme::border_subtle()))
            .bg(gpui::rgb(theme::bg_sidebar()))
            // Over a sheet, the footer still hides the rows scrolling under
            // it, with its own piece of the metal lined up with the rest:
            // its content starts under the top border.
            .children(theme::sheet(height - footer_height + px(1.), height))
            // A material may engrave the line: a cut, with light under it.
            .when_some(theme::groove(), |footer, (line, light)| {
                footer.border_color(line).child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(px(1.))
                        .bg(light),
                )
            })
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
                .when(!theme::sheet_worn(), |rail| {
                    rail.bg(gpui::rgb(theme::bg_sidebar()))
                }),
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
                    .when(!theme::sheet_worn(), |bar| {
                        bar.bg(gpui::rgb(theme::bg_sidebar()))
                    }),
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
                    .children(crate::ui::christmas::tree(window))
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
                        .child(empty_private_note(tr("chat-empty-private"))),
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

    /// Replace the session's MCP servers and the enabled count the
    /// composer chip shows.
    fn set_session_mcp(&mut self, servers: Vec<AgentSessionMcpServer>) {
        self.mcp_enabled_count = servers.iter().filter(|server| server.enabled).count();
        self.session_mcp = servers;
        self.refresh_integrations_on_names();
    }

    fn refresh_integrations_on_names(&mut self) {
        self.integrations_on_names = self
            .session_mcp
            .iter()
            .filter(|server| server.enabled)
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

/// Whether a pending question is an approval card raised by a Maple subagent
/// or an external CLI agent rather than the parent task's own tool call.
fn is_subagent_permission(question: &PendingQuestion) -> bool {
    question
        .questions
        .first()
        .and_then(|item| item.permission.as_ref())
        .is_some_and(|permission| permission.subagent.is_some() || permission.call_id.is_none())
}

/// Section heading in the sidebar.
fn section_label(text: impl Into<SharedString>) -> Div {
    let text: SharedString = text.into();
    div()
        .text_sm()
        .text_color(gpui::rgb(theme::text_muted()))
        .child(text)
}
