//! The task sidebar: an entity of its own, so it renders only when its
//! state changes and the screen embeds it as a cached view.
//!
//! The screen pushes what the sidebar shows (sessions, the selection,
//! which tasks run or finished unread, the recent roots) through the
//! setters below; the sidebar owns everything else: the list, its
//! sections, the search, menus, renames, and its Application-Vim row
//! targets. It talks back through [`SidebarEvent`], never by updating
//! the screen from inside one of its own updates, so nothing re-enters.
//! Clicks that need the window (new task, settings, collapse) call the
//! screen directly from plain closures, which run outside any update.

#[path = "sidebar_catalog.rs"]
mod catalog;
#[path = "sidebar_computers.rs"]
mod computers;
#[path = "sidebar_ordering.rs"]
mod ordering;
#[path = "sidebar_paging.rs"]
mod paging;
#[path = "sidebar_prefix.rs"]
mod prefix;
#[path = "sidebar_selection.rs"]
mod selection;
use super::computers::{
    Computer, Destination, Navigate, ProjectRenameRequest, ProjectTarget, TaskAction,
    TaskActionRequest,
};
use crate::ui::motion::HoverBg as _;
use crate::ui::task::Failure as UiFailure;
use computers::{ComputerPages, OtherTask};
use paging::{PageKind, SidebarPages};

pub(super) fn project_from_summary(
    project: maple_agent::store::ProjectSummary,
) -> RecentProjectRoot {
    RecentProjectRoot {
        name: project
            .display_name
            .unwrap_or_else(|| remote_root_display_name(&project.root)),
        path: project.root,
        last_used_ms: u128::try_from(project.last_used_ms).unwrap_or_default(),
        is_default_workspace: project.is_default_workspace,
        name_revision: project.name_revision,
    }
}

pub(super) fn bootstrap_projects(
    projects: Vec<maple_agent::store::ProjectSummary>,
    default_project: Option<maple_agent::store::ProjectSummary>,
) -> Vec<RecentProjectRoot> {
    let mut roots = projects
        .into_iter()
        .map(project_from_summary)
        .collect::<Vec<_>>();
    if let Some(default_project) = default_project
        && !roots.iter().any(|root| root.path == default_project.root)
    {
        roots.push(project_from_summary(default_project));
    }
    roots
}

/// Browsing belongs to the desktop window; conversations belong to computers.
/// Carry this small view state when swapping the per-computer chat screens.
pub(crate) struct BrowseState {
    search: String,
    view: SidebarView,
    collapsed_projects: HashSet<ProjectTarget>,
    collapsed_computers: HashSet<Option<String>>,
    archived_expanded: bool,
    scroll: gpui::ListOffset,
    /// Application Vim's row. Other computers' sidebars name a task by its
    /// computer, so it travels in that form.
    vim_selected: Option<SidebarTarget>,
    selected_tasks: HashSet<SidebarItemKey>,
    selection_anchor: Option<SidebarItemKey>,
    catalog: catalog::Catalog,
    computers: computers::ComputerBrowseState,
}

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui::{
    AnyElement, AppContext, Context, Div, Entity, EventEmitter, Focusable, SharedString,
    Subscription, Task, WeakEntity, Window, div, prelude::*, px,
};
use maple_agent::agent::{
    AgentProjectTrustStatus, AgentSessionSummary, AgentTaskState, RecentProjectRoot,
};

use super::commands::ChatCommand;
use super::navigation::SidebarTarget;
use super::{ChatScreen, section_label};
use crate::backend::AgentBackend;
use crate::settings::{SidebarGroup, SidebarItemKey, SidebarOrder, SidebarSort, SidebarView};
use crate::ui::i18n::{MessageCache, UiText, tr, tr_args};
use crate::ui::icons::{icon, wordmark};
use crate::ui::morph_text::morph_text;
use crate::ui::motion;
use crate::ui::popup::{Menu, MenuItem, Placement, Popup};
use crate::ui::text_input::TextInput;
use crate::ui::theme;
use crate::ui::titlebar;
use crate::ui::widgets;

const SEARCH_ROW_RADIUS: gpui::Pixels = px(6.);

/// Corner radius of a sidebar row's hover and selected highlight.
const ROW_RADIUS: gpui::Pixels = px(6.);

/// How far a cut-off task title fades into its row.
const ROW_FADE: gpui::Pixels = px(20.);

/// Geometry shared by the expanded wordmark row and the collapsed mark.
pub(super) const WORDMARK_LEFT: gpui::Pixels = px(16.);
pub(super) const WORDMARK_HEIGHT: gpui::Pixels = px(16.);
pub(super) const TOP_ROW_GUTTER: gpui::Pixels = px(12.);

pub(super) fn session_from_summary(
    summary: &maple_agent::store::TaskSummary,
) -> AgentSessionSummary {
    AgentSessionSummary {
        id: summary.uuid.clone(),
        title: summary.title.clone(),
        project_root: summary.project_root.clone(),
        created_ms: summary.created_ms,
        updated_ms: summary.updated_ms,
        message_count: usize::try_from(summary.message_count).unwrap_or(usize::MAX),
        model: summary.model.clone(),
        thinking_level: summary
            .thinking_level
            .as_deref()
            .and_then(maple_agent::agent::ThinkingLevel::parse),
        web_enabled: summary.web_enabled,
        permission_mode: maple_agent::agent::AgentPermissionMode::from_saved(
            summary.permission_mode.as_deref(),
        ),
        state: match summary.state.as_str() {
            "settled" => AgentTaskState::Settled,
            "archived" => AgentTaskState::Archived,
            _ => AgentTaskState::Active,
        },
        acp: summary.kind == "acp",
        config_revision: summary.config_revision,
    }
}

/// What the sidebar asks the screen to do.
#[derive(Clone, Debug)]
pub(super) enum SidebarEvent {
    PagesReady {
        sessions: Vec<AgentSessionSummary>,
        generation: u64,
    },
    ProjectsReady {
        roots: Vec<RecentProjectRoot>,
    },
    Navigate(Navigate),
    RenameProject(ProjectRenameRequest),
    TaskAction(TaskActionRequest),
    ConfirmTaskDelete {
        target: SidebarItemKey,
        title: String,
    },
    ConfirmTasksDelete {
        targets: Vec<SidebarItemKey>,
    },
    PreferencesChanged,
    ProjectsChanged(Vec<RecentProjectRoot>),
    /// Show a task.
    Select(String),
    /// A session changed on the backend (a rename); the screen owns the
    /// canonical list and pushes it back.
    SessionChanged(AgentSessionSummary),
    /// Move a task between active, settled, and archived. The runtime
    /// owns the state; its updated record moves the row.
    SetState {
        session_id: String,
        state: AgentTaskState,
    },
    /// Delete a task for good; the screen confirms first.
    DeleteTask(String),
    /// Remove a project; the screen confirms first.
    RemoveRoot(String),
    /// Trust or untrust a project.
    SetTrust {
        path: String,
        trusted: bool,
    },
    /// Open the folder picker for a new project.
    ChooseProject,
    /// Something to tell the user.
    Notice(UiText),
}

/// Activity a task row indicates beside its title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SessionActivity {
    /// A question waits for the user's answer.
    NeedsYou,
    Running,
    /// The last run failed and the task was not opened since.
    Failed,
    CompletedUnread,
}

/// Which tasks wait on the user, run, or ended while nobody watched. The
/// screen owns these sets and pushes them together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct TaskActivity {
    pub(crate) running: HashSet<String>,
    /// Tasks with a question waiting for an answer.
    pub(crate) waiting: HashSet<String>,
    pub(crate) failed: HashSet<String>,
    pub(crate) unread: HashSet<String>,
}

impl TaskActivity {
    /// What a task's row shows. A question outranks the run it paused,
    /// and a run outranks how the previous one ended.
    pub(super) fn of(&self, session_id: &str) -> Option<SessionActivity> {
        if self.waiting.contains(session_id) {
            Some(SessionActivity::NeedsYou)
        } else if self.running.contains(session_id) {
            Some(SessionActivity::Running)
        } else if self.failed.contains(session_id) {
            Some(SessionActivity::Failed)
        } else if self.unread.contains(session_id) {
            Some(SessionActivity::CompletedUnread)
        } else {
            None
        }
    }
}

/// What an inline rename edits.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RenameTarget {
    Task(String),
    OtherTask(Arc<SidebarItemKey>),
    Project(ProjectTarget),
}

#[derive(Clone)]
enum TaskTarget {
    Own(Arc<str>),
    Other(Arc<SidebarItemKey>),
}

impl TaskTarget {
    fn rename_target(&self) -> RenameTarget {
        match self {
            Self::Own(id) => RenameTarget::Task(id.to_string()),
            Self::Other(target) => RenameTarget::OtherTask(target.clone()),
        }
    }

    fn popup_key(&self) -> SidebarPopup {
        match self {
            Self::Own(id) => SidebarPopup::Task(id.clone()),
            Self::Other(target) => SidebarPopup::OtherTask(target.clone()),
        }
    }
}

/// Strings and element ids one sidebar task row shows, built when the
/// session list changes instead of on every frame.
pub(super) struct SidebarRow {
    pub(super) id: Arc<str>,
    selection_key: Arc<SidebarItemKey>,
    selection_id: SharedString,
    pub(super) element_id: SharedString,
    /// Hover group that reveals the row's action buttons.
    pub(super) group: SharedString,
    pub(super) rename_id: SharedString,
    /// The hover button that moves the task one rung along
    /// active, settled, archived, deleted.
    pub(super) step_id: SharedString,
    /// Animation id of the running indicator.
    pub(super) spinner_id: SharedString,
    pub(super) pin_id: SharedString,
    pub(super) menu_id: SharedString,
    /// Id of the overflow-menu panel itself.
    pub(super) menu_panel_id: SharedString,
    pub(super) menu_rename_id: SharedString,
    pub(super) menu_pin_id: SharedString,
    pub(super) menu_settle_id: SharedString,
    pub(super) menu_archive_id: SharedString,
    pub(super) menu_delete_id: SharedString,
    pub(super) menu_reopen_id: SharedString,
    /// The title on one line (see [`one_line`]).
    pub(super) title: SharedString,
    /// Display name of the task's project on one line.
    pub(super) project_name: SharedString,
    connection_name: SharedString,
    metadata: SharedString,
    /// Lower-cased title, matched against the sidebar filter.
    pub(super) search: String,
}

impl SidebarRow {
    fn build(
        session: &AgentSessionSummary,
        project_name: &str,
        connection: &str,
        computer: Option<String>,
    ) -> Self {
        let selection_key = Arc::new(SidebarItemKey {
            computer,
            id: session.id.clone(),
        });
        Self::build_scoped(
            session,
            project_name,
            connection,
            selection_key,
            &session.id,
        )
    }

    fn build_scoped(
        session: &AgentSessionSummary,
        project_name: &str,
        connection: &str,
        selection_key: Arc<SidebarItemKey>,
        id: &str,
    ) -> Self {
        Self {
            id: Arc::from(session.id.as_str()),
            selection_key,
            selection_id: SharedString::from(format!("select-session-{id}")),
            element_id: SharedString::from(format!("session-{id}")),
            group: SharedString::from(format!("task-row-{id}")),
            rename_id: SharedString::from(format!("rename-session-{id}")),
            step_id: SharedString::from(format!("step-session-{id}")),
            spinner_id: SharedString::from(format!("spinner-session-{id}")),
            pin_id: SharedString::from(format!("pin-session-{id}")),
            menu_id: SharedString::from(format!("menu-session-{id}")),
            menu_panel_id: SharedString::from(format!("task-menu-{id}")),
            menu_rename_id: SharedString::from(format!("rename-task-{id}")),
            menu_pin_id: SharedString::from(format!("pin-task-{id}")),
            menu_settle_id: SharedString::from(format!("settle-task-{id}")),
            menu_archive_id: SharedString::from(format!("archive-task-{id}")),
            menu_delete_id: SharedString::from(format!("delete-task-{id}")),
            menu_reopen_id: SharedString::from(format!("reopen-task-{id}")),
            title: one_line(&session.title),
            project_name: one_line(project_name),
            connection_name: connection.to_owned().into(),
            metadata: one_line(&if connection.is_empty() {
                project_name.to_owned()
            } else {
                format!("{project_name} · {connection}")
            }),
            search: session.title.to_lowercase(),
        }
    }

    /// Preserve raw-title identity when line breaks are flattened.
    fn built_from(&self, title: &str) -> bool {
        if title.contains(['\r', '\n']) {
            self.search == title.to_lowercase() && *self.title == *one_line(title)
        } else {
            !self.search.contains(['\r', '\n']) && *self.title == *title
        }
    }
}

// Folder tasks start at the header's name, after its icon and gap.
const FOLDER_HEADER_PADDING: gpui::Rems = gpui::rems(1.);
const FOLDER_HEADER_GAP: gpui::Rems = gpui::rems(0.5);
const FOLDER_ICON_SIZE: gpui::Pixels = px(16.);

/// A task row's width: the sidebar's, less the row's margin each side.
fn task_row_width(window: &Window) -> gpui::Pixels {
    super::SIDEBAR_WIDTH - gpui::rems(1.).to_pixels(window.rem_size())
}

/// The room a pinned row's pin keeps at its end, clear of the hover strip.
const PIN_SLOT: gpui::Pixels = px(26.);

/// Task titles share the project-name column, regardless of their computer or state.
fn task_row_padding(window: &Window) -> gpui::Pixels {
    (FOLDER_HEADER_PADDING + FOLDER_HEADER_GAP - gpui::rems(0.5)).to_pixels(window.rem_size())
        + FOLDER_ICON_SIZE
}

/// The sidebar's popup menus. One is open at a time; a project's own menu
/// uses the project row's own popup (see `Sidebar::project_popup`).
#[derive(Clone, Debug, PartialEq, Eq)]
enum SidebarPopup {
    /// The sidebar grouping and sorting menu.
    View,
    /// Choose which computer owns a new project.
    NewProject,
    /// A task row's overflow menu, by the row's shared id.
    Task(Arc<str>),
    OtherTask(Arc<SidebarItemKey>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewSubmenu {
    Group,
    Sort,
}

/// One row of the virtualized sidebar list, in display order. Rebuilt
/// with the sections and when a section folds; the list builds only the
/// rows on screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SidebarEntry {
    ComputerProject(usize),
    OtherTask(usize),
    Computer(usize),
    ComputerMore(usize),
    LoadMore(PageKind),
    NewTask,
    Search,
    /// The sidebar header above the grouped tasks.
    ProjectsHeader,
    /// A section label, shown only when the section has rows.
    SectionLabel(SidebarSection),
    Task(SidebarTaskEntry),
    /// An expanded folder whose non-archived task coverage is complete and empty.
    ProjectEmpty(usize),
    ArchivedHeader,
    /// Placeholder row when no task row is listed.
    Empty(SidebarEmpty),
}

/// A task row: its index into `sessions` plus the section flags the
/// rebuild already decided, so render never re-derives them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SidebarTaskEntry {
    pub(super) session: usize,
    pub(super) pinned: bool,
    pub(super) settled: bool,
    pub(super) archived: bool,
}

/// Section spacing belongs to the visible list, not to a task's active computer.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct RowSpacing {
    before: bool,
    after: bool,
}

/// Where a task sits on the ladder active, settled, archived, deleted.
/// The hover button steps one rung forward; the overflow menu reaches
/// every later rung and comes back only to active. The pinned section
/// is a view of active tasks, not a rung of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskRung {
    Active,
    Settled,
    Archived,
}

/// Where a menu item or the hover button sends a task.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskMove {
    Active,
    Settled,
    Archived,
    Deleted,
}

/// The one-rung-forward move of a task: the hover button's icon and
/// short label.
pub(super) struct TaskStep {
    pub(super) icon: &'static str,
    pub(super) row_label: &'static str,
}

impl TaskRung {
    pub(super) fn of(task: SidebarTaskEntry) -> Self {
        if task.archived {
            Self::Archived
        } else if task.settled {
            Self::Settled
        } else {
            Self::Active
        }
    }

    /// The rung after this one.
    pub(super) fn next(self) -> TaskMove {
        match self {
            Self::Active => TaskMove::Settled,
            Self::Settled => TaskMove::Archived,
            Self::Archived => TaskMove::Deleted,
        }
    }

    pub(super) fn step(self) -> TaskStep {
        match self {
            Self::Active => TaskStep {
                icon: "check",
                row_label: "chat-settle",
            },
            Self::Settled => TaskStep {
                icon: "archive",
                row_label: "chat-archive",
            },
            Self::Archived => TaskStep {
                icon: "trash-2",
                row_label: "chat-delete",
            },
        }
    }
}

/// Why the task list has no rows to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SidebarEmpty {
    /// The search filter matched nothing.
    NoMatches,
}

/// A named section of the task list: pinned tasks, then the sections of
/// the chosen grouping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum SidebarSection {
    Pinned,
    Active,
    Settled,
    /// One flat list of tasks in the selected order.
    List,
    /// A project's tasks, by index into the cached project rows.
    Project(usize),
}

/// Hover follows section membership across independently rendered list rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SidebarHoverSection {
    Projects,
    Computer(usize),
    Section(SidebarSection),
    Archived,
}

impl SidebarSection {
    pub(super) fn label(self) -> SharedString {
        tr(match self {
            Self::Pinned => "chat-pinned",
            Self::Active => "chat-active",
            Self::Settled => "chat-settled",
            Self::List | Self::Project(_) => "chat-tasks",
        })
    }

    pub(super) fn element_id(self) -> &'static str {
        match self {
            Self::Pinned => "section-toggle-pinned",
            Self::Active => "section-toggle-active",
            Self::Settled => "section-toggle-settled",
            Self::List => "section-toggle-tasks",
            Self::Project(_) => "section-toggle-tasks",
        }
    }
}

type MenuAction = Box<dyn Fn(&mut Sidebar, &mut Context<Sidebar>)>;

/// One action of a sidebar overflow menu, as the task and project menus
/// list them.
struct SidebarMenuItem {
    id: SharedString,
    icon: &'static str,
    label: &'static str,
    on_click: MenuAction,
}

/// Ordinary task actions, workflow changes and deletion occupy separate groups.
struct TaskMenuItems {
    actions: Vec<SidebarMenuItem>,
    workflow: Vec<SidebarMenuItem>,
    delete: SidebarMenuItem,
}

/// Destructive project actions are rendered in their own popup section.
struct ProjectMenuItems {
    actions: Vec<SidebarMenuItem>,
    ordering: Vec<SidebarMenuItem>,
    remove: Option<SidebarMenuItem>,
}

/// A project header and its actions: the root
/// path, its display name, and the element ids its rows and menus use.
/// Built when the sections rebuild, never per frame.
pub(super) struct ProjectRow {
    target: ProjectTarget,
    root: String,
    name: SharedString,
    /// Hover group shared by the project header and its actions.
    row_group: SharedString,
    menu_id: SharedString,
    folder_id: SharedString,
    new_task_id: SharedString,
    new_task_label: SharedString,
    empty_id: SharedString,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum SidebarDragItem {
    Project(ProjectTarget),
    Connection(Option<String>),
    Task(SidebarItemKey),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum TaskGroup {
    Project(ProjectTarget),
    Status(bool),
    List,
    Pinned,
    Archived,
}

#[derive(Clone, Default)]
struct ReorderRow {
    project: Option<ProjectTarget>,
    connection: Option<Option<String>>,
    task: Option<SidebarItemKey>,
    task_group: Option<TaskGroup>,
}

#[derive(Clone, PartialEq, Eq)]
struct SidebarDrop {
    target: SidebarDragItem,
    after: bool,
    hover_row: usize,
    line_row: usize,
}

#[derive(Clone)]
struct SidebarDrag {
    sidebar: gpui::EntityId,
    item: SidebarDragItem,
    group: Option<TaskGroup>,
    name: SharedString,
    icon: &'static str,
}

impl Render for SidebarDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_2()
            .px_3()
            .py_1()
            .rounded(ROW_RADIUS)
            .bg(gpui::rgb(theme::bg_sidebar_row_hover()))
            .text_sm()
            .text_color(gpui::rgb(theme::text_sidebar()))
            .child(icon(self.icon, FOLDER_ICON_SIZE, theme::text_secondary()))
            .child(self.name.clone())
    }
}

