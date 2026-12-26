//! Stateful application decisions live here. The native shell owns focus,
//! sheet presentation and scrolling, never remote addressing or recovery.
use std::time::Duration;

use tokio::time::Instant;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::view::*;
use crate::{
    AccountInfo, Computer, Feed, Issue, Reply, Request,
    remote::{
        Action, Details, Drafts, History, LinkId, Notice, Operation, Page, PairState, Problem,
        Snapshot, Update,
    },
    tasks::TimelineItem,
};

pub(super) enum PanelState {
    Features(crate::remote::features::ComputerFeatures),
    Maintenance(Box<crate::remote::maintenance::Screen>),
    Agents,
    Tool(String),
    Output(crate::remote::Expansion),
    Side,
    Commands(Vec<crate::tasks::tools::Command>),
    Folders {
        page: crate::tasks::tools::Folders,
        hidden: bool,
    },
    Trust {
        status: crate::tasks::ProjectTrust,
        selecting: bool,
    },
    Choosing(Option<String>),
    Models(Option<String>, Vec<String>, Option<String>),
    Details(Box<Details>),
    Preview(crate::remote::files::Download),
}

pub(super) struct Model {
    #[cfg(any(target_os = "ios", test))]
    pub phone: super::phone::Device,
    pub profile: Option<crate::Profile>,
    pub library: crate::storage::library::Library,
    pub stage: Stage,
    pub ticket: u64,
    pub session_scope: u64,
    pub dev_relay: bool,
    pub account: Option<AccountInfo>,
    pub peers: Vec<Computer>,
    pub matches: Option<crate::remote::search::Results>,
    pub activity: super::activity::Activity,
    pub selected: Option<Peer>,
    pub link: Option<LinkId>,
    pub feed: Option<Feed>,
    pub summaries: Box<crate::remote::summaries::Summaries>,
    pub snapshot: Option<Snapshot>,
    pub issue: Option<Issue>,
    pub panel: Option<PanelState>,
    pub history: Option<Box<History>>,
    pub next_model: Option<String>,
    pub retry_at: Option<Instant>,
    pub attempts: u8,
    pub reopen: Option<String>,
    pub(super) restore_focus: bool,
    pub editor: u64,
    pub resumed_draft: Option<(u64, u64)>,
    pub text: Zeroizing<String>,
    pub side: super::side::Thread,
    pub compaction: Option<crate::remote::controls::Compaction>,
    pub drafts: Drafts,
    pub files: super::files::Transfers,
    pub signed_in_as: Option<Uuid>,
}

impl Model {
    pub fn new(dev_relay: bool) -> Self {
        Self {
            #[cfg(any(target_os = "ios", test))]
            phone: Default::default(),
            profile: None,
            library: Default::default(),
            stage: Stage::Restoring,
            ticket: 0,
            session_scope: 0,
            dev_relay,
            account: None,
            peers: vec![],
            matches: None,
            activity: Default::default(),
            selected: None,
            link: None,
            feed: None,
            summaries: Default::default(),
            snapshot: None,
            issue: None,
            panel: None,
            history: None,
            next_model: None,
            retry_at: None,
            attempts: 0,
            reopen: None,
            restore_focus: false,
            editor: 1,
            resumed_draft: None,
            text: Zeroizing::default(),
            side: Default::default(),
            compaction: None,
            drafts: Drafts::default(),
            files: Default::default(),
            signed_in_as: None,
        }
    }