pub(super) struct Sidebar {
    locale: unic_langid::LanguageIdentifier,
    messages: MessageCache,
    pages: SidebarPages,
    group_pages: ComputerPages,
    computers: Arc<Vec<Computer>>,
    computer_projects: Vec<ProjectRow>,
    other_tasks: Vec<OtherTask>,
    computer_archived_count: usize,
    backend: Arc<AgentBackend>,
    user_id: String,
    chat: WeakEntity<ChatScreen>,
    // What the screen pushes in.
    sessions: Vec<AgentSessionSummary>,
    selected: Option<String>,
    selected_tasks: HashSet<SidebarItemKey>,
    selection_anchor: Option<SidebarItemKey>,
    activity: TaskActivity,
    recent_roots: Vec<String>,
    application_vim_enabled: bool,
    /// Application Vim's region is the sidebar, so rows show its
    /// selection.
    vim_active: bool,
    // The list and its sections.
    list: gpui::ListState,
    entries: Vec<SidebarEntry>,
    reorder_rows: Vec<ReorderRow>,
    drag_ranges: HashMap<SidebarDragItem, (usize, usize)>,
    dragging: bool,
    drop_target: Option<SidebarDrop>,
    row_spacing: Vec<RowSpacing>,
    entry_sections: Vec<Option<SidebarHoverSection>>,
    hovered_section: Option<SidebarHoverSection>,
    hovered_entry: Option<usize>,
    hover_scroll_top: gpui::ListOffset,
    rows: Vec<SidebarRow>,
    pinned_rows: Vec<usize>,
    /// The grouping's sections under the Projects header, in display
    /// order.
    sections: Vec<(SidebarSection, Vec<usize>)>,
    archived_rows: Vec<usize>,
    /// Folded sections other than folders, which fold by root below.
    collapsed: HashSet<SidebarSection>,
    collapsed_projects: HashSet<ProjectTarget>,
    collapsed_computers: HashSet<Option<String>>,
    /// Whether the list under the Projects header shows.
    projects_expanded: bool,
    archived_expanded: bool,
    view: SidebarView,
    order: SidebarOrder,
    order_loaded: bool,
    order_loading: bool,
    /// The saved-order request, kept apart from `bridged_tasks` so a test
    /// fixture can cancel it alone.
    order_request: Option<Task<()>>,
    manual_catalog: catalog::Catalog,
    task_ranks: HashMap<Option<String>, HashMap<String, usize>>,
    pinned_task_ranks: HashMap<Option<String>, HashMap<String, usize>>,
    order_query_dirty: bool,
    project_ranks: HashMap<Option<String>, HashMap<String, usize>>,
    project_roots: Vec<ProjectRow>,
    computer_project_roots: Vec<Vec<ProjectRow>>,
    project_filter: Option<String>,
    // Menus.
    popup: Popup<Sidebar, SidebarPopup>,
    /// A project's overflow menu, keyed by execution computer and path.
    project_popup: Popup<Sidebar, ProjectTarget>,
    project_menu_at: Option<gpui::Point<gpui::Pixels>>,
    view_popup: Popup<Sidebar, ViewSubmenu>,
    /// Trust status of the project whose menu is open, once it loads.
    menu_trust: Option<AgentProjectTrustStatus>,
    // Search and rename.
    filter: String,
    search_input: Entity<TextInput>,
    search_visible: bool,
    search_pointer_dismissal_pending: bool,
    search_focus_out: Option<Subscription>,
    rename: Option<RenameTarget>,
    rename_input: Option<Entity<TextInput>>,
    rename_focus_pending: bool,
    /// Commits a task's rename when its field loses focus, the way a
    /// click anywhere else ends one in a native list.
    rename_focus_out: Option<Subscription>,
    /// Task renames sent to the backend, for tests.
    #[cfg(test)]
    renames_sent: Vec<(String, String)>,
    // Persisted in the app settings.
    pinned_tasks: Vec<String>,
    /// Latest owner metadata seen per path, independent of current membership.
    /// A late list can omit a newly restored project without erasing its revision.
    /// This cache is scoped to this account/computer view, never UI settings.
    project_metadata: HashMap<String, RecentProjectRoot>,
    /// Owner labels returned with loaded task pages, before that project's
    /// revisioned metadata page has been requested. Never a settings override.
    task_project_labels: HashMap<String, String>,
    /// Explicit removals survive page refreshes until an owner reply lists or
    /// selects that project again. Cached task rows cannot recreate membership.
    removed_projects: HashSet<String>,
    pending_project_names: HashMap<ProjectTarget, String>,
    // Application Vim's view of the rows.
    vim_selected: Option<SidebarTarget>,
    vim_by_row: Vec<Option<SidebarTarget>>,
    vim_order: Vec<SidebarTarget>,
    /// Tasks bridging backend futures; dropped on this thread.
    bridged_tasks: RefCell<Vec<Task<()>>>,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl ProjectTarget {
    fn element_id(&self, prefix: &str) -> SharedString {
        match &self.computer {
            Some(computer) => format!("{prefix}-computer-{computer}-{}", self.path).into(),
            None => format!("{prefix}-{}", self.path).into(),
        }
    }
}

impl ProjectRow {
    fn new(target: ProjectTarget, name: SharedString) -> Self {
        Self {
            root: target.path.clone(),
            row_group: target.element_id("project-row"),
            menu_id: target.element_id("menu-project"),
            folder_id: target.element_id("folder"),
            new_task_id: target.element_id("new-task-in"),
            new_task_label: tr_args("chat-new-task-in", [("name", name.to_string().into())]),
            empty_id: target.element_id("folder-empty"),
            target,
            name,
        }
    }
}

impl Sidebar {
    fn project_target(&self, path: &str) -> ProjectTarget {
        ProjectTarget {
            computer: self.backend.remote_host().map(str::to_owned),
            path: path.to_owned(),
        }
    }

    fn project_name(&self, target: &ProjectTarget) -> String {
        if target.computer.as_deref() == self.backend.remote_host() {
            return self.root_name(&target.path);
        }
        self.pending_project_names
            .get(target)
            .cloned()
            .or_else(|| {
                self.computers
                    .iter()
                    .find(|computer| computer.key == target.computer)
                    .and_then(|computer| {
                        computer
                            .projects
                            .iter()
                            .find(|project| project.path == target.path)
                    })
                    .map(|project| project.label.to_string())
            })
            .unwrap_or_else(|| remote_root_display_name(&target.path))
    }

    fn rebuild_computer_project_roots(&mut self) {
        self.computer_project_roots = self
            .computers
            .iter()
            .map(|computer| {
                if let Some(projects) = self.group_pages.project_summaries(&computer.key) {
                    projects
                        .iter()
                        .map(|project| {
                            let target = ProjectTarget {
                                computer: computer.key.clone(),
                                path: project.root.clone(),
                            };
                            ProjectRow::new(
                                target,
                                self.computer_project_name(computer, project).into(),
                            )
                        })
                        .collect()
                } else {
                    computer
                        .projects
                        .iter()
                        .map(|project| {
                            let target = ProjectTarget {
                                computer: computer.key.clone(),
                                path: project.path.clone(),
                            };
                            let name = self.project_name(&target).into();
                            ProjectRow::new(target, name)
                        })
                        .collect()
                }
            })
            .collect();
    }

    pub(super) fn finish_project_rename(
        &mut self,
        target: ProjectTarget,
        result: Result<(), UiText>,
        cx: &mut Context<Self>,
    ) {
        self.pending_project_names.remove(&target);
        if let Err(message) = result {
            cx.emit(SidebarEvent::Notice(message));
        }
        self.rebuild_sections();
        cx.emit(SidebarEvent::PreferencesChanged);
        cx.notify();
    }

    pub(crate) fn browse_state(&self, cx: &gpui::App) -> BrowseState {
        BrowseState {
            search: self.search_input.read(cx).text(),
            view: self.view,
            collapsed_projects: self.collapsed_projects.clone(),
            collapsed_computers: self.collapsed_computers.clone(),
            archived_expanded: self.archived_expanded,
            scroll: self.list.logical_scroll_top(),
            vim_selected: self.vim_selected.clone().map(|target| match target {
                SidebarTarget::Task(id) => SidebarTarget::Computer(Navigate {
                    computer: self.backend.remote_host().map(str::to_owned),
                    destination: Destination::Task(id),
                }),
                target => target,
            }),
            selected_tasks: self.selected_tasks.clone(),
            selection_anchor: self.selection_anchor.clone(),
            catalog: self.manual_catalog.clone(),
            computers: self.computer_browse_state(),
        }
    }

    pub(crate) fn restore_browse_state(&mut self, state: BrowseState, cx: &mut Context<Self>) {
        if state.computers.user_id != self.user_id {
            return;
        }
        self.manual_catalog = state.catalog;
        self.selected_tasks = state.selected_tasks;
        self.selection_anchor = state.selection_anchor;
        let mut sort_changed = self.order_query_dirty || self.view.sort != state.view.sort;
        self.view = state.view;
        self.collapsed_projects = state.collapsed_projects;
        self.collapsed_computers = state.collapsed_computers;
        if let Some(order) = crate::settings::cached_sidebar_order(&self.user_id) {
            sort_changed |= self.view.sort == SidebarSort::Manual
                && (self.order.tasks != order.tasks
                    || self.order.pinned_tasks != order.pinned_tasks
                    || self.order.created_before_ms != order.created_before_ms);
            self.order = order;
            self.order_loaded = true;
            self.rebuild_order_ranks();
        }
        let filter = state.search.trim().to_lowercase();
        let scope_changed = self.filter != filter
            || self.archived_expanded != state.archived_expanded
            || self.project_filter.is_some();
        self.search_input
            .update(cx, |input, cx| input.set_text(&state.search, cx));
        self.search_visible = !state.search.is_empty();
        self.filter = filter;
        self.archived_expanded = state.archived_expanded;
        // A project filter belongs to the previous execution computer.
        self.project_filter = None;
        if self.pages.enabled && scope_changed {
            self.refresh_pages(cx);
        }
        self.restore_computer_browse_state(state.computers, cx);
        if sort_changed && !scope_changed {
            self.refresh_task_order(cx);
        }
        self.rebuild_sections();
        // Stay on the row the window had, usually the task just opened
        // here. This computer's own tasks are plain task rows.
        if let Some(target) = state
            .vim_selected
            .map(|target| match target {
                SidebarTarget::Computer(Navigate {
                    computer,
                    destination: Destination::Task(id),
                }) if computer.as_deref() == self.backend.remote_host() => SidebarTarget::Task(id),
                target => target,
            })
            .filter(|target| self.vim_target_row(target).is_some())
        {
            self.vim_selected = Some(target);
        }
        self.list.scroll_to(state.scroll);
        cx.notify();
    }

    pub(super) fn new(
        backend: Arc<AgentBackend>,
        user_id: String,
        chat: WeakEntity<ChatScreen>,
        settings: &crate::settings::AppSettings,
        cx: &mut Context<Self>,
    ) -> Self {
        let remote_settings = backend.remote_host().map(|host| {
            settings
                .remote_sidebars
                .get(host)
                .cloned()
                .unwrap_or_default()
        });
        let application_vim_enabled = settings.application_vim_enabled;
        let search_chat = chat.clone();
        let search_input = cx.new(move |cx| {
            TextInput::localized("chat-search-tasks", cx)
                .with_tab_index(2)
                .application_vim(application_vim_enabled)
                .on_application_escape(move |window, cx| {
                    if let Some(chat) = search_chat.upgrade() {
                        chat.update(cx, |chat, cx| chat.focus_application_vim(window, cx));
                    }
                })
        });
        cx.observe(&search_input, |this, input, cx| {
            this.search_changed(&input, cx)
        })
        .detach();
        let list = gpui::ListState::new(0, gpui::ListAlignment::Top, px(200.));
        let sidebar = cx.weak_entity();
        list.set_scroll_handler(move |_, _, cx| {
            let sidebar = sidebar.clone();
            // ListState is still borrowed while its scroll handler runs.
            cx.defer(move |cx| {
                sidebar
                    .update(cx, |this, cx| {
                        let top = this.list.logical_scroll_top();
                        if top.item_ix != this.hover_scroll_top.item_ix
                            || top.offset_in_item != this.hover_scroll_top.offset_in_item
                        {
                            this.set_hovered_entry(None, cx);
                            this.set_drop_target(None, cx);
                        }
                    })
                    .ok();
            });
        });
        let mut sidebar = Self {
            locale: crate::ui::i18n::current_locale(),
            messages: MessageCache::default(),
            pages: SidebarPages::default(),
            group_pages: ComputerPages::default(),
            computers: Arc::new(Vec::new()),
            computer_projects: Vec::new(),
            other_tasks: Vec::new(),
            computer_archived_count: 0,
            backend,
            user_id,
            chat,
            sessions: Vec::new(),
            selected: None,
            selected_tasks: HashSet::new(),
            selection_anchor: None,
            activity: TaskActivity::default(),
            recent_roots: Vec::new(),
            application_vim_enabled,
            vim_active: false,
            list,
            entries: Vec::new(),
            reorder_rows: Vec::new(),
            drag_ranges: HashMap::new(),
            dragging: false,
            drop_target: None,
            row_spacing: Vec::new(),
            entry_sections: Vec::new(),
            hovered_section: None,
            hovered_entry: None,
            hover_scroll_top: gpui::ListOffset::default(),
            rows: Vec::new(),
            pinned_rows: Vec::new(),
            sections: Vec::new(),
            archived_rows: Vec::new(),
            collapsed: HashSet::new(),
            collapsed_projects: HashSet::new(),
            collapsed_computers: HashSet::new(),
            projects_expanded: true,
            archived_expanded: false,
            view: settings.sidebar_layout,
            order: SidebarOrder::default(),
            order_loaded: false,
            order_loading: false,
            order_request: None,
            manual_catalog: catalog::Catalog::default(),
            task_ranks: HashMap::new(),
            pinned_task_ranks: HashMap::new(),
            order_query_dirty: false,
            project_ranks: HashMap::new(),
            project_roots: Vec::new(),
            computer_project_roots: Vec::new(),
            project_filter: None,
            popup: Popup::new(|this| &mut this.popup, cx),
            project_popup: Popup::new(|this| &mut this.project_popup, cx),
            project_menu_at: None,
            view_popup: Popup::new(|this| &mut this.view_popup, cx),
            menu_trust: None,
            filter: String::new(),
            search_input,
            search_visible: false,
            search_pointer_dismissal_pending: false,
            search_focus_out: None,
            rename: None,
            rename_input: None,
            rename_focus_pending: false,
            rename_focus_out: None,
            #[cfg(test)]
            renames_sent: Vec::new(),
            pinned_tasks: remote_settings
                .as_ref()
                .map_or_else(|| settings.pinned_tasks.clone(), |s| s.pinned_tasks.clone()),
            project_metadata: HashMap::new(),
            task_project_labels: HashMap::new(),
            removed_projects: HashSet::new(),
            pending_project_names: HashMap::new(),
            vim_selected: None,
            vim_by_row: Vec::new(),
            vim_order: Vec::new(),
            bridged_tasks: RefCell::new(Vec::new()),
        };
        sidebar.load_order(cx);
        sidebar
    }

    // ---- Inputs from the screen ------------------------------------------

    /// Replace the session list. The screen owns the canonical list and
    /// pushes it on every sync, so a list that did not change is a no-op:
    /// no rebuild, no repaint.
    pub(super) fn set_sessions(
        &mut self,
        sessions: Vec<AgentSessionSummary>,
        cx: &mut Context<Self>,
    ) {
        if self.pages.enabled {
            // The screen supplies current/live summaries. Keep the bounded
            // pages as the navigation source and reconcile events by UUID.
            self.merge_live_sessions(sessions, cx);
            return;
        }
        let unchanged = self.sessions.len() == sessions.len()
            && self
                .sessions
                .iter()
                .zip(&sessions)
                .all(|(current, next)| session_summary_eq(current, next));
        if unchanged {
            return;
        }
        self.sessions = sessions;
        self.rebuild_sections();
        cx.notify();
    }

    #[cfg(test)]
    pub(super) fn selected_for_test(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    pub(super) fn set_selected(&mut self, selected: Option<String>, cx: &mut Context<Self>) {
        if self.selected == selected {
            return;
        }
        self.selected = selected;
        if self.application_vim_enabled {
            self.vim_ensure_selection();
        }
        cx.notify();
    }

    /// Which tasks wait on the user, run, or ended unseen. All of it
    /// drives the row indicator; running also decides the active section.
    pub(super) fn set_activity(&mut self, activity: TaskActivity, cx: &mut Context<Self>) {
        if self.activity == activity {
            return;
        }
        let sections_changed = self.activity.running != activity.running;
        self.activity = activity;
        if sections_changed {
            self.rebuild_sections();
        }
        cx.notify();
    }

    pub(super) fn set_recent_roots(
        &mut self,
        mut roots: Vec<RecentProjectRoot>,
        cx: &mut Context<Self>,
    ) {
        if self.pages.enabled {
            self.merge_project_metadata(roots, cx);
            return;
        }
        self.preserve_newer_project_names(&mut roots);
        let paths = roots
            .iter()
            .map(|root| root.path.clone())
            .collect::<Vec<_>>();
        if self.recent_roots == paths
            && roots
                .iter()
                .all(|root| self.project_metadata.get(&root.path) == Some(root))
        {
            return;
        }
        self.recent_roots = paths;
        self.project_metadata
            .extend(roots.into_iter().map(|root| (root.path.clone(), root)));
        self.rebuild_sections();
        cx.notify();
    }

    pub(super) fn preserve_newer_project_names(&self, roots: &mut [RecentProjectRoot]) {
        for root in roots {
            if let Some(current) = self.project_metadata.get(&root.path)
                && current.name_revision > root.name_revision
            {
                root.name.clone_from(&current.name);
                root.name_revision = current.name_revision;
            }
        }
    }

    /// A successful reconnect reauthorizes only the bounded owner snapshot.
    /// Unloaded cached labels may have changed while events were unavailable;
    /// fresh task pages will supply them again. Buffered pushes replay afterward.
    pub(super) fn prepare_project_cache_for_recovery(&mut self, roots: &[RecentProjectRoot]) {
        let listed: HashSet<&str> = roots.iter().map(|root| root.path.as_str()).collect();
        // Keep the old anchor long enough for reconcile_default_project to
        // explicitly purge it when the separate owner lookup reported None.
        self.project_metadata
            .retain(|path, root| root.is_default_workspace || listed.contains(path.as_str()));
        self.task_project_labels.clear();
    }

    /// Merge owner-issued point updates without replacing paged membership.
    pub(super) fn merge_project_metadata(
        &mut self,
        mut roots: Vec<RecentProjectRoot>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.preserve_newer_project_names(&mut roots);
        let changed = roots
            .iter()
            .any(|root| self.project_metadata.get(&root.path) != Some(root));
        if !changed {
            return false;
        }
        self.project_metadata
            .extend(roots.into_iter().map(|root| (root.path.clone(), root)));
        self.rebuild_sections();
        cx.notify();
        true
    }

    pub(super) fn set_application_vim_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        for input in [Some(&self.search_input), self.rename_input.as_ref()]
            .into_iter()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
        {
            input.update(cx, |input, cx| {
                input.set_application_vim_enabled(enabled, cx)
            });
        }
        if self.application_vim_enabled == enabled {
            return;
        }
        self.application_vim_enabled = enabled;
        if enabled {
            self.rebuild_vim_targets();
            self.vim_reconcile();
        } else {
            self.vim_selected = None;
            self.vim_by_row.clear();
            self.vim_order.clear();
        }
        cx.notify();
    }

    /// Whether Application Vim's region is the sidebar.
    pub(super) fn set_vim_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if self.vim_active != active {
            self.vim_active = active;
            cx.notify();
        }
    }

    /// Forget tasks that left the app (their project was removed).
    pub(super) fn forget_tasks(&mut self, ids: &[String], cx: &mut Context<Self>) {
        let computer = self.backend.remote_host().map(str::to_owned);
        for id in ids {
            self.forget_selected_task(
                &SidebarItemKey {
                    computer: computer.clone(),
                    id: id.clone(),
                },
                cx,
            );
        }
        self.forget_task_order(ids, cx);
        self.forget_page_tasks(ids);
        let before = self.pinned_tasks.len();
        self.pinned_tasks
            .retain(|candidate| !ids.contains(candidate));
        if self.pinned_tasks.len() != before {
            for id in ids {
                self.persist_pin(id.clone(), false, cx);
            }
        }
        self.rebuild_sections();
        cx.notify();
    }

    // ---- Reads for the screen --------------------------------------------

    /// The text inputs the sidebar owns, for focus bookkeeping.
    pub(super) fn inputs(&self) -> Vec<Entity<TextInput>> {
        [Some(&self.search_input), self.rename_input.as_ref()]
            .into_iter()
            .flatten()
            .cloned()
            .collect()
    }

    /// Display name for a project root: the saved name, else the folder name.
    pub(super) fn root_name(&self, root: &str) -> String {
        self.pending_project_names
            .get(&self.project_target(root))
            .cloned()
            .or_else(|| {
                self.project_metadata
                    .get(root)
                    .map(|root| root.name.clone())
            })
            .or_else(|| self.task_project_labels.get(root).cloned())
            .unwrap_or_else(|| {
                if self.backend.remote_host().is_some() {
                    remote_root_display_name(root)
                } else {
                    root_display_name(root)
                }
            })
    }

    pub(super) fn pinned_tasks(&self) -> &[String] {
        &self.pinned_tasks
    }

    pub(super) fn project_names(&self) -> HashMap<String, String> {
        let mut names = self.task_project_labels.clone();
        names.extend(
            self.project_metadata
                .iter()
                .map(|(path, root)| (path.clone(), root.name.clone())),
        );
        names
    }

    pub(super) fn navigation_sessions(&self) -> Vec<AgentSessionSummary> {
        self.sessions.clone()
    }

    pub(super) fn navigation_roots(&self) -> Vec<String> {
        self.recent_roots.clone()
    }

    pub(super) fn project_is_removed(&self, root: &str) -> bool {
        self.removed_projects.contains(root)
    }

    pub(super) fn merge_page_sessions(&mut self, summaries: Vec<AgentSessionSummary>) {
        for summary in summaries {
            if self.pages.is_deleted(&summary.id) {
                continue;
            }
            let summary = self.pages.latest_summary(summary);
            if let Some(current) = self
                .sessions
                .iter_mut()
                .find(|current| current.id == summary.id)
            {
                *current = summary;
            } else {
                self.sessions.push(summary);
            }
        }
        self.sync_rows();
    }

    /// The task `delta` rows away from the selected one, as the sidebar
    /// row it sits on and its computer-scoped destination. Stepping walks the flat sidebar list
    /// and stops at its ends.
    pub(super) fn step_target(&self, delta: isize) -> Option<(usize, Navigate)> {
        let rows: Vec<(usize, Navigate)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(row, entry)| match entry {
                SidebarEntry::Task(task) if !task.archived => Some((
                    row,
                    Navigate {
                        computer: self.backend.remote_host().map(str::to_owned),
                        destination: Destination::Task(self.sessions.get(task.session)?.id.clone()),
                    },
                )),
                SidebarEntry::OtherTask(index) if !self.other_tasks.get(*index)?.archived => {
                    Some((row, self.other_tasks.get(*index)?.request.clone()))
                }
                _ => None,
            })
            .collect();
        if rows.is_empty() {
            return None;
        }
        let selected = self.selected.as_deref();
        let current = selected.and_then(|id| {
            rows.iter().position(|(_, request)| {
                request.computer.as_deref() == self.backend.remote_host()
                    && matches!(&request.destination, Destination::Task(task) if task == id)
            })
        });
        let target = match current {
            Some(position) => {
                let next = position as isize + delta;
                if next < 0 || next as usize >= rows.len() {
                    return None;
                }
                next as usize
            }
            None if delta > 0 => 0,
            None => rows.len() - 1,
        };
        Some(rows[target].clone())
    }

    pub(super) fn reveal_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.set_hovered_entry(None, cx);
        self.list.scroll_to_reveal_item(row);
    }

    #[cfg(test)]
    pub(super) fn entries(&self) -> &[SidebarEntry] {
        &self.entries
    }

    #[cfg(test)]
    pub(super) fn section_rows(&self, section: SidebarSection) -> &[usize] {
        if section == SidebarSection::Pinned {
            return &self.pinned_rows;
        }
        self.sections
            .iter()
            .find(|(candidate, _)| *candidate == section)
            .map_or(&[], |(_, rows)| rows)
    }

    #[cfg(test)]
    pub(super) fn pinned_rows(&self) -> &[usize] {
        self.section_rows(SidebarSection::Pinned)
    }

    #[cfg(test)]
    pub(super) fn active_rows(&self) -> &[usize] {
        self.section_rows(SidebarSection::Active)
    }

    #[cfg(test)]
    pub(super) fn settled_rows(&self) -> &[usize] {
        self.section_rows(SidebarSection::Settled)
    }

    /// The folder groups' project names, in display order.
    #[cfg(test)]
    pub(super) fn grouped_project_names(&self) -> Vec<&str> {
        self.sections
            .iter()
            .filter_map(|(section, _)| match section {
                SidebarSection::Project(index) => Some(self.project_roots[*index].name.as_ref()),
                _ => None,
            })
            .collect()
    }

    #[cfg(test)]
    pub(super) fn view(&self) -> SidebarView {
        self.view
    }

    #[cfg(test)]
    pub(super) fn show_metadata_for_test(&self) -> bool {
        self.show_metadata()
    }

    #[cfg(test)]
    pub(super) fn archived_rows(&self) -> &[usize] {
        &self.archived_rows
    }

    #[cfg(test)]
    pub(super) fn rows(&self) -> &[SidebarRow] {
        &self.rows
    }

    #[cfg(test)]
    pub(super) fn project_filter(&self) -> Option<&str> {
        self.project_filter.as_deref()
    }

    fn sidebar_menu_open(&self) -> bool {
        self.popup.open_key().is_some() || self.project_popup.open_key().is_some()
    }

    pub(super) fn header_menu_open(&self) -> bool {
        self.popup.is_open(&SidebarPopup::View)
    }

    #[cfg(test)]
    pub(super) fn view_submenu_open(&self) -> bool {
        self.view_popup.open_key().is_some()
    }

    #[cfg(test)]
    pub(super) fn task_menu(&self) -> Option<&str> {
        match self.popup.open_key() {
            Some(SidebarPopup::Task(session)) => Some(&**session),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn project_name_for_test(&self, target: &ProjectTarget) -> String {
        self.project_name(target)
    }

    #[cfg(test)]
    pub(super) fn project_menu_labels_for_test(&self, target: &ProjectTarget) -> Vec<String> {
        let items = self.project_menu_items(target);
        items
            .actions
            .into_iter()
            .chain(items.ordering)
            .chain(items.remove)
            .map(|item| tr(item.label).to_string())
            .collect()
    }

    #[cfg(test)]
    pub(super) fn project_menu(&self) -> Option<&str> {
        self.project_popup
            .open_key()
            .map(|target| target.path.as_str())
    }

    #[cfg(test)]
    pub(super) fn popup_highlight(&self) -> Option<gpui::ElementId> {
        self.popup.highlighted().cloned()
    }

    #[cfg(test)]
    pub(super) fn set_project_name_for_test(&mut self, root: &str, name: &str) {
        self.project_metadata.insert(
            root.to_string(),
            RecentProjectRoot {
                path: root.to_string(),
                name: name.to_string(),
                last_used_ms: 0,
                is_default_workspace: false,
                name_revision: 1,
            },
        );
        self.rebuild_sections();
    }

    #[cfg(test)]
    pub(in crate::ui::chat) fn set_filter_for_test(
        &mut self,
        filter: &str,
        cx: &mut Context<Self>,
    ) {
        self.filter = filter.to_lowercase();
        self.ensure_computer_pages(cx);
        self.rebuild_sections();
    }

    #[cfg(test)]
    pub(super) fn set_pinned_tasks_for_test(&mut self, pinned: Vec<String>) {
        self.pinned_tasks = pinned;
        self.rebuild_sections();
    }

    /// `new` asks the backend for the saved order on a real thread. Under
    /// test its answer arrives at a moment set by the OS, not the test: it
    /// can replace the fixture's order, raise a notice that moves the
    /// layout after a test measured it, or wake a task from a foreign
    /// thread, which gpui's test scheduler rejects. Drop it before its
    /// first poll, while it has no waker for that thread to call.
    #[cfg(test)]
    pub(super) fn cancel_order_request_for_test(&mut self) {
        self.order_request = None;
        self.order_loading = false;
    }

    /// Other tests persist their fixture ids into the settings file this
    /// process reads; a fixture starts from nothing persisted.
    #[cfg(test)]
    pub(super) fn reset_persisted_for_test(&mut self) {
        crate::settings::retire_sidebar_account(&self.user_id);
        // Most fixtures check the task ladder, so they group by status.
        self.view = SidebarView {
            group: SidebarGroup::Status,
            ..SidebarView::default()
        };
        self.pinned_tasks.clear();
        self.order = SidebarOrder::default();
        self.order_loaded = true;
        self.cancel_order_request_for_test();
        self.task_ranks.clear();
        self.pinned_task_ranks.clear();
        self.project_ranks.clear();
        self.project_metadata.clear();
        self.task_project_labels.clear();
        self.removed_projects.clear();
        self.pending_project_names.clear();
        self.rebuild_sections();
    }

    #[cfg(test)]
    pub(super) fn renames_sent(&self) -> &[(String, String)] {
        &self.renames_sent
    }

    #[cfg(test)]
    pub(super) fn rename_target(&self) -> Option<RenameTarget> {
        self.rename.clone()
    }

    #[cfg(test)]
    pub(super) fn project_rename_pending(&self, root: &str) -> bool {
        self.pending_project_names
            .contains_key(&self.project_target(root))
    }

    #[cfg(test)]
    pub(super) fn archived_expanded(&self) -> bool {
        self.archived_expanded
    }

    #[cfg(test)]
    pub(super) fn open_task_menu_for_test(&mut self, session_id: &str, cx: &mut Context<Self>) {
        self.popup.open(SidebarPopup::Task(session_id.into()), cx);
    }

    #[cfg(test)]
    pub(super) fn list(&self) -> &gpui::ListState {
        &self.list
    }

    #[cfg(test)]
    pub(super) fn search_focus_handle(&self, cx: &gpui::App) -> gpui::FocusHandle {
        self.search_input.read(cx).focus_handle(cx)
    }

    /// Reveal the cached project paths for tests.
    #[cfg(test)]
    pub(super) fn project_root_paths(&self) -> Vec<&str> {
        self.project_roots
            .iter()
            .map(|root| root.root.as_str())
            .collect()
    }

    #[cfg(test)]
    pub(super) fn vim_targets_for_test(&self) -> Vec<SidebarTarget> {
        self.vim_order.clone()
    }

    #[cfg(test)]
    pub(super) fn vim_projection_is_empty(&self) -> bool {
        self.vim_selected.is_none() && self.vim_by_row.is_empty() && self.vim_order.is_empty()
    }

    // ---- Sections --------------------------------------------------------

    pub(super) fn session_activity(&self, session_id: &str) -> Option<SessionActivity> {
        self.activity.of(session_id)
    }

    pub(super) fn set_archived_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        if self.archived_expanded == expanded {
            return;
        }
        self.archived_expanded = expanded;
        if expanded && self.pages.enabled && !self.pages.has_started(PageKind::Archived) {
            self.load_page(PageKind::Archived, cx);
        }
        self.refresh_computer_pages(cx);
        self.rebuild_entries();
        cx.notify();
    }

    pub(super) fn toggle_archived_visibility(&mut self, cx: &mut Context<Self>) {
        self.set_archived_expanded(!self.archived_expanded, cx);
    }

    pub(super) fn focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.search_pointer_dismissal_pending = false;
        if !self.search_visible {
            self.search_visible = true;
            self.rebuild_entries();
        }
        if let Some(row) = self
            .entries
            .iter()
            .position(|entry| *entry == SidebarEntry::Search)
        {
            self.reveal_row(row, cx);
        }
        let handle = self.search_input.read(cx).focus_handle(cx);
        handle.focus(window, cx);
        self.search_focus_out = Some(cx.on_focus_out(&handle, window, |_this, _, window, cx| {
            cx.defer_in(window, |this, window, cx| {
                if !this.search_pointer_dismissal_pending
                    && !this.search_input.read(cx).menu_open()
                    && !this.search_input_focused(window, cx)
                {
                    this.hide_empty_search(cx);
                }
            });
        }));
        cx.notify();
    }

    fn finish_search_pointer_dismissal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.search_pointer_dismissal_pending {
            return;
        }
        // Keep rows in place until the release has activated its original target.
        cx.defer_in(window, |this, window, cx| {
            if !this.search_pointer_dismissal_pending {
                return;
            }
            this.search_pointer_dismissal_pending = false;
            if !this.search_input.read(cx).menu_open() && !this.search_input_focused(window, cx) {
                this.hide_empty_search(cx);
            }
        });
    }

    pub(super) fn search_input_focused(&self, window: &Window, cx: &gpui::App) -> bool {
        self.search_input
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    }

    pub(super) fn hide_empty_search(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.search_visible || !self.search_input.read(cx).text_ref().is_empty() {
            return false;
        }
        self.search_visible = false;
        self.rebuild_entries();
        cx.notify();
        true
    }

    /// Rebuild pinned tasks and the view's grouped, sorted sections when
    /// sessions, roots, names, the filter, or the view change, never per frame.
    fn rebuild_sections(&mut self) {
        self.sync_rows();
        let filter_text = self.filter.clone();
        let filter = filter_text.as_str();
        let filtering = !filter.is_empty();
        let project_scope = self.project_filter.clone();
        let scoped = project_scope.as_deref();
        let pinned_ids: HashSet<String> = self.pinned_tasks.iter().cloned().collect();
        let mut pinned = Vec::new();
        let mut listed = Vec::new();
        let mut archived = Vec::new();
        let mut session_roots: Vec<&str> = Vec::new();
        let mut seen_roots: HashSet<&str> = HashSet::new();
        let mut root_search: HashMap<&str, String> = HashMap::new();
        for (index, session) in self.sessions.iter().enumerate() {
            if self.pages.enabled
                && !self.pages.contains(&session.id, filtering)
                && !self.activity.running.contains(&session.id)
                && self.selected.as_ref() != Some(&session.id)
            {
                continue;
            }
            let root = session.project_root.as_str();
            if session.state != AgentTaskState::Archived
                && !self.removed_projects.contains(root)
                && seen_roots.insert(root)
            {
                session_roots.push(root);
            }
            // The cached count updates when a run ends. Its first run
            // already makes the task visible while that count is still zero.
            if session.message_count == 0 && !self.activity.running.contains(&session.id) {
                continue;
            }
            if scoped.is_some_and(|scoped| scoped != root) {
                continue;
            }
            let matches = !filtering
                || self.rows[index].search.contains(filter)
                || root_search
                    .entry(root)
                    .or_insert_with(|| self.root_name(root).to_lowercase())
                    .contains(filter);
            if !matches {
                continue;
            }
            if session.state == AgentTaskState::Archived {
                archived.push(index);
            } else if pinned_ids.contains(session.id.as_str()) {
                pinned.push(index);
            } else {
                listed.push(index);
            }
        }
        let recent_roots: HashSet<&str> = self.recent_roots.iter().map(String::as_str).collect();
        let mut fresh_roots: Vec<&str> = session_roots
            .iter()
            .copied()
            .chain(self.project_metadata.keys().map(String::as_str))
            .filter(|root| !recent_roots.contains(root))
            .collect();
        fresh_roots.sort_unstable();
        fresh_roots.dedup();
        self.project_roots = self
            .recent_roots
            .iter()
            .map(String::as_str)
            .chain(fresh_roots.iter().copied())
            .filter(|root| !self.removed_projects.contains(*root))
            .map(|root| ProjectRow::new(self.project_target(root), self.root_name(root).into()))
            .collect();
        self.sync_container_order();
        let computer = self.backend.remote_host().map(str::to_owned);
        let mut keys = HashMap::new();
        for &ix in pinned.iter().chain(&listed).chain(&archived) {
            let task = &self.sessions[ix];
            let key = if task.state != AgentTaskState::Archived
                && pinned_ids.contains(task.id.as_str())
            {
                self.pinned_task_order_key(&computer, &task.id, task.created_ms, task.updated_ms)
            } else {
                self.task_order_key(&computer, &task.id, task.created_ms, task.updated_ms)
            };
            keys.insert(ix, key);
        }
        let order = |a: &usize, b: &usize| {
            keys[a]
                .cmp(&keys[b])
                .then_with(|| self.sessions[*a].id.cmp(&self.sessions[*b].id))
        };
        pinned.sort_by(order);
        if let Some(prefix) = self.local_task_prefix() {
            listed.retain(|&ix| {
                let task = &self.sessions[ix];
                self.activity.running.contains(&task.id)
                    || self.selected.as_ref() == Some(&task.id)
                    || self.pages.is_live(&task.id)
                    || prefix.allows(&self.task_prefix_position(
                        &computer,
                        &task.id,
                        task.created_ms,
                        task.updated_ms,
                    ))
            });
        }
        listed.sort_by(order);
        archived.sort_by(order);
        let mut sections = Vec::new();
        match self.view.group {
            SidebarGroup::Status => {
                let (active, settled) = listed
                    .into_iter()
                    .partition(|&ix| self.session_is_active(&self.sessions[ix]));
                sections.push((SidebarSection::Active, active));
                sections.push((SidebarSection::Settled, settled));
            }
            SidebarGroup::List => sections.push((SidebarSection::List, listed)),
            SidebarGroup::Project | SidebarGroup::Connection => {
                let folder_of: HashMap<&str, usize> = self
                    .project_roots
                    .iter()
                    .enumerate()
                    .map(|(index, root)| (root.root.as_str(), index))
                    .collect();
                let mut groups = vec![Vec::new(); self.project_roots.len()];
                for ix in listed {
                    if let Some(&group) = folder_of.get(self.sessions[ix].project_root.as_str()) {
                        groups[group].push(ix);
                    }
                }
                let mut groups: Vec<_> = groups
                    .into_iter()
                    .enumerate()
                    .filter(|(index, rows)| {
                        let root = &self.project_roots[*index];
                        scoped.is_none_or(|scoped| scoped == root.root)
                            && (!rows.is_empty()
                                || !filtering
                                || root.name.to_lowercase().contains(filter))
                    })
                    .collect();
                groups.sort_by_key(|(index, _)| {
                    self.project_order_rank(&self.project_roots[*index].target)
                });
                sections.extend(
                    groups
                        .into_iter()
                        .map(|(index, rows)| (SidebarSection::Project(index), rows)),
                );
            }
        }
        self.pinned_rows = pinned;
        self.sections = sections;
        self.archived_rows = archived;
        self.rebuild_computer_project_roots();
        self.sync_container_order();
        self.rebuild_entries();
    }

    /// Whether a task belongs to the active inbox. The runtime makes a
    /// task active the moment a run starts on it; the running set covers
    /// the frame before its updated record lands.
    fn session_is_active(&self, session: &AgentSessionSummary) -> bool {
        self.activity.running.contains(&session.id) || session.state != AgentTaskState::Settled
    }

    /// Project bounded local-cache rows through the selected grouping.
    fn local_entries(&self) -> Vec<SidebarEntry> {
        let mut entries = vec![SidebarEntry::NewTask];
        if self.search_visible {
            entries.push(SidebarEntry::Search);
        }
        let empty_known = self.filter.is_empty() && self.pages.non_archived_complete();
        let pinned_roots: HashSet<&str> = self
            .pinned_rows
            .iter()
            .map(|&ix| self.sessions[ix].project_root.as_str())
            .collect();
        let tasks = |entries: &mut Vec<SidebarEntry>, section: SidebarSection, rows: &[usize]| {
            if rows.is_empty() && !matches!(section, SidebarSection::Project(_)) {
                return;
            }
            if section != SidebarSection::List {
                entries.push(SidebarEntry::SectionLabel(section));
            }
            if self.section_expanded(section) {
                if rows.is_empty()
                    && empty_known
                    && let SidebarSection::Project(index) = section
                    && !pinned_roots.contains(self.project_roots[index].root.as_str())
                {
                    entries.push(SidebarEntry::ProjectEmpty(index));
                }
                entries.extend(rows.iter().map(|&session| {
                    SidebarEntry::Task(SidebarTaskEntry {
                        session,
                        pinned: section == SidebarSection::Pinned,
                        settled: section != SidebarSection::Pinned
                            && !self.session_is_active(&self.sessions[session]),
                        archived: false,
                    })
                }));
            }
        };
        // Pinned work sits above the Projects header, which folds the rest.
        tasks(&mut entries, SidebarSection::Pinned, &self.pinned_rows);
        if self.section_expanded(SidebarSection::Pinned) && self.pages.has_more(PageKind::Pinned) {
            entries.push(SidebarEntry::LoadMore(PageKind::Pinned));
        }
        entries.push(SidebarEntry::ProjectsHeader);
        if self.projects_expanded {
            for (section, rows) in &self.sections {
                tasks(&mut entries, *section, rows);
            }
            if self.pages.enabled {
                let prefix = self.local_task_prefix();
                let next_state = prefix.as_ref().and_then(|prefix| prefix.next.first());
                for (kind, expanded) in [
                    (
                        PageKind::Active,
                        self.view.group != SidebarGroup::Status
                            || self.section_expanded(SidebarSection::Active),
                    ),
                    (
                        PageKind::Settled,
                        self.view.group != SidebarGroup::Status
                            || self.section_expanded(SidebarSection::Settled),
                    ),
                    (PageKind::Search, !self.filter.is_empty()),
                    (PageKind::Projects, true),
                ] {
                    let allowed = prefix.is_none()
                        || !matches!(kind, PageKind::Active | PageKind::Settled)
                        || next_state == Some(&kind);
                    if allowed && expanded && self.pages.has_more(kind) {
                        entries.push(SidebarEntry::LoadMore(kind));
                    }
                }
            }
        }
        // Folded sections still hold tasks; only an empty list says so.
        let empty = self.pinned_rows.is_empty()
            && self.archived_rows.is_empty()
            && self.sections.iter().all(|(section, rows)| {
                !matches!(section, SidebarSection::Project(_)) && rows.is_empty()
            });
        if empty && !self.pages.any_loading() && !self.filter.is_empty() {
            entries.push(SidebarEntry::Empty(SidebarEmpty::NoMatches));
        }
        if !self.archived_rows.is_empty() {
            entries.push(SidebarEntry::ArchivedHeader);
            if self.archived_expanded {
                entries.extend(self.archived_rows.iter().map(|&session| {
                    SidebarEntry::Task(SidebarTaskEntry {
                        session,
                        archived: true,
                        pinned: false,
                        settled: false,
                    })
                }));
            }
        }
        if self.pages.has_more(PageKind::Archived)
            && (self.archived_expanded
                || (self.archived_rows.is_empty() && !self.pages.loading(PageKind::Archived)))
        {
            entries.push(SidebarEntry::LoadMore(PageKind::Archived));
        }
        entries
    }

    /// Flatten the sections into list rows. The list splices only the
    /// span that changed, so the scroll position and the measured
    /// heights of untouched rows survive every rebuild.
    fn rebuild_entries(&mut self) {
        self.hovered_entry = None;
        self.hovered_section = None;
        self.drop_target = None;
        let entries = if self.uses_computer_projection() {
            self.computer_entries()
        } else {
            self.local_entries()
        };
        let mut section = None;
        self.entry_sections = entries
            .iter()
            .map(|entry| {
                match entry {
                    SidebarEntry::ProjectsHeader => section = Some(SidebarHoverSection::Projects),
                    SidebarEntry::SectionLabel(label) => {
                        section = Some(SidebarHoverSection::Section(*label))
                    }
                    SidebarEntry::Computer(index) => {
                        section = Some(SidebarHoverSection::Computer(*index))
                    }
                    SidebarEntry::ArchivedHeader => section = Some(SidebarHoverSection::Archived),
                    SidebarEntry::Task(_)
                    | SidebarEntry::OtherTask(_)
                    | SidebarEntry::ComputerProject(_)
                    | SidebarEntry::ComputerMore(_) => {}
                    _ => section = None,
                }
                section
            })
            .collect();
        let unarchived_task = |entry: &SidebarEntry| match entry {
            SidebarEntry::Task(task) => !task.archived,
            SidebarEntry::OtherTask(index) => !self.other_tasks[*index].archived,
            _ => false,
        };
        let project_header = |entry: &SidebarEntry| {
            matches!(
                entry,
                SidebarEntry::SectionLabel(SidebarSection::Project(_))
                    | SidebarEntry::ComputerProject(_)
            )
        };
        let row_spacing = entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| RowSpacing {
                before: matches!(
                    entry,
                    SidebarEntry::SectionLabel(_) | SidebarEntry::ArchivedHeader
                ) && !matches!(
                    ix.checked_sub(1).and_then(|ix| entries.get(ix)),
                    Some(SidebarEntry::SectionLabel(_) | SidebarEntry::ArchivedHeader)
                ),
                after: (project_header(entry) && entries.get(ix + 1).is_some_and(project_header))
                    || match entry {
                        SidebarEntry::SectionLabel(SidebarSection::Project(index)) => self
                            .collapsed_projects
                            .contains(&self.project_roots[*index].target),
                        SidebarEntry::ComputerProject(index) => self
                            .collapsed_projects
                            .contains(&self.computer_projects[*index].target),
                        SidebarEntry::ProjectEmpty(_) => true,
                        _ => {
                            unarchived_task(entry)
                                && !entries.get(ix + 1).is_some_and(unarchived_task)
                        }
                    },
            })
            .collect();
        let old_spacing = std::mem::replace(&mut self.row_spacing, row_spacing);
        let old = std::mem::replace(&mut self.entries, entries);
        self.rebuild_reorder_rows();
        if self.application_vim_enabled {
            self.rebuild_vim_targets();
        }
        let common = old.len().min(self.entries.len());
        let mut prefix = 0;
        while prefix < common && old[prefix] == self.entries[prefix] {
            prefix += 1;
        }
        let mut suffix = 0;
        while suffix < common - prefix
            && old[old.len() - 1 - suffix] == self.entries[self.entries.len() - 1 - suffix]
        {
            suffix += 1;
        }
        if old.is_empty() {
            // An empty first layout can anchor at item 0. Splicing into
            // 0..0 shifts that anchor past every inserted row, so initialize
            // the first contents at the top instead of preserving it.
            self.list.reset(self.entries.len());
        } else if prefix + suffix < old.len() || prefix + suffix < self.entries.len() {
            self.list.splice(
                prefix..old.len() - suffix,
                self.entries.len() - prefix - suffix,
            );
        }
        // Retained rows can gain or lose a gap when a neighbor changes.
        // Remeasure only those rows, preserving their scroll anchor.
        for (old_row, row) in (0..prefix)
            .map(|row| (row, row))
            .chain((0..suffix).map(|offset| {
                (
                    old.len() - suffix + offset,
                    self.entries.len() - suffix + offset,
                )
            }))
        {
            if self.row_spacing[row] != old_spacing[old_row] {
                self.list.remeasure_items(row..row + 1);
            }
        }
        if self.application_vim_enabled {
            self.vim_reconcile();
        }
    }

    /// A row changed its height (a rename field came or went): let the
    /// list measure that one row again. The rest of the list keeps its
    /// scroll and its cached heights.
    fn remeasure(&self, target: &RenameTarget) {
        let row = match target {
            RenameTarget::Task(id) => self.entries.iter().position(|entry| {
                matches!(entry, SidebarEntry::Task(task)
                    if self
                        .sessions
                        .get(task.session)
                        .is_some_and(|session| session.id == *id))
            }),
            RenameTarget::OtherTask(target) => self.entries.iter().position(|entry| {
                matches!(entry, SidebarEntry::OtherTask(index)
                    if self.other_tasks[*index].target == *target)
            }),
            RenameTarget::Project(target) => self
                .drag_ranges
                .get(&SidebarDragItem::Project(target.clone()))
                .map(|(first, _)| *first),
        };
        if let Some(row) = row {
            self.list.remeasure_items(row..row + 1);
        }
    }

    /// Rebuild the per-session strings when the session list moved under
    /// them; a plain filter change reuses them.
    fn sync_rows(&mut self) {
        let connection = self
            .computers
            .iter()
            .find(|computer| computer.key.as_deref() == self.backend.remote_host())
            .filter(|_| self.uses_computer_projection())
            .map_or("", |computer| computer.label.as_ref());
        let fresh = self.rows.len() == self.sessions.len()
            && self.rows.iter().zip(&self.sessions).all(|(row, session)| {
                *row.id == *session.id
                    && row.built_from(&session.title)
                    && row.connection_name.as_ref() == connection
                    && self.root_name_matches(&session.project_root, &row.project_name)
            });
        if fresh {
            return;
        }
        let computer = self.backend.remote_host().map(str::to_owned);
        self.rows = self
            .sessions
            .iter()
            .map(|session| {
                SidebarRow::build(
                    session,
                    &self.root_name(&session.project_root),
                    connection,
                    computer.clone(),
                )
            })
            .collect();
    }

    fn search_changed(&mut self, input: &Entity<TextInput>, cx: &mut Context<Self>) {
        let filter = input.read(cx).text_ref().trim().to_lowercase();
        if filter != self.filter {
            self.filter = filter;
            if self.pages.enabled {
                self.refresh_pages(cx);
                return;
            }
            self.ensure_computer_pages(cx);
            self.rebuild_sections();
            cx.notify();
        }
    }

    /// Clear the search. Reports whether one was active.
    pub(super) fn clear_search(&mut self, cx: &mut Context<Self>) -> bool {
        if self.filter.is_empty() && self.search_input.read(cx).text_ref().is_empty() {
            return false;
        }
        self.search_input.update(cx, |input, cx| input.clear(cx));
        self.filter.clear();
        if self.pages.enabled {
            self.refresh_pages(cx);
            return true;
        }
        self.ensure_computer_pages(cx);
        self.rebuild_sections();
        cx.notify();
        true
    }

    /// Close whichever popup menu is open. Reports whether one was.
    pub(super) fn close_popups(&mut self, cx: &mut Context<Self>) -> bool {
        let project = self.project_popup.close(cx);
        let view = self.view_popup.close(cx);
        self.popup.close(cx) || project || view
    }

    /// Run a backend future and hand its result back on this thread.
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
        let bridge =
            crate::ui::task::call_semantic(&self.backend, future, "chat-task-cancelled", cx, then);
        crate::ui::task::retain(&self.bridged_tasks, bridge);
    }

    /// Pin or unpin a task. Pinned tasks stay at the top of the sidebar
    /// and persist in the app settings.
    pub(super) fn toggle_task_pin(&mut self, session_id: &str, cx: &mut Context<Self>) {
        let pinned = self.pinned_tasks.iter().any(|pinned| pinned == session_id);
        self.set_task_pinned(session_id, !pinned, cx);
    }

    fn set_task_pinned(&mut self, session_id: &str, pinned: bool, cx: &mut Context<Self>) {
        let is_pinned = self.pinned_tasks.iter().any(|pinned| pinned == session_id);
        if is_pinned == pinned {
            return;
        }
        if pinned {
            self.pinned_tasks.push(session_id.to_string());
        } else {
            self.pinned_tasks.retain(|pinned| pinned != session_id);
        }
        self.rebuild_sections();
        cx.notify();
        self.persist_pin(session_id.to_owned(), pinned, cx);
        cx.emit(SidebarEvent::PreferencesChanged);
    }

    fn persist_pin(&self, task: String, pinned: bool, cx: &mut Context<Self>) {
        let backend = self.backend.clone();
        let user = self.user_id.clone();
        let computer = backend.remote_host().map(str::to_owned);
        self.call_semantic(
            async move {
                if let Some(computer) = computer {
                    let patch = if pinned {
                        serde_json::json!({"pinned_tasks":{"add":[task]}})
                    } else {
                        serde_json::json!({"pinned_tasks":{"remove":[task]}})
                    };
                    backend
                        .call_presented::<()>("set_remote_sidebar", (&user, computer, patch))
                        .await
                        .map_err(UiFailure::from)
                } else {
                    backend
                        .call_presented::<()>("set_task_pinned", (&user, &task, pinned))
                        .await
                        .map_err(UiFailure::from)
                }
            },
            cx,
            |this, result, cx| match result {
                Ok(()) => this.refresh_pages(cx),
                Err(error) => cx.emit(SidebarEvent::Notice(error.into())),
            },
        );
    }

    /// Whether a collapsible section shows its rows.
    fn section_expanded(&self, section: SidebarSection) -> bool {
        match section {
            SidebarSection::Project(index) => self
                .project_roots
                .get(index)
                .is_none_or(|root| !self.collapsed_projects.contains(&root.target)),
            section => !self.collapsed.contains(&section),
        }
    }

    fn toggle_section_expanded(&mut self, section: SidebarSection, cx: &mut Context<Self>) {
        self.set_section_expanded(section, !self.section_expanded(section), cx);
    }

    fn set_section_expanded(
        &mut self,
        section: SidebarSection,
        expanded: bool,
        cx: &mut Context<Self>,
    ) {
        if let SidebarSection::Project(index) = section {
            let Some(root) = self
                .project_roots
                .get(index)
                .map(|root| root.target.clone())
            else {
                return;
            };
            if expanded {
                self.collapsed_projects.remove(&root);
            } else {
                self.collapsed_projects.insert(root);
            }
        } else if expanded {
            self.collapsed.remove(&section);
        } else {
            self.collapsed.insert(section);
        }
        self.rebuild_entries();
        cx.notify();
    }

    /// Show or fold one folder group; `None` flips it.
    pub(super) fn set_project_expanded(
        &mut self,
        root: &str,
        expanded: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.project_roots.iter().position(|item| item.root == root) else {
            return;
        };
        let section = SidebarSection::Project(index);
        let expanded = expanded.unwrap_or(!self.section_expanded(section));
        self.set_section_expanded(section, expanded, cx);
    }

    /// Show or fold the whole list under the Projects header.
    pub(super) fn set_projects_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        if self.projects_expanded != expanded {
            self.projects_expanded = expanded;
            self.rebuild_entries();
            cx.notify();
        }
    }

    /// Project context is supplied by a project header in grouped views.
    fn show_metadata(&self) -> bool {
        matches!(self.view.group, SidebarGroup::Status | SidebarGroup::List)
    }

    fn show_task_metadata(&self, pinned: bool, archived: bool) -> bool {
        self.show_metadata() || pinned || archived
    }

    /// Open or close the Projects header's menu from its button.
    pub(super) fn toggle_header_menu(&mut self, cx: &mut Context<Self>) {
        self.project_popup.close(cx);
        self.popup.toggle(SidebarPopup::View, cx);
    }

    /// Keyboard and pointer open the same sidebar preferences menu.
    pub(super) fn set_header_menu_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.project_popup.close(cx);
        if open {
            self.popup.open(SidebarPopup::View, cx);
        } else {
            self.popup.close(cx);
        }
    }

    /// Scope the sidebar to one project, or show every project again.
    pub(super) fn set_project_filter(&mut self, root: Option<String>, cx: &mut Context<Self>) {
        self.project_filter = root.filter(|root| !root.is_empty());
        self.project_popup.close(cx);
        self.popup.close(cx);
        if self.pages.enabled {
            self.refresh_pages(cx);
            return;
        }
        self.rebuild_sections();
        cx.notify();
    }

    /// Whether a cached row still has the current owner name or pending preview.
    fn root_name_matches(&self, root: &str, name: &str) -> bool {
        *one_line(&self.root_name(root)) == *name
    }

    // ---- Rename ------------------------------------------------------------

    /// Start an inline rename of a task or project in the sidebar.
    pub(super) fn begin_rename(&mut self, target: RenameTarget, cx: &mut Context<Self>) {
        if let RenameTarget::Project(root) = &target
            && self.pending_project_names.contains_key(root)
        {
            return;
        }
        let current = match &target {
            RenameTarget::Task(id) => self
                .sessions
                .iter()
                .find(|session| &session.id == id)
                .map(|session| session.title.clone())
                .unwrap_or_default(),
            RenameTarget::OtherTask(target) => self
                .other_tasks
                .iter()
                .find(|task| task.target == *target)
                .map(|task| task.session.title.clone())
                .unwrap_or_default(),
            RenameTarget::Project(target) => self
                .computer_projects
                .iter()
                .find(|row| &row.target == target)
                .map(|row| row.name.to_string())
                .unwrap_or_else(|| self.project_name(target)),
        };
        let chat = self.chat.clone();
        let sidebar = cx.entity().downgrade();
        let escape = sidebar.clone();
        let application_vim_enabled = self.application_vim_enabled;
        let input = cx.new(move |cx| {
            let mut input = TextInput::localized("chat-name", cx)
                .with_tab_index(0)
                .application_vim(application_vim_enabled);
            input.set_text(&current, cx);
            // The old name opens selected: typing replaces it, an arrow
            // key keeps it.
            input.select_all_text(cx);
            input
                .on_application_escape(move |window, cx| {
                    let escape = escape.clone();
                    let chat = chat.clone();
                    window.defer(cx, move |window, cx| {
                        if let Some(sidebar) = escape.upgrade() {
                            sidebar.update(cx, |sidebar, cx| sidebar.cancel_rename(cx));
                        }
                        if let Some(chat) = chat.upgrade() {
                            chat.update(cx, |chat, cx| chat.focus_application_vim(window, cx));
                        }
                    });
                })
                .on_enter(move |_text, _, cx| {
                    let sidebar = sidebar.clone();
                    cx.defer(move |cx| {
                        if let Some(sidebar) = sidebar.upgrade() {
                            sidebar.update(cx, |sidebar, cx| sidebar.commit_rename(cx));
                        }
                    });
                })
        });
        self.project_popup.close(cx);
        self.rename = Some(target);
        self.rename_input = Some(input);
        self.rename_focus_pending = true;
        if let Some(target) = self.rename.as_ref() {
            self.remeasure(target);
        }
        cx.notify();
    }

    /// Drop the rename field. Reports whether one was open.
    pub(super) fn cancel_rename(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(target) = self.rename.take() else {
            return false;
        };
        self.end_rename(&target, cx);
        true
    }

    /// Restore the inline row's height.
    fn end_rename(&mut self, target: &RenameTarget, cx: &mut Context<Self>) {
        self.rename_input = None;
        self.rename_focus_out = None;
        self.remeasure(target);
        cx.notify();
    }

    /// The pointer or focus left an inline rename field: commit it, unless
    /// the field's own right-click menu took them (Paste, Cut).
    fn leave_rename(&mut self, cx: &mut Context<Self>) {
        let menu_open = self
            .rename_input
            .as_ref()
            .is_some_and(|input| input.read(cx).menu_open());
        if !menu_open {
            self.commit_rename(cx);
        }
    }

    pub(super) fn commit_rename(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.rename.take() else {
            return;
        };
        let name = self
            .rename_input
            .as_ref()
            .map(|input| input.read(cx).text())
            .unwrap_or_default();
        let name = name.trim().to_string();
        self.end_rename(&target, cx);
        if name.is_empty() {
            return;
        }
        match target {
            RenameTarget::Task(session_id) => {
                #[cfg(test)]
                self.renames_sent.push((session_id.clone(), name.clone()));
                let backend = self.backend.clone();
                let user_id = self.user_id.clone();
                self.call_semantic(
                    async move {
                        backend
                            .call_presented::<maple_agent::agent::AgentSessionSummary>(
                                "rename_session",
                                (&user_id, &session_id, name),
                            )
                            .await
                            .map_err(UiFailure::from)
                    },
                    cx,
                    |_this, result, cx| match result {
                        Ok(session) => cx.emit(SidebarEvent::SessionChanged(session)),
                        Err(message) => cx.emit(SidebarEvent::Notice(message.into())),
                    },
                );
            }
            RenameTarget::OtherTask(target) => {
                cx.emit(SidebarEvent::TaskAction(TaskActionRequest {
                    target: target.as_ref().clone(),
                    action: TaskAction::Rename(name),
                }))
            }
            RenameTarget::Project(root) => {
                if self.pending_project_names.contains_key(&root) {
                    return;
                }
                self.pending_project_names
                    .insert(root.clone(), name.clone());
                self.rebuild_sections();
                cx.emit(SidebarEvent::PreferencesChanged);
                cx.notify();
                let backend = self.backend.clone();
                let user_id = self.user_id.clone();
                if root.computer.as_deref() != self.backend.remote_host() {
                    cx.emit(SidebarEvent::RenameProject(ProjectRenameRequest {
                        target: root,
                        name,
                    }));
                    return;
                }
                let path = root.path.clone();
                self.call_semantic(
                    async move {
                        backend
                            .call_presented::<maple_agent::agent::RecentProjectRoot>(
                                "rename_project_root",
                                (&user_id, path, name),
                            )
                            .await
                            .map_err(UiFailure::from)
                    },
                    cx,
                    move |this, result, cx| {
                        this.pending_project_names.remove(&root);
                        match result {
                            Ok(root) => {
                                this.merge_project_metadata(vec![root.clone()], cx);
                                cx.emit(SidebarEvent::ProjectsChanged(vec![root]));
                            }
                            Err(message) => cx.emit(SidebarEvent::Notice(message.into())),
                        }
                        this.rebuild_sections();
                        cx.emit(SidebarEvent::PreferencesChanged);
                        cx.notify();
                    },
                );
            }
        }
    }

    // ---- Menus -------------------------------------------------------------

    /// Show the project's folder in the file manager.
    fn open_folder(&mut self, root: &str, cx: &mut Context<Self>) {
        let is_workspace = self
            .project_metadata
            .get(root)
            .is_some_and(|project| project.is_default_workspace);
        let path = root.to_string();
        self.call_semantic(
            async move {
                tokio::task::spawn_blocking(move || {
                    // The listed Maple workspace exists only once it is used.
                    if is_workspace {
                        maple_agent::agent::ensure_maple_workspace(std::path::Path::new(&path))?;
                    }
                    crate::platform::reveal_folder(&path)
                })
                .await
                .map_err(|error| error.to_string())?
            },
            cx,
            |_this, result, cx| {
                if let Err(message) = result {
                    cx.emit(SidebarEvent::Notice(
                        message.context("chat-open-folder-failed"),
                    ));
                }
            },
        );
    }

    /// Open or close a project's overflow menu. Its trust row appears once
    /// the project's trust status loads.
    fn toggle_project_menu(&mut self, root: &ProjectTarget, cx: &mut Context<Self>) {
        self.project_menu_at = None;
        if self.project_popup.toggle(root.clone(), cx) {
            self.load_menu_trust(root, cx);
        }
    }

    /// Open a folder header's project menu at the pointer.
    fn open_project_menu_at(
        &mut self,
        root: &ProjectTarget,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.hover_scroll_top = self.list.logical_scroll_top();
        self.project_menu_at = Some(position);
        self.project_popup.open(root.clone(), cx);
        self.load_menu_trust(root, cx);
    }

    fn load_menu_trust(&mut self, root: &ProjectTarget, cx: &mut Context<Self>) {
        self.menu_trust = None;
        if root.computer.as_deref() != self.backend.remote_host() {
            return;
        }
        let target = root.clone();
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let path = root.path.clone();
        self.call_semantic(
            async move {
                backend
                    .call_presented::<maple_agent::agent::AgentProjectTrustStatus>(
                        "project_trust",
                        (&user_id, path),
                    )
                    .await
                    .map_err(UiFailure::from)
            },
            cx,
            move |this, result, cx| {
                if let Ok(status) = result
                    && this.project_popup.is_open(&target)
                {
                    this.menu_trust = Some(status);
                    cx.notify();
                }
            },
        );
    }

    /// Open or close the overflow menu of one task row.
    fn toggle_task_menu(&mut self, session_id: Arc<str>, cx: &mut Context<Self>) {
        self.popup.toggle(SidebarPopup::Task(session_id), cx);
    }

    /// Task actions are grouped by organization/editing, workflow, then deletion.
    #[cfg(test)]
    fn task_menu_items(&self, task: SidebarTaskEntry) -> Option<TaskMenuItems> {
        let row = self.rows.get(task.session)?;
        Some(self.task_menu_items_for(
            row,
            TaskTarget::Own(row.id.clone()),
            task.pinned,
            TaskRung::of(task),
        ))
    }

    fn task_menu_items_for(
        &self,
        row: &SidebarRow,
        target: TaskTarget,
        pinned: bool,
        rung: TaskRung,
    ) -> TaskMenuItems {
        let mut actions = Vec::new();
        if rung == TaskRung::Active {
            let pin_target = target.clone();
            actions.push(SidebarMenuItem {
                id: row.menu_pin_id.clone(),
                icon: "pin",
                label: if pinned {
                    "chat-unpin-task"
                } else {
                    "chat-pin-task"
                },
                on_click: Box::new(move |this, cx| {
                    this.toggle_task_target_pin(&pin_target, pinned, cx)
                }),
            });
        }
        let rename_target = target.clone();
        actions.push(SidebarMenuItem {
            id: row.menu_rename_id.clone(),
            icon: "pencil",
            label: "chat-rename-task",
            on_click: Box::new(move |this, cx| {
                this.begin_rename(rename_target.rename_target(), cx)
            }),
        });
        let moves: &[(TaskMove, &SharedString, &'static str, &'static str)] = match rung {
            TaskRung::Active => &[
                (
                    TaskMove::Settled,
                    &row.menu_settle_id,
                    "check",
                    "chat-settle-task",
                ),
                (
                    TaskMove::Archived,
                    &row.menu_archive_id,
                    "archive",
                    "chat-archive-task",
                ),
            ],
            TaskRung::Settled => &[
                (
                    TaskMove::Active,
                    &row.menu_reopen_id,
                    "undo-2",
                    "chat-reopen-task",
                ),
                (
                    TaskMove::Archived,
                    &row.menu_archive_id,
                    "archive",
                    "chat-archive-task",
                ),
            ],
            TaskRung::Archived => &[(
                TaskMove::Active,
                &row.menu_reopen_id,
                "undo-2",
                "chat-reopen-task",
            )],
        };
        let workflow = moves
            .iter()
            .map(|&(to, id, icon, label)| {
                let target = target.clone();
                SidebarMenuItem {
                    id: id.clone(),
                    icon,
                    label,
                    on_click: Box::new(move |this, cx| this.move_task_target(&target, to, cx)),
                }
            })
            .collect();
        let delete_target = target.clone();
        let delete = SidebarMenuItem {
            id: row.menu_delete_id.clone(),
            icon: "trash-2",
            label: "chat-delete-task",
            on_click: Box::new(move |this, cx| {
                this.move_task_target(&delete_target, TaskMove::Deleted, cx)
            }),
        };
        TaskMenuItems {
            actions,
            workflow,
            delete,
        }
    }

    fn toggle_task_target_pin(
        &mut self,
        target: &TaskTarget,
        pinned: bool,
        cx: &mut Context<Self>,
    ) {
        match target {
            TaskTarget::Own(id) => self.toggle_task_pin(id, cx),
            TaskTarget::Other(target) => cx.emit(SidebarEvent::TaskAction(TaskActionRequest {
                target: target.as_ref().clone(),
                action: TaskAction::Pin(!pinned),
            })),
        }
    }

    fn move_task_target(&mut self, target: &TaskTarget, to: TaskMove, cx: &mut Context<Self>) {
        let TaskTarget::Other(target) = target else {
            if let TaskTarget::Own(id) = target {
                self.move_task(id, to, cx);
            }
            return;
        };
        let action = match to {
            TaskMove::Active => TaskAction::SetState(AgentTaskState::Active),
            TaskMove::Settled => TaskAction::SetState(AgentTaskState::Settled),
            TaskMove::Archived => TaskAction::SetState(AgentTaskState::Archived),
            TaskMove::Deleted => {
                if let Some(task) = self.other_tasks.iter().find(|task| task.target == *target) {
                    cx.emit(SidebarEvent::ConfirmTaskDelete {
                        target: target.as_ref().clone(),
                        title: task.session.title.clone(),
                    });
                }
                return;
            }
        };
        cx.emit(SidebarEvent::TaskAction(TaskActionRequest {
            target: target.as_ref().clone(),
            action,
        }));
    }

    /// Send a task to a rung. The runtime owns the state, so every move
    /// but delete asks it and the row follows its updated record. Pinned
    /// is a view of active work: leaving active drops the pin at once.
    pub(super) fn move_task(&mut self, session_id: &str, to: TaskMove, cx: &mut Context<Self>) {
        let Some(current) = self
            .sessions
            .iter()
            .find(|session| session.id == session_id)
            .map(|session| session.state)
        else {
            return;
        };
        let target = match to {
            TaskMove::Active => AgentTaskState::Active,
            TaskMove::Settled => AgentTaskState::Settled,
            TaskMove::Archived => AgentTaskState::Archived,
            TaskMove::Deleted => {
                cx.emit(SidebarEvent::DeleteTask(session_id.to_string()));
                cx.notify();
                return;
            }
        };
        if target != AgentTaskState::Active {
            self.set_task_pinned(session_id, false, cx);
        }
        if current != target {
            cx.emit(SidebarEvent::SetState {
                session_id: session_id.to_string(),
                state: target,
            });
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn task_menu_labels_for_test(&self, session_id: &str) -> Vec<String> {
        self.task_menu_entry(session_id)
            .and_then(|task| self.task_menu_items(task))
            .map(|items| {
                items
                    .actions
                    .into_iter()
                    .chain(items.workflow)
                    .chain(std::iter::once(items.delete))
                    .map(|item| tr(item.label).to_string())
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn row_step_label_for_test(&self, session_id: &str) -> Option<String> {
        self.task_menu_entry(session_id)
            .map(|task| tr(TaskRung::of(task).step().row_label).to_string())
    }

    /// The actions of one project header, scoped to its execution computer.
    fn project_menu_items(&self, target: &ProjectTarget) -> ProjectMenuItems {
        let rename_target = target.clone();
        let owns_project = target.computer.as_deref() == self.backend.remote_host();
        let root = &target.path;
        let mut actions = vec![SidebarMenuItem {
            id: target.element_id("rename-project"),
            icon: "pencil",
            label: "chat-rename-project",
            on_click: Box::new(move |this, cx| {
                this.begin_rename(RenameTarget::Project(rename_target.clone()), cx)
            }),
        }];
        // Native folder/trust/removal actions belong to the execution computer.
        if owns_project {
            let open_root = root.clone();
            actions.push(SidebarMenuItem {
                id: target.element_id("open-project"),
                icon: "folder-open",
                label: "chat-open-folder",
                on_click: Box::new(move |this, cx| this.open_folder(&open_root, cx)),
            });
            if let Some(status) = self
                .menu_trust
                .as_ref()
                .filter(|status| status.available && &status.path == root)
            {
                let trusted = status.decision == Some(true);
                let path = root.clone();
                actions.push(SidebarMenuItem {
                    id: SharedString::from(format!("trust-project-{root}")),
                    icon: if trusted { "shield-check" } else { "lock" },
                    label: if trusted {
                        "chat-untrust-project"
                    } else {
                        "chat-trust-allow"
                    },
                    on_click: Box::new(move |_, cx| {
                        cx.emit(SidebarEvent::SetTrust {
                            path: path.clone(),
                            trusted: !trusted,
                        })
                    }),
                });
            }
        }
        let mut ordering = Vec::new();
        if self.can_reorder() {
            for (forward, id, icon, label) in [
                (false, "move-project-up", "arrow-up", "chat-move-up"),
                (true, "move-project-down", "arrow-down", "chat-move-down"),
            ] {
                if self.project_move_available(target, forward) {
                    let target = target.clone();
                    ordering.push(SidebarMenuItem {
                        id: target.element_id(id),
                        icon,
                        label,
                        on_click: Box::new(move |this, cx| this.move_project(&target, forward, cx)),
                    });
                }
            }
        }
        let remove = owns_project.then(|| {
            let root = root.clone();
            SidebarMenuItem {
                id: target.element_id("remove-project"),
                icon: "trash-2",
                label: "chat-remove-project",
                on_click: Box::new(move |_, cx| cx.emit(SidebarEvent::RemoveRoot(root.clone()))),
            }
        });
        ProjectMenuItems {
            actions,
            ordering,
            remove,
        }
    }

    /// The task entry whose overflow menu is open.
    #[cfg(test)]
    fn task_menu_entry(&self, session_id: &str) -> Option<SidebarTaskEntry> {
        self.entries.iter().find_map(|entry| match entry {
            SidebarEntry::Task(task) => self
                .sessions
                .get(task.session)
                .filter(|session| session.id == session_id)
                .map(|_| *task),
            _ => None,
        })
    }

    // ---- Application Vim ---------------------------------------------------

    fn rebuild_vim_targets(&mut self) {
        self.vim_by_row = self
            .entries
            .iter()
            .map(|entry| match *entry {
                entry @ (SidebarEntry::ComputerProject(_)
                | SidebarEntry::OtherTask(_)
                | SidebarEntry::Computer(_)
                | SidebarEntry::ComputerMore(_)) => self.computer_target(entry),
                SidebarEntry::NewTask => Some(SidebarTarget::NewTask),
                SidebarEntry::Search => Some(SidebarTarget::Search),
                SidebarEntry::ProjectsHeader => Some(SidebarTarget::Projects),
                SidebarEntry::SectionLabel(SidebarSection::Project(index)) => self
                    .project_roots
                    .get(index)
                    .map(|root| SidebarTarget::Project(root.root.clone())),
                SidebarEntry::SectionLabel(_)
                | SidebarEntry::Empty(_)
                | SidebarEntry::ProjectEmpty(_) => None,
                SidebarEntry::LoadMore(kind) => {
                    Some(SidebarTarget::LoadMore(format!("page:{}", kind.label())))
                }
                SidebarEntry::Task(task) => self
                    .sessions
                    .get(task.session)
                    .map(|session| SidebarTarget::Task(session.id.clone())),
                SidebarEntry::ArchivedHeader => Some(SidebarTarget::Archived),
            })
            .collect();
    }

    fn vim_targets(&self) -> impl DoubleEndedIterator<Item = (usize, &SidebarTarget)> {
        self.vim_by_row
            .iter()
            .enumerate()
            .filter_map(|(row, target)| target.as_ref().map(|target| (row, target)))
    }

    pub(super) fn vim_target(&self, row: usize) -> Option<&SidebarTarget> {
        self.vim_by_row.get(row).and_then(Option::as_ref)
    }

    fn vim_target_row(&self, selected: &SidebarTarget) -> Option<usize> {
        self.vim_targets()
            .find_map(|(row, target)| (target == selected).then_some(row))
    }

    pub(super) fn vim_selected(&self) -> Option<&SidebarTarget> {
        self.vim_selected.as_ref()
    }

    /// Give Application Vim a row when it has none: the open task, else
    /// the first target.
    pub(super) fn vim_ensure_selection(&mut self) {
        if self
            .vim_selected
            .as_ref()
            .is_some_and(|selected| self.vim_target_row(selected).is_some())
        {
            return;
        }
        let selected_task = self.selected.as_deref().and_then(|task_id| {
            self.vim_targets().find_map(|(_, target)| match target {
                SidebarTarget::Task(candidate) if candidate == task_id => Some(target.clone()),
                _ => None,
            })
        });
        self.vim_selected =
            selected_task.or_else(|| self.vim_targets().next().map(|(_, target)| target.clone()));
    }

    /// Step the selection by `count` targets. Reports whether there was
    /// anything to select.
    pub(super) fn vim_move(
        &mut self,
        direction: isize,
        count: usize,
        cx: &mut Context<Self>,
    ) -> bool {
        let targets = &self.vim_order;
        if targets.is_empty() {
            return false;
        }
        let current = self
            .vim_selected
            .as_ref()
            .and_then(|selected| targets.iter().position(|target| target == selected));
        let index = super::navigation::stepped_index(current, targets.len(), direction, count);
        let target = targets[index].clone();
        let row = self.vim_target_row(&target);
        self.vim_selected = Some(target);
        if let Some(row) = row {
            self.reveal_row(row, cx);
        }
        cx.notify();
        true
    }

    /// Select the first or last target. Reports whether there was one.
    pub(super) fn vim_edge(&mut self, first: bool, cx: &mut Context<Self>) -> bool {
        let selected = if first {
            self.vim_targets().next()
        } else {
            self.vim_targets().next_back()
        }
        .map(|(row, target)| (row, target.clone()));
        let Some((row, target)) = selected else {
            return false;
        };
        self.vim_selected = Some(target);
        self.reveal_row(row, cx);
        cx.notify();
        true
    }

    /// The pointer picked a row while Application Vim is on.
    pub(super) fn vim_select(&mut self, target: SidebarTarget, cx: &mut Context<Self>) {
        self.vim_selected = Some(target);
        cx.notify();
    }

    /// Scroll the selected target into view.
    pub(super) fn vim_reveal(&mut self, cx: &mut Context<Self>) {
        if let Some(row) = self
            .vim_selected
            .as_ref()
            .and_then(|target| self.vim_target_row(target))
        {
            self.reveal_row(row, cx);
        }
    }

    /// Fold or unfold the selected target where that means something.
    pub(super) fn vim_set_expanded(&mut self, expanded: bool, cx: &mut Context<Self>) {
        match self.vim_selected.clone() {
            Some(SidebarTarget::Projects) => self.set_projects_expanded(expanded, cx),
            Some(SidebarTarget::Project(root)) => {
                self.set_project_expanded(&root, Some(expanded), cx)
            }
            Some(SidebarTarget::Archived) => self.set_archived_expanded(expanded, cx),
            _ => {}
        }
        self.vim_reveal(cx);
    }

    fn vim_reconcile(&mut self) {
        if !self.application_vim_enabled {
            return;
        }
        let next = self
            .vim_targets()
            .map(|(_, target)| target.clone())
            .collect::<Vec<_>>();
        self.vim_selected = super::navigation::reconcile_stable_selection(
            self.vim_selected.as_ref(),
            &self.vim_order,
            &next,
        )
        .or_else(|| next.first().cloned());
        self.vim_order = next;
    }

    fn vim_selects_row(&self, row: usize) -> bool {
        self.application_vim_enabled
            && self.vim_active
            && self.vim_target(row) == self.vim_selected.as_ref()
    }

    // ---- Render ------------------------------------------------------------

    fn render_search(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = !self.filter.is_empty();
        div()
            .debug_selector(|| "sidebar-search".to_string())
            // Most rows take no focus. Blur on press, but keep the field in
            // place until release so the row under the pointer cannot shift.
            .on_mouse_down_out(cx.listener(|this, _event, window, cx| {
                if this.search_input.read(cx).menu_open() {
                    return;
                }
                this.search_pointer_dismissal_pending = true;
                if this.search_input_focused(window, cx) {
                    window.blur(cx);
                }
            }))
            .flex()
            .items_center()
            .gap_2()
            .w_full()
            .my(px(1.))
            .mb_3()
            .px_2()
            .h_8()
            .rounded(SEARCH_ROW_RADIUS)
            .bg(gpui::rgb(if active {
                theme::bg_sidebar_row_selected()
            } else {
                theme::bg_sidebar_row_hover()
            }))
            .text_sm()
            .child(icon("search", px(16.), theme::text_secondary()))
            .child(div().flex_1().min_w_0().child(self.search_input.clone()))
            .when(active, |row| {
                row.child(
                    div()
                        .id("search-clear")
                        .debug_selector(|| "search-clear".to_string())
                        .size_5()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover_bg(gpui::rgb(theme::bg_sidebar_row_selected()))
                        .hover(|style| style.cursor_pointer())
                        .tooltip(widgets::tooltip_for_action(
                            tr("chat-clear-search"),
                            &super::ChatEscape,
                        ))
                        .on_click(cx.listener(|this, _event, window, cx| {
                            this.clear_search(cx);
                            if !this.search_input_focused(window, cx) {
                                this.hide_empty_search(cx);
                            }
                        }))
                        .child(icon("x", px(12.), theme::text_secondary())),
                )
            })
            .into_any_element()
    }

    /// One row of the sidebar list.
    fn render_entry(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = self.selected.as_deref();
        let chat = self.chat.clone();
        let spacing = self.row_spacing.get(ix).copied().unwrap_or_default();
        let heading_gap = spacing.before;
        let entry = match self.entries.get(ix).copied() {
            Some(
                entry @ (SidebarEntry::ComputerProject(_)
                | SidebarEntry::OtherTask(_)
                | SidebarEntry::Computer(_)
                | SidebarEntry::ComputerMore(_)),
            ) => self.render_computer_entry(entry, self.vim_selects_row(ix), window, cx),
            Some(SidebarEntry::LoadMore(kind)) => self.render_load_more(kind, cx),
            Some(SidebarEntry::Search) if self.search_visible => self.render_search(cx),
            Some(entry @ (SidebarEntry::NewTask | SidebarEntry::Search)) => {
                let search = entry == SidebarEntry::Search;
                let (id, name, label, command, action, color): (_, _, _, _, &dyn gpui::Action, _) =
                    if search {
                        (
                            "sidebar-search-row",
                            "search",
                            tr("chat-search"),
                            ChatCommand::FocusSearch,
                            &super::FocusSearch,
                            theme::text_secondary(),
                        )
                    } else {
                        (
                            "new-task",
                            "square-pen",
                            tr("chat-new-task-title"),
                            ChatCommand::NewTask,
                            &super::NewTask,
                            theme::text_primary(),
                        )
                    };
                div()
                    .id(id)
                    .debug_selector(move || id.to_string())
                    .role(gpui::Role::Button)
                    .aria_label(label.clone())
                    .w_full()
                    .my(px(1.))
                    .when(search, |row| {
                        row.mb_3()
                            .tab_index(2)
                            .focus_visible(widgets::focus_ring)
                            .on_key_down(ChatScreen::sidebar_button_key_down)
                    })
                    .px_2()
                    .h_8()
                    .rounded(SEARCH_ROW_RADIUS)
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_sm()
                    .text_color(gpui::rgb(color))
                    .when(!search, |row| {
                        row.my_0()
                            .mb_2()
                            .px(px(10.))
                            .h_9()
                            .rounded(theme::RADIUS_SM)
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                    })
                    .hover(|style| {
                        // Pointer feedback stays immediate while the background eases.
                        style.cursor_pointer()
                    })
                    .active(|style| style.bg(gpui::rgb(theme::bg_sidebar_row_selected())))
                    .tooltip(widgets::tooltip_for_action(label.clone(), action))
                    .on_click(move |_event, window, cx| {
                        if let Some(chat) = chat.upgrade() {
                            chat.update(cx, |chat, cx| {
                                chat.execute_command(command, window, cx);
                            });
                        }
                    })
                    .child(icon(name, px(16.), color))
                    .child(label)
                    .when(!search, |row| {
                        row.when_some(theme::christmas_trim(), |row, amount| {
                            row.bg(gpui::Hsla::from(gpui::rgb(theme::CHRISTMAS_RIBBON))
                                .opacity(amount))
                                .child(div().flex_1())
                                .child(
                                    gpui::img("materials/christmas-letter.png")
                                        .w(px(34.))
                                        .h(px(24.))
                                        .opacity(amount),
                                )
                        })
                    })
                    .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
                    .into_any_element()
            }
            Some(SidebarEntry::ProjectsHeader) => self.render_projects_header(window, cx),
            Some(SidebarEntry::ProjectEmpty(index)) => {
                let id = self.project_roots[index].empty_id.clone();
                div()
                    .id(id.clone())
                    .w_full()
                    .pl(
                        (FOLDER_HEADER_PADDING + FOLDER_HEADER_GAP).to_pixels(window.rem_size())
                            + FOLDER_ICON_SIZE,
                    )
                    .pr_6()
                    .py_1()
                    .text_sm()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(div().child(tr("chat-no-tasks")))
                    .into_any_element()
            }
            Some(SidebarEntry::Task(task)) => {
                let application_selected = self.vim_selects_row(ix);
                self.render_task_row(task, selected, application_selected, window, cx)
                    .into_any_element()
            }
            Some(SidebarEntry::SectionLabel(SidebarSection::Project(index))) => {
                self.render_local_project_header(index, window, cx)
            }
            Some(SidebarEntry::SectionLabel(section)) => {
                let expanded = self.section_expanded(section);
                div()
                    .id(gpui::SharedString::from(section.element_id()))
                    .debug_selector(|| section.element_id().to_string())
                    .w_auto()
                    .mx_2()
                    .my(px(1.))
                    .when(heading_gap, |row| row.mt_3())
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_2()
                    .py_1()
                    .rounded(ROW_RADIUS)
                    .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
                    .hover(|style| style.cursor_pointer())
                    .on_click(cx.listener(move |this, _event, _window, cx| {
                        this.toggle_section_expanded(section, cx);
                        this.hover_heading(SidebarEntry::SectionLabel(section), cx);
                    }))
                    .child(section_label(section.label()))
                    .child(self.section_chevron(
                        expanded,
                        section.element_id(),
                        SidebarHoverSection::Section(section),
                    ))
                    .into_any_element()
            }
            Some(SidebarEntry::Empty(SidebarEmpty::NoMatches)) => div()
                .debug_selector(|| "sidebar-empty".to_string())
                .px_4()
                .flex()
                .flex_col()
                .mt_6()
                .items_center()
                .gap_1()
                .text_sm()
                .text_color(gpui::rgb(theme::text_secondary()))
                .child(icon("search", px(18.), theme::text_faint()))
                .child(div().mt_1().child(tr("chat-nothing-matches")))
                .child(
                    div()
                        .text_xs()
                        .text_color(gpui::rgb(theme::text_muted()))
                        .child(tr("chat-search-again")),
                )
                .child(
                    widgets::ghost_button("clear-search-empty")
                        .mt_2()
                        .text_xs()
                        .py_1()
                        .on_click(cx.listener(|this, _event, _window, cx| {
                            this.clear_search(cx);
                        }))
                        .child(gpui::text!(tr("chat-clear-search"))),
                )
                .into_any_element(),
            Some(SidebarEntry::ArchivedHeader) => {
                let expanded = self.archived_expanded;
                let count = if self.uses_computer_projection() && self.project_filter.is_none() {
                    self.computer_archived_count
                } else {
                    self.archived_rows.len()
                };
                let count_label = if self.pages.enabled && self.project_filter.is_some()
                    || (self.pages.enabled && !self.uses_computer_projection())
                {
                    if self.pages.has_more(PageKind::Archived) {
                        format!("{count}+")
                    } else if !self.pages.has_started(PageKind::Archived) {
                        String::new()
                    } else {
                        count.to_string()
                    }
                } else {
                    count.to_string()
                };
                div()
                    .id("archived-toggle")
                    .debug_selector(|| "archived-toggle".into())
                    .role(gpui::Role::Button)
                    .aria_label(self.messages.get(
                        "chat-archived-count",
                        [("count", count_label.clone().into())],
                    ))
                    .aria_expanded(expanded)
                    .w_auto()
                    .mx_2()
                    .my(px(1.))
                    .when(heading_gap, |row| row.mt_2())
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_2()
                    .h(px(34.))
                    .rounded(ROW_RADIUS)
                    .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
                    .hover(|style| style.cursor_pointer())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.toggle_archived_visibility(cx);
                        this.hover_heading(SidebarEntry::ArchivedHeader, cx);
                    }))
                    .child(icon("archive", px(16.), theme::text_muted()))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(13.))
                            .text_color(gpui::rgb(theme::text_muted()))
                            .child(tr("chat-archived")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(gpui::rgb(theme::text_muted()))
                            .child(count_label),
                    )
                    .child(self.section_chevron(
                        expanded,
                        "archived-toggle",
                        SidebarHoverSection::Archived,
                    ))
                    .into_any_element()
            }
            None => div().into_any_element(),
        };
        let entry = if spacing.after {
            div().mb_2().child(entry).into_any_element()
        } else {
            entry
        };
        let entry = if matches!(
            self.entries.get(ix),
            Some(SidebarEntry::NewTask | SidebarEntry::Search)
        ) {
            div().w_full().px_2().child(entry).into_any_element()
        } else {
            entry
        };
        let application_selected = self.vim_selects_row(ix);
        let application_target = self
            .application_vim_enabled
            .then(|| self.vim_target(ix).cloned())
            .flatten();
        let drag = self.drag_for_row(ix, cx.entity_id());
        let drop_row = self.reorder_rows.get(ix).cloned().unwrap_or_default();
        let insertion = self
            .drop_target
            .as_ref()
            .filter(|drop| self.dragging && cx.has_active_drag() && drop.line_row == ix)
            .map(|drop| drop.after);
        let sidebar_id = cx.entity_id();
        let grouping = self.view.group;
        let owner = cx.weak_entity();
        let chat = self.chat.clone();
        div()
            .id(("sidebar-entry", ix as u64))
            .relative()
            .w_full()
            .when_some(drag, |row, drag| {
                row.on_drag(drag, move |drag, _, _, cx| {
                    let preview = cx.new(|_| drag.clone());
                    owner
                        .update(cx, |this, cx| {
                            this.dragging = true;
                            this.drop_target = None;
                            this.close_popups(cx);
                            this.set_hovered_entry(None, cx);
                            cx.observe_release(&preview, |this, _, cx| {
                                this.finish_sidebar_drag(cx)
                            })
                            .detach();
                            cx.notify();
                        })
                        .ok();
                    preview
                })
            })
            .when(self.can_reorder(), |row| {
                row.on_drag_move(cx.listener(
                    move |this, event: &gpui::DragMoveEvent<SidebarDrag>, _, cx| {
                        if event.bounds.contains(&event.event.position) {
                            let drag = event.drag(cx).clone();
                            this.update_drop_target(
                                ix,
                                event.event.position,
                                event.bounds,
                                &drag,
                                cx,
                            );
                        } else if this
                            .drop_target
                            .as_ref()
                            .is_some_and(|drop| drop.hover_row == ix)
                        {
                            this.set_drop_target(None, cx);
                        }
                    },
                ))
                .can_drop(move |value, _, _| {
                    value.downcast_ref::<SidebarDrag>().is_some_and(|drag| {
                        drag.sidebar == sidebar_id && drop_row.target(drag, grouping).is_some()
                    })
                })
                .on_drop(cx.listener(
                    move |this, drag: &SidebarDrag, window, cx| {
                        if drag.sidebar != cx.entity_id() {
                            return;
                        }
                        if let Some(bounds) = this.list.bounds_for_item(ix) {
                            this.update_drop_target(ix, window.mouse_position(), bounds, drag, cx);
                            if let Some(drop) = this.drop_target.take() {
                                this.commit_reorder(drag, &drop.target, drop.after, cx);
                            }
                        }
                        this.finish_sidebar_drag(cx);
                    },
                ))
            })
            .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                if *hovered {
                    this.set_hovered_entry(Some(ix), cx);
                } else if this.hovered_entry == Some(ix) {
                    // Let another row's enter run before clearing this hover.
                    cx.defer_in(window, move |this, _window, cx| {
                        if this.hovered_entry == Some(ix) {
                            this.set_hovered_entry(None, cx);
                        }
                    });
                }
            }))
            .when_some(application_target, |row, target| {
                row.on_mouse_down(gpui::MouseButton::Left, move |_event, window, cx| {
                    if let Some(chat) = chat.upgrade() {
                        let target = target.clone();
                        chat.update(cx, |chat, cx| {
                            chat.select_sidebar_from_pointer(target, window, cx);
                        });
                    }
                })
            })
            .when(application_selected, |row| {
                row.rounded(theme::RADIUS_SM)
                    .border_l_2()
                    .border_color(gpui::rgb(theme::accent_ink()))
            })
            .child(entry)
            .when_some(insertion, |row, after| {
                row.child(
                    div()
                        .absolute()
                        .left_2()
                        .right_2()
                        .h(px(2.))
                        .when(after, |line| line.bottom_0())
                        .when(!after, |line| line.top_0())
                        .bg(gpui::rgb(theme::accent())),
                )
            })
            .into_any_element()
    }

    /// A heading stays under the pointer when its own rows fold or unfold.
    fn hover_heading(&mut self, heading: SidebarEntry, cx: &mut Context<Self>) {
        let entry = self.entries.iter().position(|entry| *entry == heading);
        self.set_hovered_entry(entry, cx);
    }

    fn set_hovered_entry(&mut self, entry: Option<usize>, cx: &mut Context<Self>) {
        self.hover_scroll_top = self.list.logical_scroll_top();
        let header_was_hovered = self.projects_header_hovered();
        self.hovered_entry = entry;
        let section = entry.and_then(|entry| self.entry_sections.get(entry).copied().flatten());
        if self.hovered_section != section || header_was_hovered != self.projects_header_hovered() {
            self.hovered_section = section;
            cx.notify();
        }
    }

    fn projects_header_hovered(&self) -> bool {
        self.hovered_entry.and_then(|ix| self.entries.get(ix))
            == Some(&SidebarEntry::ProjectsHeader)
    }

    #[cfg(test)]
    pub(super) fn section_hover_is_clear_for_test(&self) -> bool {
        self.hovered_entry.is_none() && self.hovered_section.is_none()
    }

    /// Hover is never left on a row the pointer is no longer over: it is
    /// clear, or it names the row drawn under `pointer`.
    #[cfg(test)]
    pub(super) fn hover_is_current_for_test(&self, pointer: gpui::Point<gpui::Pixels>) -> bool {
        match self.hovered_entry {
            None => self.hovered_section.is_none(),
            Some(entry) => self
                .list
                .bounds_for_item(entry)
                .is_some_and(|bounds| bounds.contains(&pointer)),
        }
    }

    fn section_hovered(&self, section: SidebarHoverSection) -> bool {
        self.hovered_section == Some(section)
            || (section == SidebarHoverSection::Projects
                && (matches!(self.hovered_section, Some(SidebarHoverSection::Computer(_)))
                    || matches!(self.hovered_section, Some(SidebarHoverSection::Section(label)) if label != SidebarSection::Pinned)))
    }

    /// Reserve the chevron's space; a folded section always shows it.
    fn section_chevron(
        &self,
        expanded: bool,
        id: &'static str,
        section: SidebarHoverSection,
    ) -> AnyElement {
        let visible = !expanded || self.section_hovered(section);
        let chevron = div()
            .id((id, 0_u64))
            .flex_none()
            .size(px(14.))
            .flex()
            .items_center()
            .child(motion::chevron(
                "chevron",
                expanded,
                px(14.),
                theme::text_secondary(),
            ));
        if section == SidebarHoverSection::Projects {
            crate::ui::motion::reveal(chevron, visible).into_any_element()
        } else {
            chevron
                .opacity(if visible { 1. } else { 0. })
                .into_any_element()
        }
    }

    /// The Projects header: its label folds the list under it, and its
    /// buttons open the View options and add a project.
    fn render_projects_header(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let open = self.popup.is_open(&SidebarPopup::View);
        let menu = open.then(|| {
            self.popup.render(
                self.view_menu(window, cx),
                Placement::BelowStart,
                window,
                cx,
            )
        });
        let choose_computer = self.has_added_computer();
        let add_open = choose_computer && self.popup.is_open(&SidebarPopup::NewProject);
        let add_menu = add_open.then(|| {
            self.popup.render(
                self.new_project_computer_menu(),
                Placement::BelowStart,
                window,
                cx,
            )
        });
        let add = if choose_computer {
            div()
                .relative()
                .child(self.popup.trigger(
                    SidebarPopup::NewProject,
                    self.new_project_button(add_open),
                    cx,
                    |this, _, cx| {
                        this.project_popup.close(cx);
                        this.view_popup.close(cx);
                        this.popup.toggle(SidebarPopup::NewProject, cx);
                    },
                ))
                .children(add_menu)
        } else {
            div().child(self.new_project_button(false).on_click(
                cx.listener(|_this, _event, _window, cx| cx.emit(SidebarEvent::ChooseProject)),
            ))
        };
        let expanded = self.projects_expanded;
        let label = match self.view.group {
            SidebarGroup::Project => tr("chat-projects"),
            SidebarGroup::Connection => tr("chat-connections"),
            SidebarGroup::Status | SidebarGroup::List => tr("chat-tasks"),
        };
        div()
            .group("projects-header-actions")
            .h_7()
            .px_4()
            .w_full()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id("projects-header")
                    .role(gpui::Role::Button)
                    .aria_label(label.clone())
                    .aria_expanded(expanded)
                    .debug_selector(|| "projects-header".to_string())
                    .flex_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .py_1()
                    .rounded(theme::RADIUS_SM)
                    .hover(|style| style.cursor_pointer())
                    .on_click(cx.listener(|this, _event, _window, cx| {
                        this.set_projects_expanded(!this.projects_expanded, cx);
                        this.hover_heading(SidebarEntry::ProjectsHeader, cx);
                    }))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(gpui::rgb(theme::text_secondary()))
                            .child(label),
                    )
                    .child(self.section_chevron(
                        expanded,
                        "projects-header-actions",
                        SidebarHoverSection::Projects,
                    )),
            )
            .child(
                div()
                    .relative()
                    .child(self.popup.trigger(
                        SidebarPopup::View,
                        self.view_button(open),
                        cx,
                        |this, _, cx| this.toggle_header_menu(cx),
                    ))
                    .children(menu),
            )
            .child(add)
            .into_any_element()
    }

    fn view_button(&self, open: bool) -> crate::ui::motion::HoverBackground {
        header_button("view-options", "list-filter", tr("chat-view-options"), open)
            .revealed(open)
            .debug_selector(|| "view-options".into())
            .tab_index(5)
            .focus_visible(|style| widgets::focus_ring(style.opacity(1.)))
            .on_key_down(ChatScreen::sidebar_button_key_down)
            .when(!open, |button| {
                button.revealed(self.projects_header_hovered())
            })
    }

    /// Grouping and task order are independent sidebar preferences.
    fn view_menu(&self, window: &mut Window, cx: &mut Context<Self>) -> Menu<Self> {
        let view = self.view;
        let mut groups = Menu::new("sidebar-group-menu", px(220.))
            .label(tr("chat-group-by"))
            .application_vim(self.application_vim_enabled);
        for (id, label, group) in [
            (
                "group-project",
                tr("chat-group-project"),
                SidebarGroup::Project,
            ),
            (
                "group-connection",
                tr("chat-group-connection"),
                SidebarGroup::Connection,
            ),
            (
                "group-status",
                tr("chat-group-status"),
                SidebarGroup::Status,
            ),
            ("group-list", tr("chat-group-list"), SidebarGroup::List),
        ] {
            if group == SidebarGroup::Connection && !self.connection_grouping_available() {
                continue;
            }
            groups = groups.item(
                MenuItem::new(id, label, move |this: &mut Self, _, cx| {
                    this.set_view(SidebarView { group, ..view }, cx);
                })
                .current(view.group == group),
            );
        }
        let mut sorts = Menu::new("sidebar-sort-menu", px(220.))
            .label(tr("chat-sort-by"))
            .application_vim(self.application_vim_enabled);
        for (id, label, sort) in [
            (
                "sort-updated",
                tr("chat-sort-updated"),
                SidebarSort::Updated,
            ),
            ("sort-manual", tr("chat-sort-manual"), SidebarSort::Manual),
        ] {
            sorts = sorts.item(
                MenuItem::new(id, label, move |this: &mut Self, _, cx| {
                    this.set_view(SidebarView { sort, ..view }, cx);
                })
                .current(view.sort == sort)
                .enabled(self.order_loaded || sort == SidebarSort::Updated),
            );
        }
        Menu::new("sidebar-view-menu", px(240.))
            .label(tr("chat-sidebar"))
            .application_vim(self.application_vim_enabled)
            .item(
                self.view_popup
                    .submenu(
                        ViewSubmenu::Group,
                        "sidebar-group",
                        tr("chat-group-by"),
                        groups,
                        window,
                        cx,
                    )
                    .value(match view.group {
                        SidebarGroup::Project => tr("chat-group-project"),
                        SidebarGroup::Connection => tr("chat-group-connection"),
                        SidebarGroup::Status => tr("chat-group-status"),
                        SidebarGroup::List => tr("chat-group-list"),
                    }),
            )
            .item(
                self.view_popup
                    .submenu(
                        ViewSubmenu::Sort,
                        "sidebar-sort",
                        tr("chat-sort-by"),
                        sorts,
                        window,
                        cx,
                    )
                    .value(match view.sort {
                        SidebarSort::Updated => tr("chat-sort-updated"),
                        SidebarSort::Manual => tr("chat-sort-manual"),
                    }),
            )
    }

    /// Add project stays visible until there is a project to browse.
    fn new_project_button(&self, open: bool) -> crate::ui::motion::HoverBackground {
        header_button(
            "new-project",
            "folder-plus",
            tr("chat-new-project-button"),
            open,
        )
        .debug_selector(|| "new-project".to_owned())
        .revealed(open || self.project_roots.is_empty() || self.projects_header_hovered())
    }

    fn new_project_computer_menu(&self) -> Menu<Self> {
        let mut menu = Menu::new("new-project-computer-menu", px(260.))
            .label(tr("chat-new-project-on"))
            .max_height(px(360.))
            .application_vim(self.application_vim_enabled)
            .header(tr("chat-new-project-on"))
            .item(
                MenuItem::new(
                    "new-project-local",
                    tr("native-this-computer"),
                    |_, _, cx| {
                        cx.emit(SidebarEvent::Navigate(Navigate {
                            computer: None,
                            destination: Destination::NewProject,
                        }));
                    },
                )
                .icon("monitor"),
            );
        for computer in self
            .computers
            .iter()
            .filter(|computer| computer.key.is_some())
        {
            let request = Navigate {
                computer: computer.key.clone(),
                destination: Destination::NewProject,
            };
            let mut item = MenuItem::new(
                SharedString::from(format!(
                    "new-project-{}",
                    computer.key.as_deref().expect("remote computer")
                )),
                computer.label.clone(),
                move |_, _, cx| cx.emit(SidebarEvent::Navigate(request.clone())),
            )
            .icon("monitor");
            if computer.loading {
                item = item.note(tr("chat-connecting"));
            } else if computer.error.is_some() {
                item = item.note(tr("chat-offline"));
            }
            menu = menu.item(item);
        }
        menu
    }

    /// A folder group's header: the project's name, which folds its tasks,
    /// with its overflow menu and a new task in it on hover.
    fn render_local_project_header(
        &self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(root) = self.project_roots.get(index) else {
            return div().into_any_element();
        };
        self.render_project_header(root, window, cx)
    }

    fn render_project_header(
        &self,
        root: &ProjectRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let expanded = !self.collapsed_projects.contains(&root.target);
        let toggle_target = root.target.clone();
        let context = (self.view.group == SidebarGroup::Project && root.target.computer.is_some())
            .then(|| {
                self.computers
                    .iter()
                    .find(|computer| computer.key == root.target.computer)
                    .map(|computer| computer.label.clone())
            })
            .flatten();
        let rename_field = self.project_rename_field(&root.target).map(|field| {
            field.on_mouse_down_out(cx.listener(|this, _event, _window, cx| {
                this.leave_rename(cx);
            }))
        });
        let renaming = rename_field.is_some();
        // While a sidebar menu is open, only its owning header shows actions.
        let menu_open = self.project_popup.is_open(&root.target);
        let hover = !renaming && !self.sidebar_menu_open();
        let new_task = root.target.clone();
        let menu_target = root.target.clone();
        let selector = root.folder_id.clone();
        let header = div()
            .debug_selector(|| selector.to_string())
            .id(root.folder_id.clone())
            .role(gpui::Role::Button)
            .aria_label(root.name.clone())
            .aria_expanded(expanded)
            .group(root.row_group.clone())
            .relative()
            .w_auto()
            .mx_2()
            .my(px(1.))
            .flex()
            .items_center()
            .gap(FOLDER_HEADER_GAP)
            .px(FOLDER_HEADER_PADDING - gpui::rems(0.5))
            .py_1()
            .rounded(ROW_RADIUS)
            .text_sm()
            .text_color(gpui::rgb(theme::text_sidebar()))
            .when(menu_open, |row| {
                row.bg(gpui::rgb(theme::bg_sidebar_row_hover()))
            })
            .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
            .when(!hover || self.dragging, |row| row.highlighted(false))
            .on_click(cx.listener(move |this, _event, _window, cx| {
                if !this.collapsed_projects.remove(&toggle_target) {
                    this.collapsed_projects.insert(toggle_target.clone());
                }
                this.rebuild_entries();
                if let Some((row, _)) = this
                    .drag_ranges
                    .get(&SidebarDragItem::Project(toggle_target.clone()))
                {
                    this.set_hovered_entry(Some(*row), cx);
                }
                cx.notify();
            }))
            .when(!renaming, |row| {
                row.on_mouse_down(
                    gpui::MouseButton::Right,
                    cx.listener(move |this, event: &gpui::MouseDownEvent, _window, cx| {
                        this.open_project_menu_at(&menu_target, event.position, cx);
                    }),
                )
            })
            .child(motion::icon_swap(
                "folder-icon",
                expanded,
                ["folder", "folder-open"],
                FOLDER_ICON_SIZE,
                theme::text_secondary(),
            ))
            .map(|row| match rename_field {
                Some(field) => row.child(field),
                None => row.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .line_clamp(1)
                        .text_ellipsis()
                        .child(root.name.clone()),
                ),
            })
            .when_some(context, |row, context| {
                row.child(
                    div()
                        .text_xs()
                        .text_color(gpui::rgb(theme::text_muted()))
                        .child(context),
                )
            })
            .when((hover || menu_open) && !self.dragging, |row| {
                row.child(
                    hover_actions(&root.row_group, theme::bg_sidebar_row_hover())
                        .when(menu_open, |strip| {
                            strip.bg(gpui::rgb(theme::bg_sidebar_row_hover()))
                        })
                        .right_0()
                        .rounded_r(ROW_RADIUS)
                        .pr_2()
                        .child(self.project_menu_trigger(root, window, cx))
                        .child(
                            row_button(
                                root.new_task_id.clone(),
                                &root.row_group,
                                "square-pen",
                                tr("chat-new-task"),
                                false,
                            )
                            .aria_label(root.new_task_label.clone())
                            .tooltip(widgets::tooltip(root.new_task_label.clone(), None))
                            .on_click(cx.listener(
                                move |_this, _event, _window, cx| {
                                    cx.stop_propagation();
                                    cx.emit(SidebarEvent::Navigate(Navigate {
                                        computer: new_task.computer.clone(),
                                        destination: Destination::DraftProject(
                                            new_task.path.clone(),
                                        ),
                                    }));
                                },
                            )),
                        ),
                )
            });
        header.into_any_element()
    }

    /// A project's actions share the normal popup hierarchy.
    fn project_menu_trigger(
        &self,
        root: &ProjectRow,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.project_popup.is_open(&root.target);
        let menu = open.then(|| {
            let items = self.project_menu_items(&root.target);
            let mut menu = Menu::new(root.target.element_id("project-menu"), px(260.))
                .label(tr("chat-project-options"))
                .application_vim(self.application_vim_enabled)
                .items(items.actions.into_iter().map(menu_item));
            if !items.ordering.is_empty() {
                menu = menu
                    .separator()
                    .items(items.ordering.into_iter().map(menu_item));
            }
            if let Some(remove) = items.remove {
                menu = menu.separator().item(menu_item(remove));
            }
            let placement = self
                .project_menu_at
                .map_or(Placement::BelowStart, Placement::At);
            self.project_popup.render(menu, placement, window, cx)
        });
        let toggle = root.target.clone();
        div()
            .relative()
            .child(
                self.project_popup.trigger(
                    root.target.clone(),
                    row_menu_button(
                        root.menu_id.clone(),
                        &root.row_group,
                        tr("chat-project-options"),
                        open,
                        None,
                    )
                    .when(!open, |button| {
                        button.tooltip(widgets::tooltip(tr("chat-project-options"), None))
                    }),
                    cx,
                    move |this, _, cx| this.toggle_project_menu(&toggle, cx),
                ),
            )
            .children(menu)
    }

    /// A task row's overflow button and its grouped task actions.
    fn task_menu_trigger(
        &self,
        row: &SidebarRow,
        target: TaskTarget,
        (pinned, rung): (bool, TaskRung),
        inlay: Option<theme::WornInlay>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = target.popup_key();
        let open = self.popup.is_open(&key);
        let menu = open.then(|| {
            let mut menu = Menu::new(row.menu_panel_id.clone(), px(180.))
                .label(tr("chat-task-options"))
                .application_vim(self.application_vim_enabled);
            let items = self.task_menu_items_for(row, target.clone(), pinned, rung);
            menu = menu
                .items(items.actions.into_iter().map(menu_item))
                .separator()
                .items(items.workflow.into_iter().map(menu_item))
                .separator()
                .item(menu_item(items.delete));
            self.popup.render(menu, Placement::BelowStart, window, cx)
        });
        div()
            .relative()
            .child(
                self.popup.trigger(
                    key,
                    row_menu_button(
                        row.menu_id.clone(),
                        &row.group,
                        tr("chat-more"),
                        open,
                        inlay,
                    )
                    .when(!open, |button| {
                        button.tooltip(widgets::tooltip(tr("chat-more"), None))
                    }),
                    cx,
                    move |this, _, cx| match &target {
                        TaskTarget::Own(id) => this.toggle_task_menu(id.clone(), cx),
                        TaskTarget::Other(_) => {
                            this.popup.toggle(target.popup_key(), cx);
                        }
                    },
                ),
            )
            .children(menu)
    }

    /// The rename field for the task being edited, if it is this one.
    /// Renders per visible row per frame, so it compares borrowed ids
    /// instead of building a `RenameTarget` to match against.
    /// A press anywhere outside it commits the rename, even where nothing
    /// takes focus (another row, the list's empty space).
    fn task_rename_field(
        &self,
        session_id: &str,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        match self.rename.as_ref() {
            Some(RenameTarget::Task(target)) if target == session_id => {
                self.rename_field().map(|field| {
                    field.on_mouse_down_out(cx.listener(|this, _event, _window, cx| {
                        this.leave_rename(cx);
                    }))
                })
            }
            _ => None,
        }
    }

    fn other_task_rename_field(
        &self,
        target: &Arc<SidebarItemKey>,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        match self.rename.as_ref() {
            Some(RenameTarget::OtherTask(renaming)) if renaming == target => {
                self.rename_field().map(|field| {
                    field.on_mouse_down_out(
                        cx.listener(|this, _event, _window, cx| this.leave_rename(cx)),
                    )
                })
            }
            _ => None,
        }
    }

    fn task_hover_actions(
        &self,
        row: &SidebarRow,
        target: TaskTarget,
        state: (bool, TaskRung),
        (hover_bg, inlay): (u32, Option<theme::WornInlay>),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (pinned, rung) = state;
        // The menu opens below the row and takes the pointer's hover with
        // it; the strip keeps its fill so the open button still covers the
        // title, as a project header's does.
        let open = self.popup.is_open(&target.popup_key());
        let rename = target.clone();
        let advance = target.clone();
        let step = rung.step();
        hover_actions(&row.group, hover_bg)
            .when(open, |strip| strip.bg(gpui::rgb(hover_bg)))
            .pl_0()
            .when(pinned, |overlay| overlay.right(PIN_SLOT))
            .when(!pinned, |overlay| overlay.right_0().rounded_r(ROW_RADIUS))
            .pr_4()
            .map(|strip| match inlay {
                // Over metal the strip shows the row's own metal, lined up
                // with it, which no fade could match: the buttons cover the
                // title's end on it.
                Some(inlay) => strip.child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                        .opacity(if open { 1. } else { 0. })
                        .group_hover(row.group.clone(), |style| style.opacity(1.))
                        .child(inlay.metal_through(
                            task_row_width(window),
                            if pinned { PIN_SLOT } else { px(0.) },
                            ROW_RADIUS,
                        )),
                ),
                None => strip.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_full()
                        .w(ROW_FADE)
                        .when(open, |fade| fade.bg(row_fade_background(hover_bg)))
                        .group_hover(row.group.clone(), |style| {
                            style.bg(row_fade_background(hover_bg))
                        }),
                ),
            })
            .child(self.task_menu_trigger(row, target, (pinned, rung), inlay, window, cx))
            .child(row_action(
                row.rename_id.clone(),
                &row.group,
                "pencil",
                tr("chat-rename"),
                inlay,
                cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.begin_rename(rename.rename_target(), cx);
                }),
            ))
            .child(row_action(
                row.step_id.clone(),
                &row.group,
                step.icon,
                tr(step.row_label),
                inlay,
                cx.listener(move |this, _event, _window, cx| {
                    cx.stop_propagation();
                    this.move_task_target(&advance, rung.next(), cx);
                }),
            ))
    }

    /// The rename field for the project being edited, if it is this one.
    fn project_rename_field(&self, root: &ProjectTarget) -> Option<gpui::Stateful<Div>> {
        match self.rename.as_ref() {
            Some(RenameTarget::Project(target)) if target == root => self.rename_field(),
            _ => None,
        }
    }

    /// The shared rename input, wrapped for a row.
    fn rename_field(&self) -> Option<gpui::Stateful<Div>> {
        let input = self.rename_input.clone()?;
        Some(
            div()
                .debug_selector(|| "rename-field".to_string())
                .id("rename-field")
                .flex_1()
                .min_w_0()
                .on_click(|_event, _window, cx| cx.stop_propagation())
                .child(input),
        )
    }

    /// One task row: title, its project, and hover actions. The last
    /// hover button moves the task one rung forward; the overflow menu
    /// reaches every later rung and the way back to active.
    fn render_task_row(
        &self,
        task: SidebarTaskEntry,
        selected: Option<&str>,
        application_selected: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> crate::ui::motion::HoverBackground {
        let SidebarTaskEntry {
            session: index,
            pinned: is_pinned,
            settled: _,
            archived,
            ..
        } = task;
        let row = &self.rows[index];
        let is_selected = selected == Some(&*row.id);
        let rename_field = self.task_rename_field(&row.id, cx);
        let renaming = rename_field.is_some();
        // Metal set into the selected row brings its own label and mark
        // colors. A row being renamed is a text field, drawn in the field's
        // own colors, so it goes without.
        let inlay = (is_selected && !renaming)
            .then(|| theme::inlay(theme::Inlaid::Selection))
            .flatten();
        let bulk_selected = self.selected_tasks.contains(row.selection_key.as_ref());
        let activity = (!archived)
            .then(|| self.session_activity(&row.id))
            .flatten();
        let session_id = Arc::clone(&row.id);
        let selection_key = row.selection_key.clone();
        let long_press_key = row.selection_key.clone();
        let rung = TaskRung::of(task);
        let pin_task_id = Arc::clone(&row.id);
        let hover_bg = if is_selected || bulk_selected {
            theme::bg_sidebar_row_selected_hover()
        } else {
            theme::bg_sidebar_row_hover()
        };
        // An open menu holds the row in its hover fill, as a project
        // header's does, so the action strip over it never shows as a patch.
        let menu_open = self.popup.is_open(&SidebarPopup::Task(row.id.clone()));
        let row_bg = if menu_open {
            hover_bg
        } else if is_selected || bulk_selected {
            theme::bg_sidebar_row_selected()
        } else {
            theme::bg_sidebar()
        };
        let hover_group = (!renaming && !self.dragging).then_some(&row.group);
        div()
            .relative()
            .w_auto()
            .mx_2()
            .my(px(1.))
            .id(row.element_id.clone())
            .debug_selector(|| row.element_id.to_string())
            .role(gpui::Role::ListBoxOption)
            .accessibility_id(row.id.to_string())
            .aria_label(row.title.clone())
            .when_some(
                self.activity_description(activity, &row.metadata),
                |row, text| row.aria_description(text),
            )
            .aria_selected(is_selected || bulk_selected)
            .when(application_selected, |row| row.aria_active_descendant())
            .group(row.group.clone())
            .flex()
            .items_center()
            .gap_1p5()
            .pl(task_row_padding(window))
            .pr_4()
            .py_1()
            .map(|row| theme::plate(row, ROW_RADIUS))
            .text_sm()
            .when(is_selected || bulk_selected, |row| {
                row.bg(gpui::rgb(theme::bg_sidebar_row_selected()))
                    .shadow(theme::relief(theme::Part::Row))
                    .children(inlay.map(|inlay| inlay.metal(ROW_RADIUS)))
            })
            .text_color(gpui::rgb(inlay.map_or(theme::text_sidebar(), |inlay| {
                inlay.label(theme::text_sidebar())
            })))
            // A row being renamed is a text field: no hover highlight and
            // no hover actions over it, so the edit is plain to see.
            .hover_bg(gpui::rgb(hover_bg))
            .when(renaming || self.dragging, |row| row.highlighted(false))
            .when(menu_open, |row| row.highlighted(true))
            .when(!renaming && !self.dragging, |row| {
                row.hover(|style| style.cursor_pointer())
            })
            .on_click(cx.listener(move |this, event, _window, cx| {
                if this.task_selection_click(&selection_key, event, cx) {
                    cx.stop_propagation();
                } else {
                    cx.emit(SidebarEvent::Select(session_id.to_string()));
                }
            }))
            .on_aux_click(cx.listener(move |this, event, _window, cx| {
                if this.task_selection_long_press(&long_press_key, event, cx) {
                    cx.stop_propagation();
                }
            }))
            // The rename field takes the title's line.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .map(|column| match rename_field {
                        Some(field) => column.child(field),
                        // The running shine is a light sweep for the
                        // palette's type; on metal it would wash out the
                        // metal's ink.
                        None => column.child(row_line(
                            task_title(
                                &row.title,
                                activity == Some(SessionActivity::Running) && inlay.is_none(),
                            ),
                            hover_group,
                            row_bg,
                            hover_bg,
                        )),
                    })
                    .when(self.show_task_metadata(is_pinned, archived), |column| {
                        column.child(
                            row_line(row.metadata.clone(), hover_group, row_bg, hover_bg)
                                .text_xs()
                                // Muted text falls short on the selected
                                // fill, which a bulk selection wears too. On
                                // metal it takes the metal's detail ink.
                                .text_color(gpui::rgb(match inlay {
                                    Some(inlay) => inlay.detail(theme::text_secondary()),
                                    None if is_selected || bulk_selected => theme::text_secondary(),
                                    None => theme::text_muted(),
                                })),
                        )
                    }),
            )
            .when_some(activity, |row_element, activity| {
                row_element.child(activity_indicator(&row.spinner_id, activity, inlay))
            })
            .when(is_pinned && self.selected_tasks.is_empty(), |row_element| {
                row_element.child(
                    div()
                        .id(row.pin_id.clone())
                        .role(gpui::Role::Button)
                        .aria_label(tr("chat-unpin-task"))
                        .size_5()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(theme::RADIUS_SM)
                        .hover_bg(
                            inlay.map_or(theme::overlay_hover(), |inlay| inlay.press().into()),
                        )
                        .hover(|style| style.cursor_pointer())
                        .active(move |style| {
                            style.bg(inlay
                                .map_or(theme::overlay_press(), |inlay| inlay.pressed().into()))
                        })
                        .tooltip(widgets::tooltip(tr("chat-unpin"), None))
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            cx.stop_propagation();
                            this.toggle_task_pin(&pin_task_id, cx);
                        }))
                        .child(icon(
                            "pin",
                            px(13.),
                            inlay.map_or(theme::accent_ink_strong(), |inlay| {
                                inlay.detail(theme::accent_ink_strong())
                            }),
                        )),
                )
            })
            .when(
                !renaming && !self.dragging && self.selected_tasks.is_empty(),
                |el| {
                    el.child(self.task_hover_actions(
                        row,
                        TaskTarget::Own(row.id.clone()),
                        (is_pinned, rung),
                        (hover_bg, inlay),
                        window,
                        cx,
                    ))
                },
            )
            // Out of flow, so source order does not change the row layout.
            // Paint and hit-test above the title and ordinary row actions.
            .child(self.selection_checkbox(row, bulk_selected, cx))
    }
}