    pub fn state(&self, busy: bool) -> WorkState {
        let snapshot = self.snapshot.as_ref();
        let page = snapshot.and_then(|state| match &state.page {
            Page::Projects(groups) => Some((state, groups)),
            _ => None,
        });
        let (projects, list) = page
            .map(|(state, groups)| self.list(state, groups))
            .unwrap_or_default();
        let chat = snapshot.and_then(|state| {
            let detail = state.chat()?;
            let can_edit = state.can_send && !state.unresolved && self.history.is_none();
            let can_send = can_edit && state.question().is_none() && !self.compacting();
            let root = &detail.session.project_root;
            let project = state
                .navigation
                .recent_projects
                .iter()
                .chain(state.navigation.default_project.iter())
                .find(|p| !p.truncated && p.root == *root);
            Some(Chat {
                id: detail.session.id.clone(),
                project: project_name(project.and_then(|p| p.display_name.as_deref()), root),
                rows_epoch: detail.rows_epoch,
                title: detail.session.title.clone(),
                model: detail.session.model.clone(),
                next_model: self.next_model.clone(),
                run: state.run().map(String::from),
                mode: detail.session.permission_mode.into(),
                settings_revision: detail
                    .session
                    .config_revision
                    .filter(|_| can_edit && detail.store_incarnation.is_some()),
                can_send,
                can_choose_model: can_send && state.run().is_none(),
                earlier: detail.before.is_some(),
                history: self.history.as_ref().map(|h| HistoryPosition {
                    older: h.has_older(),
                    newer: h.has_newer(),
                }),
                editing: state.editing.clone(),
                queue_revision: detail.queue.revision,
                queued: detail
                    .queue
                    .items
                    .iter()
                    .filter(|item| item.session_id == detail.session.id)
                    .map(|item| WaitingMessage {
                        id: item.queue_id.clone(),
                        preview: detail.queue_previews.contains(&item.queue_id),
                        text: item.text.clone(),
                        attachments: !item.attachments.is_empty(),
                    })
                    .collect(),
                review: Review::current(state),
                editor: self.editor,
                draft_scope: self.draft_scope(),
                draft: self.text.to_string(),
                agents: state
                    .children
                    .as_ref()
                    .map(|rows| rows.iter().map(super::ActiveAgent::from).collect()),
                aside: self.side.turns.last().map(|turn| turn.status),
                compacting: self.compacting(),
                attachments: self.files.active.iter().map(|file| file.view()).collect(),
            })
        });
        #[cfg(any(target_os = "ios", test))]
        let (phone, chat, list) = self.present_phone(chat, list);
        WorkState {
            #[cfg(any(target_os = "ios", test))]
            workspace: self.workspaces(),
            #[cfg(any(target_os = "ios", test))]
            phone,
            ticket: self.ticket,
            session_scope: self.session_scope,
            stage: self.stage,
            dev_relay: self.dev_relay,
            busy,
            resuming: false,
            account: self.account.as_ref().map(User::from),
            computers: self
                .peers
                .iter()
                .map(|p| self.display(Peer::new(p, &self.peers)))
                .collect(),
            connected: self.activity.connected.clone(),
            matches: self.show_matches(),
            activity: self.activity.items(),
            selected: self
                .selected
                .clone()
                .filter(|_| self.account.is_some())
                .map(|p| self.display(p)),
            retrying: self.retry_at.is_some(),
            projects,
            list,
            preferences_unsaved: self.library.unsaved,
            more_projects: page
                .is_some_and(|(s, p)| s.catalog.is_none() && p.next_cursor.is_some()),
            chat,
            panel: self.panel.as_ref().and_then(|panel| match panel {
                PanelState::Choosing(_) => None,
                PanelState::Maintenance(s) => Some(Panel::Maintenance {
                    snapshot: s.snapshot.clone(),
                }),
                PanelState::Features(info) => Some(Panel::Features { info: info.clone() }),
                PanelState::Output(output) => Some(Panel::FullOutput {
                    reader: output.reader.clone(),
                }),
                PanelState::Tool(id) => Some(Panel::PreviewTool {
                    report: self.row(id).map(super::ToolReport::from),
                }),
                PanelState::Agents => Some(Panel::Agents),
                PanelState::Side => Some(Panel::Side {
                    turns: self.side.turns.clone(),
                }),
                PanelState::Commands(list) => Some(Panel::Commands {
                    choices: list.iter().map(super::CommandChoice::from).collect(),
                }),
                PanelState::Folders { page, hidden } => Some(Panel::Folders {
                    page: super::DirectoryPage::new(page, *hidden),
                }),
                PanelState::Trust { status, selecting } => Some(Panel::Trust {
                    info: super::TrustInfo::new(status, *selecting),
                }),
                PanelState::Preview(file) => Some(Panel::Preview {
                    stream: file.stream.clone(),
                }),
                PanelState::Models(project, choices, saved) => Some(Panel::Models {
                    saved: saved.clone(),
                    project: project.clone(),
                    choices: choices.clone(),
                }),
                PanelState::Details(details) => Some(Panel::Details {
                    info: Inspection::from(details.as_ref()),
                }),
            }),
            issue: self.issue,
            notice: snapshot.and_then(|s| s.notice),
            unresolved: snapshot.is_some_and(|s| s.unresolved),
        }
    }