impl Sidebar {
    pub(super) fn sync_popup_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popup.sync_focus(window, cx);
        self.project_popup.sync_focus(window, cx);
        self.view_popup.sync_focus(window, cx);
    }
}

impl Sidebar {
    pub(super) fn refresh_locale(&mut self, cx: &mut Context<Self>) {
        let locale = crate::ui::i18n::current_locale();
        if self.locale == locale {
            return;
        }
        self.locale = locale;
        self.rebuild_computer_project_roots();
        self.rebuild_sections();
        self.list.remeasure_items(0..self.entries.len());
        cx.notify();
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh_locale(cx);
        // First, so the rename field's focus request below wins over a menu
        // handing focus back.
        self.sync_popup_focus(window, cx);
        if self.rename_focus_pending {
            self.rename_focus_pending = false;
            if let Some(input) = self.rename_input.clone() {
                let handle = input.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
                self.rename_focus_out =
                    Some(
                        cx.on_focus_out(&handle, window, |_this, _event, window, cx| {
                            cx.defer_in(window, |this, _window, cx| this.leave_rename(cx));
                        }),
                    );
            }
        }
        let entity = cx.entity().downgrade();
        let list = gpui::list(self.list.clone(), move |ix, window, cx| {
            let Some(sidebar) = entity.upgrade() else {
                return div().into_any_element();
            };
            sidebar.update(cx, |sidebar, cx| sidebar.render_entry(ix, window, cx))
        })
        .size_full();
        div()
            // The search row is virtualized; keep release handling on the root
            // so scrolling it out of view during a press cannot strand dismissal.
            .capture_any_mouse_up(cx.listener(|this, _, window, cx| {
                this.finish_search_pointer_dismissal(window, cx);
            }))
            .map(|root| {
                gpui::MouseButton::all()
                    .into_iter()
                    .fold(root, |root, button| {
                        root.on_mouse_up_out(
                            button,
                            cx.listener(|this, _, window, cx| {
                                this.finish_search_pointer_dismissal(window, cx);
                            }),
                        )
                    })
            })
            .size_full()
            .flex()
            .flex_col()
            // Clear over the worn material's sheet, which the column draws.
            .when(!theme::sheet_worn(), |root| {
                root.bg(gpui::rgb(theme::bg_sidebar()))
            })
            .child(titlebar::drag_region(
                div()
                    .id("sidebar-top-row")
                    .relative()
                    .when_some(theme::christmas_trim(), |row, amount| {
                        // The short title bar on Windows and Linux has no
                        // traffic-light row. Keep the same aspect ratio.
                        let height = titlebar::sidebar_row_top() + titlebar::SIDEBAR_ROW_HEIGHT;
                        row.child(
                            gpui::img("materials/christmas-bells.png")
                                .absolute()
                                .top_0()
                                .right_0()
                                .w(height * (136. / 64.))
                                .h(height)
                                .opacity(amount),
                        )
                    })
                    .flex()
                    .items_center()
                    .justify_between()
                    .pl(WORDMARK_LEFT)
                    .pr(TOP_ROW_GUTTER)
                    // Under traffic lights the wordmark row sits below them,
                    // not beside them; the space above it is still the bar.
                    .pt(titlebar::sidebar_row_top())
                    .pb_2()
                    .child(
                        div()
                            .flex_none()
                            .h(titlebar::SIDEBAR_ROW_HEIGHT)
                            .flex()
                            .items_center()
                            .child(
                                wordmark(WORDMARK_HEIGHT, theme::text_sidebar())
                                    .debug_selector(|| "sidebar-wordmark".to_string()),
                            ),
                    ),
            ))
            .child(
                div()
                    .id("session-list")
                    .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                        if !*hovered {
                            this.set_hovered_entry(None, cx);
                        }
                    }))
                    .role(gpui::Role::ListBox)
                    .aria_label(tr("chat-tasks"))
                    .aria_orientation(gpui::Orientation::Vertical)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .pt_3()
                    .child(list)
                    .child(crate::ui::scrollbar::scrollbar(
                        "sidebar-scrollbar",
                        self.list.clone(),
                    )),
            )
            .when(!self.selected_tasks.is_empty(), |sidebar| {
                sidebar.child(self.render_selection_bar(cx))
            })
            // Settings stays opaque outside this cached, fading subtree.
            .child(div().h(px(54.)).flex_none())
    }
}

/// Replace each line break, including CRLF, with one space.
fn one_line(text: &str) -> SharedString {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ").into()
}

/// Fade a line into its row background; renames and drags omit the hover group.
/// Over a sheet the line ends in an ellipsis instead: a fade into a flat
/// color can't match the metal behind the row.
fn row_line(
    text: impl IntoElement,
    hover_group: Option<&SharedString>,
    row_bg: u32,
    hover_bg: u32,
) -> Div {
    if theme::sheet_worn() {
        return div()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .child(text);
    }
    div()
        .relative()
        .overflow_hidden()
        .whitespace_nowrap()
        .child(text)
        .child(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(ROW_FADE)
                .bg(row_fade_background(row_bg))
                .when_some(hover_group, |fade, group| {
                    fade.group_hover(group.clone(), |style| {
                        style.bg(row_fade_background(hover_bg))
                    })
                }),
        )
}

/// Left to right from clear to `color`.
fn row_fade_background(color: u32) -> gpui::Background {
    let color = gpui::rgb(color);
    gpui::linear_gradient(
        90.,
        gpui::linear_color_stop(color.alpha(0.), 0.),
        gpui::linear_color_stop(color, 1.),
    )
}

/// The running shine's half-width, as a share of the title, and the share of
/// [`motion::RUNNING_SHINE`] it rests between passes.
const TITLE_SHINE_REACH: f32 = 0.55;
const TITLE_SHINE_REST: f32 = 0.3;