    pub fn rows(&self) -> &[TimelineItem] {
        #[cfg(any(target_os = "ios", test))]
        if let Some(rows) = self.phone.rows() {
            return rows;
        }
        if let Some(page) = &self.history {
            return &page.items;
        }
        self.snapshot
            .as_ref()
            .and_then(Snapshot::chat)
            .map(|chat| chat.timeline.as_slice())
            .unwrap_or_default()
    }

    pub fn clear_session(&mut self, stage: Stage, issue: Option<Issue>) {
        // Invalidate every existing action and editor, even on the same account.
        *self = Self {
            ticket: self.ticket,
            session_scope: self.session_scope + 1,
            profile: self.profile,
            editor: self.editor + 1,
            stage,
            issue,
            ..Self::new(self.dev_relay)
        };
    }

    pub fn draft_scope(&self) -> u64 {
        self.resumed_draft
            .filter(|(editor, _)| *editor == self.editor)
            .map_or(self.editor, |(_, scope)| scope)
    }

    pub fn edit(&mut self, editor: u64, text: Zeroizing<String>) -> bool {
        if self.editor == editor && self.stage == Stage::Conversation && self.text != text {
            self.text = text;
            true
        } else {
            false
        }
    }

    fn save_draft(&mut self) {
        self.persist_editor();
        if let Some((host, view)) = self.selected.as_ref().zip(self.snapshot.as_ref()) {
            self.files.save(&host.endpoint, view);
            self.drafts
                .save(&host.endpoint, view, std::mem::take(&mut *self.text));
        }
        self.text = Zeroizing::default();
        self.editor += 1;
    }

    pub fn detach(&mut self) {
        self.save_draft();
        self.link = None;
        self.side = Default::default();
        self.compaction = None;
        self.feed = None;
        *self.summaries = Default::default();
        self.snapshot = None;
        self.next_model = None;
        self.panel = None;
        self.history = None;
        self.retry_at = None;
        #[cfg(any(target_os = "ios", test))]
        self.phone.cancel_shortcut();
    }

    fn detach_for_reconnect(&mut self) {
        // Preserve the back stack for a task we can reopen. A pending
        // project creation must never be carried over to a new link.
        #[cfg(any(target_os = "ios", test))]
        let direct = self.reopen.is_some() && self.phone.shortcut.is_some();
        self.detach();
        #[cfg(any(target_os = "ios", test))]
        if direct {
            self.phone.shortcut = Some(Default::default());
        }
    }

    pub fn suspend(&mut self) {
        self.detach_for_reconnect();
        #[cfg(any(target_os = "ios", test))]
        self.phone.suspend();
        self.files.interrupt();
        self.stage = Stage::Suspended;
        self.issue = None;
        self.account = None;
        self.peers.clear();
        self.matches = None;
        self.activity = Default::default();
        // Preserve only the target identity for the same verified account.
        if let Some(host) = &mut self.selected {
            host.name.clear();
            host.listed = false;
        }
    }

    pub fn lose(&mut self, issue: Issue) {
        self.detach_for_reconnect();
        self.issue = Some(issue);
        self.stage = Stage::Disconnected;
        if self
            .selected
            .as_ref()
            .is_some_and(|host| host.pairing == PairState::Paired)
            && self.attempts < 3
            && matches!(issue, Issue::Remote(Problem::Offline) | Issue::Unavailable)
        {
            self.retry_at = Some(Instant::now() + Duration::from_secs(2 << self.attempts));
            self.attempts += 1;
        }
    }

    pub fn join(&mut self, code: Option<Zeroizing<String>>) -> Option<Request> {
        self.join_with_stage(code, Stage::Connecting)
    }