/// A task's title. While the task runs on dark, a soft brighter band
/// crosses the words, then rests; the words keep the row's own ink, so
/// a running title reads as plainly as any other. Light has no ink
/// brighter than its text, so there the title holds still and the
/// breathing dot carries the state alone. The band holds still when
/// loops do, under reduced motion and in a background window.
fn task_title(title: &SharedString, running: bool) -> AnyElement {
    if !running || theme::is_light() {
        return title.clone().into_any_element();
    }
    // A renamed or newly titled task swaps its words at once: a letter
    // morph would break the title's shaping mid-run for nothing.
    morph_text("task-title", title.clone())
        .instant(true)
        .shine(
            motion::RUNNING_SHINE,
            gpui::rgb(theme::sidebar_running_shine()),
        )
        .shine_band(TITLE_SHINE_REACH, TITLE_SHINE_REST)
        .into_any_element()
}

/// A grey dot that breathes while the task runs, an amber reply bubble
/// while a question waits (the colour of a pending state, apart from the
/// failed alert's red), an alert once a run failed unseen, and a green dot
/// once one completed unseen. The marks that ask for you are line icons
/// and the passive ones are dots, so they differ by shape and not by
/// colour alone. Every state sits centered in one box the size of the
/// largest, so the title's width stays put as states change, and one
/// state cross-fades into the next over [`motion::TOGGLE`]. The box is
/// keyed by `spinner_id`, which names the task, so an indicator that
/// first appears (a list that loads, a row that scrolls in) shows its
/// state at once.
///
/// On metal (`inlay`, the selected row's) every mark takes the metal's
/// detail color, unlit: the palette's marks and lamps are made for the
/// sidebar.
fn activity_indicator(
    spinner_id: &SharedString,
    activity: SessionActivity,
    inlay: Option<theme::WornInlay>,
) -> AnyElement {
    let mark = move |color: u32| inlay.map_or(color, |inlay| inlay.detail(color));
    let lit = inlay.is_none();
    let running = mark(theme::sidebar_running());
    let warning = mark(theme::status_warning());
    let error = mark(theme::sidebar_failed());
    let finished = mark(theme::sidebar_finished());
    div()
        .id(spinner_id.clone())
        .relative()
        .size(px(13.))
        .flex_none()
        .child(activity_layer(
            "running",
            activity == SessionActivity::Running,
            move || {
                motion::ticker("running-breath", motion::RUNNING_BREATH, move |phase| {
                    let grey = gpui::rgb(running);
                    // Phase 0 is the full dot, so a paused loop rests on it.
                    let breath = motion::pulse(phase, 0.25, 0., 1.);
                    div()
                        .size(px(8.))
                        .rounded_full()
                        .bg(grey.alpha(0.5 + 0.5 * breath))
                        .when(lit, |dot| {
                            dot.shadow(vec![
                                gpui::BoxShadow::new(
                                    px(0.),
                                    px(0.),
                                    grey.alpha(0.3 * breath).into(),
                                )
                                .blur_radius(px(4.)),
                            ])
                        })
                        .into_any_element()
                })
                .into_any_element()
            },
        ))
        .child(activity_layer(
            "needs-you",
            activity == SessionActivity::NeedsYou,
            move || icon("message-square", px(13.), warning).into_any_element(),
        ))
        .child(activity_layer(
            "failed",
            activity == SessionActivity::Failed,
            move || icon("circle-alert", px(13.), error).into_any_element(),
        ))
        .child(activity_layer(
            "completed",
            activity == SessionActivity::CompletedUnread,
            move || {
                div()
                    .size(px(8.))
                    .rounded_full()
                    .bg(gpui::rgb(finished))
                    .when(lit, |dot| dot.shadow(theme::lamp(finished)))
                    .into_any_element()
            },
        ))
        .into_any_element()
}