    fn join_with_stage(
        &mut self,
        code: Option<Zeroizing<String>>,
        stage: Stage,
    ) -> Option<Request> {
        let host = self.selected.as_ref()?.endpoint.clone();
        self.stage = stage;
        self.issue = None;
        self.retry_at = None;
        let expected_store = self
            .library
            .focus()
            .filter(|focus| focus.host == host && focus.task == self.reopen)
            .map(|focus| focus.store.clone());
        #[cfg(any(target_os = "ios", test))]
        let expected_store = expected_store.or_else(|| {
            self.activity
                .spaces
                .get(&host)
                .map(|(store, _)| store.clone())
        });
        Some(Request::Remote(Action::Join {
            expected_store,
            host,
            code,
            reopen: self.reopen.clone(),
        }))
    }

    pub fn on_link(&self, operation: Operation) -> Option<Request> {
        Some(Request::Remote(Action::On(self.link?, operation)))
    }

    pub fn install(&mut self, mut state: Snapshot, refresh: bool) {
        let old = self.snapshot.as_ref();
        let switched = old.is_none_or(|previous| {
            previous.task() != state.task()
                || previous
                    .chat()
                    .zip(state.chat())
                    .is_some_and(|(a, b)| a.store_incarnation != b.store_incarnation)
        });
        let model_changed = old
            .and_then(Snapshot::chat)
            .zip(state.chat())
            .is_some_and(|(a, b)| a.session.model != b.session.model);
        if switched {
            self.save_draft();
            self.side = Default::default();
            self.compaction = None;
            if let Some(host) = &self.selected {
                self.files.restore(&host.endpoint, &state);
                self.text = self
                    .drafts
                    .take(&host.endpoint, &state)
                    .or_else(|| self.saved_draft(&state))
                    .unwrap_or_default();
            }
            self.panel = None;
            self.history = None;
        } else if let Some(old) = old {
            if refresh && state.notice.is_none() {
                state.notice = old.notice;
            }
            // A child can request a write just after another controller
            // approved its launch. Don't label that new request as closed.
            if state.question().is_some() && state.notice == Some(Notice::RequestClosed) {
                state.notice = None;
            }
            if old.question().is_some() && state.question().is_none() && refresh {
                state.notice = Some(Notice::RequestClosed);
            }
            if self.history.as_ref().is_some_and(|p| !p.is_current(&state)) {
                self.history = None;
                state.notice = Some(Notice::Changed);
            }
            let stale = match &self.panel {
                Some(PanelState::Output(output)) => state.chat().is_none_or(|chat| {
                    chat.session.id != output.row.task_id
                        || chat.rows_epoch != output.row.rows_epoch
                }),
                Some(PanelState::Details(info)) => {
                    !info.is_current(old, &state, self.next_model.as_deref())
                }
                Some(PanelState::Models(None, _, _)) => {
                    model_changed
                        || state.run().is_some()
                        || state.unresolved
                        || state.question().is_some()
                }
                Some(PanelState::Models(Some(root), _, _)) => {
                    !matches!(&state.page, Page::Projects(page) if page.groups.iter().any(|g| g.project.root == *root && !g.project.truncated))
                }
                _ => false,
            };
            if stale {
                self.panel = None;
            }
        }
        if switched
            || model_changed
            || state.run().is_some()
            || (!refresh
                && matches!(
                    state.notice,
                    Some(Notice::Sent | Notice::Queued | Notice::Steered)
                ))
        {
            self.next_model = None;
        }
        self.remember_order(&state);
        self.reopen = state.task().map(String::from);
        if switched && let Some(host) = &self.selected {
            self.library.remember(
                state
                    .chat()
                    .map_or(state.navigation.store_incarnation.as_ref(), |c| {
                        c.store_incarnation.as_ref()
                    })
                    .filter(|store| !store.is_empty())
                    .map(|store| crate::storage::library::Focus {
                        host: host.endpoint.clone(),
                        store: store.clone(),
                        task: self.reopen.clone(),
                    }),
            );
        }
        self.stage = if state.chat().is_some() {
            Stage::Conversation
        } else {
            Stage::Projects
        };
        self.snapshot = Some(state);
        self.read_visible();
    }