/// One of [`activity_indicator`]'s states, easing in while `current`.
/// Generic over its glyph, so a row's four layers box nothing beyond what
/// [`motion::animated`] holds.
fn activity_layer(
    name: &'static str,
    current: bool,
    glyph: impl Fn() -> AnyElement + 'static,
) -> motion::Animated {
    motion::animated(
        name,
        if current { 1. } else { 0. },
        motion::TOGGLE,
        move |shown| {
            if shown <= 0. {
                return div().into_any_element();
            }
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .opacity(shown)
                .child(glyph())
                .into_any_element()
        },
    )
}

impl Sidebar {
    /// A task row's accessibility description: its status, which the
    /// indicator and the title's shine only show, ahead of its project
    /// details. Nothing when there is neither. Rows render on every shine
    /// frame, so a cache hit borrows the details and allocates nothing.
    pub(super) fn activity_description(
        &self,
        activity: Option<SessionActivity>,
        details: &SharedString,
    ) -> Option<SharedString> {
        let Some(activity) = activity else {
            return (!details.is_empty()).then(|| details.clone());
        };
        let key = match activity {
            SessionActivity::Running => "chat-task-running",
            SessionActivity::NeedsYou => "chat-task-needs-you",
            SessionActivity::Failed => "chat-task-failed",
            SessionActivity::CompletedUnread => "chat-task-finished-unseen",
        };
        if details.is_empty() {
            return Some(tr(key));
        }
        Some(self.messages.computed(key, details, || {
            let status = tr(key);
            tr_args(
                "chat-task-status-details",
                [
                    ("status", status.as_ref().into()),
                    ("details", details.as_ref().into()),
                ],
            )
        }))
    }
}

/// The strip over a row's end that holds its hover buttons, with the
/// row's hover color behind them so they cover the title.
fn hover_actions(group: &SharedString, hover_bg: u32) -> Div {
    div()
        .absolute()
        .top_0()
        .bottom_0()
        .flex()
        .items_center()
        .gap_1p5()
        .pl_2()
        .group_hover(group.clone(), |style| style.bg(gpui::rgb(hover_bg)))
}

/// Small icon button that shows only while the pointer is over its row,
/// on the row's metal if it has any (`inlay`).
fn row_action(
    id: SharedString,
    group: &SharedString,
    icon_name: &'static str,
    label: impl Into<SharedString>,
    inlay: Option<theme::WornInlay>,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> crate::ui::motion::HoverBackground {
    let label = label.into();
    row_button_on(id, group, icon_name, label.clone(), false, inlay)
        .tooltip(widgets::tooltip(label, None))
        .on_click(on_click)
}

/// A row's overflow button: [`row_action`]'s look, but it stays visible
/// and pressed while its menu is open. Callers may add a tooltip while closed.
fn row_menu_button(
    id: SharedString,
    group: &SharedString,
    label: impl Into<SharedString>,
    open: bool,
    inlay: Option<theme::WornInlay>,
) -> crate::ui::motion::HoverBackground {
    let label = label.into();
    row_button_on(id, group, "ellipsis", label, open, inlay).when(open, |button| button.opacity(1.))
}

/// An icon button of the Projects header. It stays pressed, without its
/// tooltip, while its menu is open.
fn header_button(
    id: &'static str,
    icon_name: &'static str,
    label: impl Into<SharedString>,
    open: bool,
) -> crate::ui::motion::HoverBackground {
    let label = label.into();
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .flex_none()
        .size_6()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
        .hover(|style| style.cursor_pointer())
        .when(open, |button| {
            button.bg(gpui::rgb(theme::bg_sidebar_row_selected()))
        })
        .when(!open, |button| {
            button.tooltip(widgets::tooltip(label, None))
        })
        .child(icon(icon_name, px(16.), theme::text_secondary()))
}

/// The small icon button a sidebar row shows while it is hovered.
/// `pressed` holds it in its press fill, under the pointer too, while its
/// menu is open. Its fills are overlays, not solid colours: the row
/// beneath may be resting, hovered, selected or both, and a hover and a
/// press must read past each of them.
fn row_button(
    id: SharedString,
    group: &SharedString,
    icon_name: &'static str,
    label: impl Into<SharedString>,
    pressed: bool,
) -> crate::ui::motion::HoverBackground {
    row_button_on(id, group, icon_name, label, pressed, None)
}

/// [`row_button`] on the row's metal, if it has any (`inlay`): its icon in
/// the metal's label color, its hover and press a tint over the metal.
fn row_button_on(
    id: SharedString,
    group: &SharedString,
    icon_name: &'static str,
    label: impl Into<SharedString>,
    pressed: bool,
    inlay: Option<theme::WornInlay>,
) -> crate::ui::motion::HoverBackground {
    let label = label.into();
    let (hover, press, color): (gpui::Hsla, gpui::Hsla, u32) = match inlay {
        Some(inlay) => (
            inlay.press().into(),
            inlay.pressed().into(),
            inlay.label(theme::text_secondary()),
        ),
        None => (
            theme::overlay_hover(),
            theme::overlay_press(),
            theme::text_secondary(),
        ),
    };
    div()
        .debug_selector(|| id.to_string())
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(label.clone())
        .flex_none()
        .size_5()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .opacity(0.)
        .group_hover(group.clone(), |style| style.opacity(1.))
        .when(pressed, |button| button.bg(press))
        .hover_bg(if pressed { press } else { hover })
        .hover(|style| style.cursor_pointer())
        .active(move |style| style.bg(press))
        .child(icon(icon_name, px(14.), color))
}

/// A task or project menu action as a popup menu item.
fn menu_item(item: SidebarMenuItem) -> MenuItem<Sidebar> {
    let SidebarMenuItem {
        id,
        icon,
        label,
        on_click,
    } = item;
    MenuItem::new(
        id,
        tr(label),
        move |this: &mut Sidebar, _: &mut Window, cx: &mut Context<Sidebar>| on_click(this, cx),
    )
    .icon(icon)
}

/// Field-wise equality for session rows; the summary type has no
/// `PartialEq` of its own.
pub(super) fn session_summary_eq(a: &AgentSessionSummary, b: &AgentSessionSummary) -> bool {
    a.id == b.id
        && a.title == b.title
        && a.project_root == b.project_root
        && a.created_ms == b.created_ms
        && a.updated_ms == b.updated_ms
        && a.message_count == b.message_count
        && a.model == b.model
        && a.web_enabled == b.web_enabled
        && a.permission_mode == b.permission_mode
        && a.state == b.state
        && a.thinking_level == b.thinking_level
}

pub(super) fn root_display_name(root: &str) -> String {
    std::path::Path::new(root)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| root.to_string())
}

/// Interpret Windows paths on a Unix controller without changing the path sent
/// back to the owner, or treating a backslash in a Unix filename as a separator.
pub(super) fn remote_root_display_name(root: &str) -> String {
    let windows = root.starts_with(r"\\")
        || (root.as_bytes().get(1) == Some(&b':') && root.as_bytes().get(2) == Some(&b'\\'));
    if windows {
        root.trim_end_matches(['\\', '/'])
            .rsplit(['\\', '/'])
            .next()
            .filter(|name| !name.is_empty())
            .unwrap_or(root)
            .to_string()
    } else {
        root_display_name(root)
    }
}

#[cfg(test)]
mod tests {
    use super::remote_root_display_name;

    #[gpui::test]
    fn projects_header_reveal_tracks_its_buttons_and_keeps_view_menu_open(
        cx: &mut gpui::TestAppContext,
    ) {
        use super::*;
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        cx.executor().allow_parking();
        cx.update(|cx| cx.set_reduce_motion(true));
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let chat = cx.new(|cx| ChatScreen::new_without_start(backend, "user".into(), cx));
        let sidebar = chat.update(cx, |chat, _| chat.sidebar.clone());
        sidebar.update(cx, |sidebar, cx| {
            sidebar.reset_persisted_for_test();
            sidebar.view.group = SidebarGroup::List;
            sidebar.set_sessions(
                (1..=100)
                    .map(|ix| AgentSessionSummary {
                        id: format!("s{ix}"),
                        title: format!("Task {ix}"),
                        project_root: "/tmp/proj".into(),
                        created_ms: 0,
                        updated_ms: 100 - ix,
                        message_count: 1,
                        model: None,
                        thinking_level: None,
                        web_enabled: true,
                        permission_mode: Default::default(),
                        state: AgentTaskState::Active,
                        acp: false,
                        config_revision: None,
                    })
                    .collect(),
                cx,
            );
        });
        struct Host(Entity<Sidebar>);
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .w(px(300.))
                    .h(px(400.))
                    .flex()
                    .flex_col()
                    .child(self.0.clone())
            }
        }
        let (_host, cx) = cx.add_window_view(|_, _| Host(sidebar.clone()));
        cx.simulate_resize(gpui::size(px(600.), px(400.)));
        cx.run_until_parked();
        let outside = gpui::point(px(500.), px(350.));
        cx.simulate_mouse_move(outside, None, gpui::Modifiers::default());
        let header = cx.debug_bounds("projects-header").unwrap();
        let view = cx.debug_bounds("view-options").unwrap();
        let add = cx.debug_bounds("new-project").unwrap();
        assert!(!sidebar.update(cx, |sidebar, _| sidebar.projects_header_hovered()));

        for position in [header.center(), view.center(), add.center()] {
            cx.simulate_mouse_move(position, None, gpui::Modifiers::default());
            assert!(sidebar.update(cx, |sidebar, _| sidebar.projects_header_hovered()));
            assert_eq!(cx.debug_bounds("projects-header"), Some(header));
            assert_eq!(cx.debug_bounds("view-options"), Some(view));
            assert_eq!(cx.debug_bounds("new-project"), Some(add));
        }
        let task = cx.debug_bounds("session-s1").unwrap();
        cx.simulate_mouse_move(task.center(), None, gpui::Modifiers::default());
        assert!(sidebar.update(cx, |sidebar, _| {
            sidebar.section_hovered(SidebarHoverSection::Projects)
        }));
        assert!(
            !sidebar.update(cx, |sidebar, _| sidebar.projects_header_hovered()),
            "hovering a task in the Projects section must not reveal header actions"
        );
        cx.simulate_mouse_move(outside, None, gpui::Modifiers::default());
        assert!(!sidebar.update(cx, |sidebar, _| sidebar.projects_header_hovered()));
        assert_eq!(cx.debug_bounds("view-options"), Some(view));
        assert_eq!(cx.debug_bounds("new-project"), Some(add));

        cx.simulate_mouse_move(header.center(), None, gpui::Modifiers::default());
        assert!(sidebar.update(cx, |sidebar, _| sidebar.projects_header_hovered()));
        cx.simulate_event(gpui::ScrollEvent {
            position: header.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-1600.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("projects-header").is_none());
        assert!(!sidebar.update(cx, |sidebar, _| sidebar.projects_header_hovered()));
        cx.simulate_mouse_move(outside, None, gpui::Modifiers::default());
        sidebar.update(cx, |sidebar, cx| {
            sidebar.list.scroll_to(gpui::ListOffset::default());
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("projects-header"), Some(header));
        assert_eq!(cx.debug_bounds("view-options"), Some(view));
        assert_eq!(cx.debug_bounds("new-project"), Some(add));
        assert!(!sidebar.update(cx, |sidebar, _| sidebar.projects_header_hovered()));

        cx.simulate_mouse_move(header.center(), None, gpui::Modifiers::default());
        cx.simulate_mouse_move(view.center(), None, gpui::Modifiers::default());
        cx.simulate_click(view.center(), gpui::Modifiers::default());
        assert!(sidebar.update(cx, |sidebar, _| sidebar.popup.is_open(&SidebarPopup::View)));
        assert!(cx.debug_bounds("sidebar-group").is_some());
        cx.simulate_mouse_move(outside, None, gpui::Modifiers::default());
        assert!(!sidebar.update(cx, |sidebar, _| sidebar.projects_header_hovered()));
        assert!(sidebar.update(cx, |sidebar, _| sidebar.popup.is_open(&SidebarPopup::View)));
        assert!(cx.debug_bounds("sidebar-group").is_some());
        assert_eq!(cx.debug_bounds("view-options"), Some(view));
    }

    /// A task's status cross-fades inside the cached sidebar: the change
    /// asks for frames until it settles, then the sidebar goes idle. A
    /// status already there when the list first draws does not animate.
    #[gpui::test]
    fn task_status_cross_fades_in_the_cached_sidebar_and_settles(cx: &mut gpui::TestAppContext) {
        use super::*;
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        cx.executor().allow_parking();
        let start = std::time::Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| cx.set_reduce_motion(false));
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let chat = cx.new(|cx| ChatScreen::new_without_start(backend, "user".into(), cx));
        let sidebar = chat.update(cx, |chat, _| chat.sidebar.clone());
        let activity = |waiting: bool| {
            let ids = HashSet::from(["s1".to_string()]);
            if waiting {
                TaskActivity {
                    waiting: ids,
                    ..TaskActivity::default()
                }
            } else {
                TaskActivity {
                    unread: ids,
                    ..TaskActivity::default()
                }
            }
        };
        sidebar.update(cx, |sidebar, cx| {
            sidebar.reset_persisted_for_test();
            sidebar.view.group = SidebarGroup::List;
            sidebar.set_sessions(
                (1..=3)
                    .map(|ix| AgentSessionSummary {
                        id: format!("s{ix}"),
                        title: format!("Task {ix}"),
                        project_root: "/tmp/proj".into(),
                        created_ms: 0,
                        updated_ms: 100 - ix,
                        message_count: 1,
                        model: None,
                        thinking_level: None,
                        web_enabled: true,
                        permission_mode: Default::default(),
                        state: AgentTaskState::Active,
                        acp: false,
                        config_revision: None,
                    })
                    .collect(),
                cx,
            );
            sidebar.set_activity(activity(true), cx);
        });
        struct Host(Entity<Sidebar>);
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(
                    self.0
                        .clone()
                        .cached(gpui::StyleRefinement::default().w(px(300.)).h(px(400.))),
                )
            }
        }
        let (_host, cx) = cx.add_window_view(|_, _| Host(sidebar.clone()));
        cx.simulate_resize(gpui::size(px(600.), px(400.)));
        cx.run_until_parked();
        let frames = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.simulate_next_frame(cx))
        };
        assert!(cx.debug_bounds("session-s1").is_some());
        assert_eq!(frames(cx), 0, "a status at first draw does not animate");

        sidebar.update(cx, |sidebar, cx| sidebar.set_activity(activity(false), cx));
        cx.run_until_parked();
        assert!(frames(cx) > 0, "the new status fades in");
        cx.run_until_parked();
        motion::set_test_now(Some(start + motion::TOGGLE.settle));
        frames(cx);
        cx.run_until_parked();
        assert_eq!(frames(cx), 0, "settled, the cached sidebar goes idle");
        motion::set_test_now(None);
    }

    #[gpui::test]
    fn collapsed_and_empty_projects_keep_the_expanded_task_gap(cx: &mut gpui::TestAppContext) {
        use super::*;
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        cx.executor().allow_parking();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let chat = cx.new(|cx| ChatScreen::new_without_start(backend, "user".into(), cx));
        let sidebar = chat.update(cx, |chat, _| chat.sidebar.clone());
        let folded = Navigate {
            computer: Some("remote".into()),
            destination: Destination::Project("/tmp/b".into()),
        };
        sidebar.update(cx, |sidebar, _| {
            sidebar.reset_persisted_for_test();
            sidebar.view.sort = SidebarSort::Manual;
            let mut computer = Computer::pending("remote".into(), "Remote".into(), None);
            computer.backend = Some(Arc::new(AgentBackend::for_remote_test("remote").unwrap()));
            computer.loading = false;
            computer.projects = ["a", "b", "c", "d"]
                .into_iter()
                .map(|name| super::super::computers::Project {
                    path: format!("/tmp/{name}"),
                    label: name.into(),
                })
                .collect();
            computer.sessions = ["a", "b", "d"]
                .into_iter()
                .map(|name| AgentSessionSummary {
                    id: name.into(),
                    title: format!("Task {name}"),
                    project_root: format!("/tmp/{name}"),
                    created_ms: 0,
                    updated_ms: 0,
                    message_count: 1,
                    model: None,
                    thinking_level: None,
                    web_enabled: true,
                    permission_mode: Default::default(),
                    state: AgentTaskState::Active,
                    acp: false,
                    config_revision: None,
                })
                .collect();
            sidebar.computers = Arc::new(vec![computer]);
            sidebar.collapsed_projects.insert(ProjectTarget {
                computer: folded.computer.clone(),
                path: "/tmp/b".into(),
            });
            sidebar.seed_computer_snapshot_pages_for_test();
            sidebar.list =
                gpui::ListState::new(sidebar.entries.len(), gpui::ListAlignment::Top, px(0.));
        });
        struct Host(Entity<Sidebar>);
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().size_full().child(self.0.clone())
            }
        }
        let list = sidebar.update(cx, |sidebar, _| sidebar.list.clone());
        let (_host, cx) = cx.add_window_view(|_, _| Host(sidebar.clone()));
        cx.simulate_resize(gpui::size(px(300.), px(700.)));
        let rows = |cx: &mut gpui::VisualTestContext| {
            sidebar.update(cx, |sidebar, _| {
                let task = sidebar.entries.iter().position(|entry| {
                    matches!(entry, SidebarEntry::OtherTask(index)
                        if sidebar.other_tasks[*index].session.id == "a")
                });
                let project = |path| {
                    sidebar.entries.iter().position(|entry| {
                        matches!(entry, SidebarEntry::ComputerProject(index)
                            if sidebar.computer_projects[*index].root == path)
                    })
                };
                [
                    task.unwrap(),
                    project("/tmp/b").unwrap(),
                    project("/tmp/c").unwrap(),
                ]
            })
        };
        for group in [SidebarGroup::Project, SidebarGroup::Connection] {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.view.group = group;
                sidebar.rebuild_entries();
                cx.notify();
            });
            cx.run_until_parked();
            for (step, expanded) in [false, true, false, true, false].into_iter().enumerate() {
                if step > 0 {
                    sidebar.update(cx, |sidebar, cx| {
                        assert!(sidebar.toggle_computer_group(&folded, cx));
                    });
                    cx.run_until_parked();
                }
                let [task, folded_row, empty] = rows(cx);
                let task_height = list.bounds_for_item(task).unwrap().size.height;
                let folded_height = list.bounds_for_item(folded_row).unwrap().size.height;
                let empty_height = list.bounds_for_item(empty).unwrap().size.height;
                assert_eq!(
                    empty_height, task_height,
                    "empty project ends with the task gap"
                );
                if expanded {
                    assert!(
                        folded_height < task_height,
                        "expanded header stays beside its task"
                    );
                } else {
                    assert_eq!(
                        folded_height, task_height,
                        "collapsed project ends with the task gap"
                    );
                }
            }
        }
    }

    #[gpui::test]
    fn sidebar_remeasures_an_offscreen_heading_when_its_gap_changes(cx: &mut gpui::TestAppContext) {
        use super::*;
        let _settings = crate::settings::SETTINGS_IO_LOCK.lock();
        cx.executor().allow_parking();
        let backend =
            Arc::new(AgentBackend::for_test("http://127.0.0.1:9".into(), String::new()).unwrap());
        let chat = cx.new(|cx| ChatScreen::new_without_start(backend, "user".into(), cx));
        let sidebar = chat.update(cx, |chat, _| chat.sidebar.clone());
        sidebar.update(cx, |sidebar, cx| {
            sidebar.reset_persisted_for_test();
            sidebar.project_filter = Some("/tmp/proj".into());
            sidebar.application_vim_enabled = true;
            let sessions = (0..102)
                .map(|ix| AgentSessionSummary {
                    id: format!("s{ix}"),
                    title: format!("Task {ix}"),
                    project_root: "/tmp/proj".into(),
                    created_ms: 0,
                    updated_ms: 0,
                    message_count: 1,
                    model: None,
                    thinking_level: None,
                    web_enabled: true,
                    permission_mode: Default::default(),
                    state: if ix == 101 {
                        AgentTaskState::Settled
                    } else {
                        AgentTaskState::Active
                    },
                    acp: false,
                    config_revision: None,
                })
                .collect();
            sidebar.pinned_tasks = (0..100).map(|ix| format!("s{ix}")).collect();
            sidebar.set_sessions(sessions, cx);
            sidebar.list =
                gpui::ListState::new(sidebar.entries.len(), gpui::ListAlignment::Top, px(0.));
        });
        let list = sidebar.update(cx, |sidebar, _| sidebar.list.clone());
        struct Host(Entity<Sidebar>);
        impl Render for Host {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
                    .w(px(300.))
                    .h(px(400.))
                    .flex()
                    .flex_col()
                    .child(self.0.clone())
            }
        }
        let (_host, cx) = cx.add_window_view(|_, _| Host(sidebar.clone()));
        cx.simulate_resize(gpui::size(px(300.), px(400.)));
        let settled = |cx: &mut gpui::VisualTestContext| {
            sidebar.update(cx, |sidebar, _| {
                sidebar
                    .entries
                    .iter()
                    .position(|entry| *entry == SidebarEntry::SectionLabel(SidebarSection::Settled))
                    .unwrap()
            })
        };
        let row = settled(cx);
        sidebar.update(cx, |sidebar, cx| {
            sidebar.list.scroll_to(gpui::ListOffset {
                item_ix: row,
                offset_in_item: px(0.),
            });
            cx.notify();
        });
        cx.run_until_parked();
        let height = list.bounds_for_item(row).unwrap().size.height;
        for expanded in [false, true] {
            sidebar.update(cx, |sidebar, cx| {
                sidebar.list.scroll_to(gpui::ListOffset::default());
                cx.notify();
            });
            cx.run_until_parked();
            let row = settled(cx);
            assert!(list.item_is_below_viewport(row).unwrap());
            assert!(list.bounds_for_item(row).is_some());
            sidebar.update(cx, |sidebar, cx| {
                sidebar.toggle_section_expanded(SidebarSection::Active, cx);
            });
            let row = settled(cx);
            assert!(
                list.bounds_for_item(row).is_none(),
                "discard the off-screen heading's old measurement"
            );
            sidebar.update(cx, |sidebar, cx| {
                sidebar.list.scroll_to(gpui::ListOffset {
                    item_ix: row,
                    offset_in_item: px(0.),
                });
                cx.notify();
            });
            cx.run_until_parked();
            let measured = list.bounds_for_item(row).unwrap().size.height;
            if expanded {
                assert_eq!(measured, height);
            } else {
                assert!(measured < height, "adjacent headings lose the section gap");
            }
        }
    }

    #[test]
    fn remote_project_labels_use_the_owners_path_syntax() {
        assert_eq!(remote_root_display_name(r"C:\Users\Alex\Maple"), "Maple");
        assert_eq!(
            remote_root_display_name(r"\\office\projects\Maple\"),
            "Maple"
        );
        assert_eq!(remote_root_display_name("/home/alex/Maple"), "Maple");
        if cfg!(unix) {
            assert_eq!(remote_root_display_name(r"/home/alex/a\b"), r"a\b");
        }
    }
}