    pub fn received(
        &mut self,
        reply: Reply,
        refresh: bool,
        sending: bool,
        edited: bool,
    ) -> Option<Request> {
        match reply {
            Reply::SignedOut(reason) => self.clear_session(Stage::SignedOut, reason),
            Reply::Blocked(issue) => self.clear_session(Stage::Blocked, Some(issue)),
            Reply::SignedIn(info) => {
                if self.signed_in_as != Some(info.id) {
                    let restore = self.signed_in_as.is_none() && self.stage == Stage::Restoring;
                    self.clear_session(Stage::Computers, None);
                    if let Some(profile) = self.profile {
                        self.library = crate::storage::library::Library::load(profile, info.id);
                        self.restore_focus = restore;
                        if !restore {
                            self.library.remember(None);
                        }
                    }
                }
                self.signed_in_as = Some(info.id);
                self.account = Some(info);
                #[cfg(any(target_os = "ios", test))]
                if self.launch_phone() {
                    return None;
                }
                // Keep the launch screen until we can open the saved destination
                // or know that the user actually needs the computer picker.
                self.stage = if self.restore_focus && self.library.focus().is_some() {
                    Stage::Restoring
                } else {
                    Stage::Computers
                };
                return Some(Request::Discover);
            }
            Reply::Computers(result) => {
                self.stage = Stage::Computers;
                self.peers.clear();
                match result {
                    Ok(directory) => {
                        self.peers = directory.peers;
                        self.activity.inbox = Some(directory.inbox);
                        self.activity.refresh();
                        self.issue = None;
                        if std::mem::take(&mut self.restore_focus)
                            && let Some(focus) = self.library.focus()
                            && let Some(host) = self.peers.iter().find(|peer| {
                                peer.endpoint() == focus.host && peer.state == PairState::Paired
                            })
                        {
                            self.selected = Some(Peer::new(host, &self.peers));
                            self.reopen.clone_from(&focus.task);
                            #[cfg(any(target_os = "ios", test))]
                            if focus.task.is_some() {
                                self.phone.shortcut = Some(Default::default());
                            }
                            return self.join_with_stage(None, Stage::Restoring);
                        }
                        if let Some(previous) = self.selected.take()
                            && previous.pairing == PairState::Paired
                            && let Some(host) = self.peers.iter().find(|p| {
                                p.endpoint() == previous.endpoint && p.state == PairState::Paired
                            })
                        {
                            self.selected = Some(Peer::new(host, &self.peers));
                            return self.join(None);
                        }
                        self.library.remember(None);
                    }
                    Err(issue) => {
                        self.issue = Some(issue);
                        self.activity = Default::default();
                    }
                }
                self.selected = None;
                self.reopen = None;
                #[cfg(any(target_os = "ios", test))]
                self.phone.cancel_shortcut();
            }
            Reply::Remote(Ok(update)) => match *update {
                Update::Connected {
                    id,
                    feed,
                    summaries,
                    state,
                } => {
                    self.link = Some(id);
                    self.feed = Some(feed);
                    self.summaries = summaries;
                    self.attempts = 0;
                    if let Some(host) = &mut self.selected {
                        host.pairing = PairState::Paired;
                        if let Some(row) = self
                            .peers
                            .iter_mut()
                            .find(|p| p.endpoint() == host.endpoint)
                        {
                            row.state = PairState::Paired;
                        }
                    }
                    self.install(state, false);
                    #[cfg(any(target_os = "ios", test))]
                    return self.finish_shortcut();
                }
                Update::Viewed(state) => {
                    if sending
                        && !matches!(
                            state.notice,
                            Some(Notice::Changed | Notice::Refused | Notice::NotSent)
                        )
                    {
                        self.files.active.clear();
                        if !edited {
                            self.text = Zeroizing::default();
                            self.editor += 1;
                        }
                    }
                    self.install(state, refresh);
                }
                Update::Maintenance(s) => self.panel = Some(PanelState::Maintenance(s)),
                Update::Features(s) => self.panel = Some(PanelState::Features(s)),
                Update::Matches(results) => self.found(results),
                Update::Organized { view, change } => {
                    self.finished_change(&view, &change);
                    self.install(view, false);
                }
                Update::Models(models, saved) => {
                    if let Some(PanelState::Choosing(project)) = self.panel.take() {
                        if models.is_empty() {
                            self.issue = Some(Problem::NoModel.into());
                        } else {
                            self.panel = Some(PanelState::Models(project, models, saved));
                        }
                    }
                }
                Update::Asked => self.side.accepted(),
                Update::Compacting(job) => self.compaction = Some(job),
                Update::Commands(choices) => self.panel = Some(PanelState::Commands(choices)),
                Update::Trust { status, selecting } => {
                    self.panel = Some(PanelState::Trust { status, selecting })
                }
                Update::Folders {
                    mut page,
                    hidden,
                    more,
                } => {
                    if more
                        && let Some(PanelState::Folders {
                            page: old,
                            hidden: old_hidden,
                        }) = &mut self.panel
                        && *old_hidden == hidden
                        && old.path == page.path
                    {
                        let mut seen = old
                            .entries
                            .iter()
                            .map(|entry| entry.path.clone())
                            .collect::<std::collections::HashSet<_>>();
                        page.entries.retain(|entry| seen.insert(entry.path.clone()));
                        old.entries.append(&mut page.entries);
                        old.next = page.next;
                    } else {
                        self.panel = Some(PanelState::Folders { page, hidden });
                    }
                }
                Update::Selected { view, root } => {
                    self.install(view, false);
                    self.panel = None;
                    return self.accept(Intent::StartTask { project: root });
                }
                Update::Uploading(files) => self.files.active.extend(files),
                Update::Discarded => (),
                Update::Downloading(file) => self.panel = Some(PanelState::Preview(file)),
                Update::Details(info) => self.panel = Some(PanelState::Details(info)),
                Update::Expanded(output) => self.panel = Some(PanelState::Output(output)),
                Update::History(page) => {
                    if self.snapshot.as_ref().is_some_and(|s| page.is_current(s)) {
                        self.history = Some(page);
                    } else {
                        self.issue = Some(Problem::Changed.into());
                    }
                }
                Update::Left | Update::Forgotten => {
                    #[cfg(any(target_os = "ios", test))]
                    if matches!(*update, Update::Left) && self.phone.visible() {
                        return None;
                    }
                    if matches!(*update, Update::Forgotten)
                        && let Some(host) = &self.selected
                    {
                        self.drafts.forget(&host.endpoint);
                        self.library.forget(&host.endpoint);
                        self.matches = None;
                        self.files.forget(&host.endpoint);
                    }
                    self.selected = None;
                    self.reopen = None;
                    self.library.remember(None);
                    self.stage = Stage::Computers;
                    return Some(Request::Discover);
                }
            },
            Reply::Remote(Err(issue)) => {
                #[cfg(any(target_os = "ios", test))]
                if self.stage == Stage::Projects {
                    self.phone.cancel_shortcut();
                }
                self.side.rejected();
                if self.link.is_none()
                    || matches!(
                        issue,
                        Issue::Remote(
                            Problem::Offline
                                | Problem::Revoked
                                | Problem::Invalid
                                | Problem::Incompatible
                        ) | Issue::Plan
                            | Issue::VerifyEmail
                            | Issue::Expired
                            | Issue::Locked
                            | Issue::Storage
                            | Issue::Unavailable
                            | Issue::RateLimited
                            | Issue::EligibilityUnavailable
                    )
                {
                    if sending {
                        self.files.active.clear();
                        if !edited {
                            self.text = Zeroizing::default();
                        }
                    }
                    self.lose(issue);
                } else {
                    self.issue = Some(issue);
                    if matches!(self.panel, Some(PanelState::Choosing(_))) {
                        self.panel = None;
                    }
                    if !refresh
                        && matches!(
                            issue,
                            Issue::Remote(Problem::Changed | Problem::PendingSend)
                        )
                    {
                        return self.on_link(Operation::Refresh);
                    }
                }
            }
        }
        None
    }
}
