//! The selected computer lives only for this verified foreground session.
//! Selection is by endpoint ID. All traffic is scoped to a single link.
mod controls;
mod live;
mod view;

use std::{cell::RefCell, rc::Rc, time::Duration};

use gpui::{Context, ListAlignment, ListState, Task, Window, px};
use maple_work_mobile::{
    Computer, Issue, Request,
    remote::{
        Action, Details, Drafts, History, HistoryRequest, LinkId, Notice, Operation, Page,
        PairState, Problem, Snapshot, Update,
    },
    tasks::{Event, PermissionMode},
};
use maple_work_ui::ios::Field;
use zeroize::Zeroizing;

use super::{Screen, Work};

pub(super) type SessionDrafts = Rc<RefCell<Drafts>>;

struct Review {
    request: String,
    step: usize,
    selections: Vec<Vec<String>>,
}

enum Pane {
    Pair,
    Opening,
    Lost,
    Forget,
    Work,
    Modes,
    ConfirmFull,
    Review(Review),
    Queue,
    History {
        page: Box<History>,
        list: ListState,
        rows: Rc<Vec<live::Row>>,
    },
    Details(Option<Box<Details>>),
    Models {
        target: ModelTarget,
        models: Vec<String>,
    },
}

#[derive(Clone)]
enum ModelTarget {
    Project(String),
    NextTurn(String),
}

#[derive(Default, PartialEq, Eq)]
enum Wait {
    #[default]
    Idle,
    Connecting,
    Refresh,
    Command,
    Sending,
    Leaving,
}

pub(super) struct Remote {
    peer: Computer,
    suffix: String,
    link: Option<LinkId>,
    snapshot: Option<Snapshot>,
    pane: Pane,
    field: Option<Field>,
    issue: Option<Issue>,
    busy: Wait,
    list: ListState,
    rows: Rc<Vec<live::Row>>,
    accessible: view::Elements,
    feed: Option<Task<()>>,
    heartbeat: Option<Task<()>>,
    reconnect: Option<Task<()>>,
    dirty: bool,
    attempts: u8,
    reopen: Option<String>,
    drafts: SessionDrafts,
    sending: Option<String>,
    next_model: Option<String>,
}

impl Remote {
    fn new(peer: &Computer, suffix: String, drafts: SessionDrafts, window: &Window) -> Self {
        let pair = peer.state == PairState::New;
        Self {
            peer: peer.clone(),
            suffix,
            link: None,
            snapshot: None,
            pane: if pair { Pane::Pair } else { Pane::Opening },
            field: pair.then(|| Field::pairing_code(window)),
            issue: None,
            busy: Wait::Idle,
            list: ListState::new(0, ListAlignment::Bottom, px(350.)),
            rows: Rc::default(),
            accessible: view::Elements::default(),
            feed: None,
            heartbeat: None,
            reconnect: None,
            dirty: false,
            attempts: 0,
            reopen: None,
            drafts,
            sending: None,
            next_model: None,
        }
    }

    fn capture_draft(&mut self) {
        if let Some(field) = self.field.take()
            && let Some(snapshot) = &self.snapshot
            && matches!(self.pane, Pane::Work)
        {
            self.drafts
                .borrow_mut()
                .save(self.peer.endpoint(), snapshot, field.take());
        }
    }

    fn set_pane(&mut self, pane: Pane, window: &Window) {
        self.capture_draft();
        self.pane = pane;
        self.sync_field(window);
    }

    fn sync_field(&mut self, window: &Window) {
        let entry = matches!(self.pane, Pane::Work)
            && self.snapshot.as_ref().is_some_and(|s| {
                s.chat().is_some() && s.can_send && !s.unresolved && s.question().is_none()
            });
        if matches!(self.pane, Pane::Review(_))
            && matches!(self.snapshot.as_ref().and_then(Snapshot::question),
            Some(Event::Question {questions,..}) if questions.iter().all(|q|q.permission.is_none() && q.id!="permission"))
        {
            self.field.get_or_insert_with(|| Field::composer(window));
        } else if entry {
            let field = self.field.get_or_insert_with(|| Field::composer(window));
            if let Some(text) = self
                .snapshot
                .as_ref()
                .and_then(|s| self.drafts.borrow_mut().take(self.peer.endpoint(), s))
            {
                field.restore_draft(&text);
            }
        } else if matches!(self.pane, Pane::Pair) {
            self.field
                .get_or_insert_with(|| Field::pairing_code(window));
        } else {
            self.capture_draft();
        }
    }

    fn reset_link(&mut self) {
        self.capture_draft();
        self.link = None;
        self.next_model = None;
        self.snapshot = None;
        self.feed = None;
        self.heartbeat = None;
        self.reconnect = None;
        self.dirty = false;
        self.busy = Wait::Idle;
        self.sending = None;
        self.list.reset(0);
        self.rows = Rc::default();
    }

    fn install(&mut self, mut state: Snapshot, wait: Wait, window: &Window) {
        let next = state.task().map(str::to_owned);
        let switched = self.reopen != next
            || self
                .snapshot
                .as_ref()
                .and_then(Snapshot::chat)
                .zip(state.chat())
                .is_some_and(|(a, b)| a.store_incarnation != b.store_incarnation);
        let model_changed = self
            .snapshot
            .as_ref()
            .and_then(Snapshot::chat)
            .zip(state.chat())
            .is_some_and(|(a, b)| a.session.model != b.session.model);
        if switched
            || model_changed
            || state.run().is_some()
            || matches!(
                state.notice,
                Some(Notice::Sent | Notice::Queued | Notice::Steered)
            )
        {
            self.next_model = None;
        }
        if switched {
            self.capture_draft();
            self.sending = None;
        }
        if let Some(text) = self.sending.take()
            && matches!(
                state.notice,
                Some(Notice::Changed | Notice::Refused | Notice::NotSent)
            )
        {
            self.drafts
                .borrow_mut()
                .save(self.peer.endpoint(), &state, text);
        }
        if wait == Wait::Refresh && !switched {
            if state.notice.is_none() {
                state.notice = self.snapshot.as_ref().and_then(|s| s.notice);
            }
            let stale = match &self.pane {
                Pane::Review(review) => {
                    !matches!(state.question(), Some(Event::Question {request_id,questions,..}) if &review.request==request_id && review.selections.len() == questions.len())
                }
                Pane::History { page, .. } => !page.is_current(&state),
                Pane::Details(Some(info)) => !self.snapshot.as_ref().is_some_and(|previous| {
                    info.is_current(previous, &state, self.next_model.as_deref())
                }),
                Pane::Models {
                    target: ModelTarget::NextTurn(_),
                    ..
                } => model_changed || state.run().is_some() || state.unresolved,
                Pane::Modes | Pane::ConfirmFull => !self
                    .snapshot
                    .as_ref()
                    .is_some_and(|old| old.same_settings(&state)),
                _ => false,
            };
            if stale {
                // Another controller may already have resolved this request.
                // Do not direct the user back to a review which no longer exists.
                state.notice = Some(
                    if matches!(self.pane, Pane::Review(_)) && state.question().is_none() {
                        Notice::RequestClosed
                    } else {
                        Notice::Changed
                    },
                );
                self.field = None;
                self.pane = Pane::Work;
            }
        } else {
            if !matches!(self.pane, Pane::Work) {
                // A question field may contain input typed while waiting for
                // a reply. Never turn it into the next task message.
                self.field = None;
            }
            self.pane = Pane::Work;
        }
        self.update_list(&state, switched, window);
        self.reopen = next;
        self.snapshot = Some(state);
        self.sync_field(window);
    }
}

impl Work {
    pub(super) fn select_host(
        &mut self,
        peer: &Computer,
        suffix: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Screen::Connect(discovery) = &self.screen else {
            return;
        };
        if self.remote.is_some() {
            return;
        }
        self.expiry = None;
        self.remote = Some(Remote::new(peer, suffix, discovery.drafts.clone(), window));
        if peer.state != PairState::New {
            self.join(None, window, cx);
        }
        cx.notify();
    }

    fn join(
        &mut self,
        code: Option<Zeroizing<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        if remote.busy != Wait::Idle || (code.is_some() && !matches!(remote.pane, Pane::Pair)) {
            return;
        }
        remote.reconnect = None;
        remote.issue = None;
        remote.busy = Wait::Connecting;
        remote.set_pane(Pane::Opening, window);
        let action = Action::Join {
            host: remote.peer.endpoint().into(),
            code,
            reopen: remote.reopen.clone(),
        };
        self.send(Request::Remote(action), window, cx);
    }

    fn computers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        if let Some(id) = remote.link {
            remote.reset_link();
            remote.busy = Wait::Leaving;
            remote.pane = Pane::Opening;
            return self.send(Request::Remote(Action::Leave(id)), window, cx);
        }
        self.remote = None;
        self.send(Request::Discover, window, cx);
    }

    fn perform(&mut self, op: Operation, window: &mut Window, cx: &mut Context<Self>) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        let Some(id) = remote.link else { return };
        if remote.busy != Wait::Idle {
            return;
        }
        remote.issue = None;
        remote.busy = match op {
            Operation::Refresh => Wait::Refresh,
            Operation::Send { ref text, .. } => {
                remote.sending = (!text.is_empty()).then(|| text.clone());
                Wait::Sending
            }
            _ => Wait::Command,
        };
        self.send(Request::Remote(Action::On(id, op)), window, cx);
    }

    pub(super) fn received(
        &mut self,
        result: Result<Box<Update>, Issue>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        let wait = std::mem::take(&mut remote.busy);
        match result.map(|update| *update) {
            Ok(update @ (Update::Left | Update::Forgotten)) => {
                if matches!(update, Update::Forgotten) {
                    remote.drafts.borrow_mut().forget(remote.peer.endpoint());
                }
                self.remote = None;
                return self.send(Request::Discover, window, cx);
            }
            Ok(Update::Connected { id, feed, state }) => {
                remote.link = Some(id);
                remote.peer.state = PairState::Paired;
                remote.attempts = 0;
                remote.install(state, wait, window);
                remote.listen(id, feed, window, cx);
            }
            Ok(Update::Viewed(state)) => remote.install(state, wait, window),
            Ok(Update::History(page)) => {
                if remote.snapshot.as_ref().is_some_and(|s| page.is_current(s)) {
                    let rows = Rc::new(
                        page.items
                            .iter()
                            .map(|item| live::Row::new(item, window))
                            .collect(),
                    );
                    let list = ListState::new(page.items.len(), ListAlignment::Bottom, px(350.));
                    remote.set_pane(Pane::History { page, rows, list }, window);
                } else {
                    remote.issue = Some(Problem::Changed.into());
                    remote.dirty = true;
                }
            }
            Ok(Update::Details(info)) => {
                if let Pane::Details(pending) = &mut remote.pane
                    && remote.snapshot.as_ref().and_then(Snapshot::task) == Some(info.task.as_str())
                {
                    *pending = Some(info);
                }
            }
            Ok(Update::Models(models)) => {
                if let Pane::Models {
                    models: choices, ..
                } = &mut remote.pane
                {
                    *choices = models;
                    if choices.is_empty() {
                        remote.issue = Some(Problem::NoModel.into());
                    }
                }
            }
            Err(issue) => {
                if wait == Wait::Leaving {
                    self.remote = None;
                    return self.send(Request::Discover, window, cx);
                }
                if wait == Wait::Connecting
                    && remote.peer.state == PairState::New
                    && matches!(
                        issue,
                        Issue::Remote(
                            Problem::FreshCode | Problem::InvalidCode | Problem::NeedWindow
                        )
                    )
                {
                    remote.set_pane(Pane::Pair, window);
                    remote.issue = Some(issue);
                    return;
                }
                if remote.link.is_none()
                    || matches!(
                        issue,
                        Issue::Remote(Problem::Offline | Problem::Revoked | Problem::Invalid)
                            | Issue::Plan
                            | Issue::VerifyEmail
                            | Issue::Expired
                            | Issue::Storage
                            | Issue::Locked
                            | Issue::Unavailable
                            | Issue::RateLimited
                            | Issue::EligibilityUnavailable
                    )
                {
                    return self.lost(issue, window, cx);
                }
                if let Some(text) = remote.sending.take()
                    && let Some(field) = &remote.field
                {
                    field.restore_draft(&text);
                }
                remote.issue = Some(issue);
                if wait != Wait::Refresh
                    && matches!(
                        issue,
                        Issue::Remote(Problem::Changed | Problem::PendingSend)
                    )
                {
                    remote.dirty = true;
                }
            }
        }
        if remote.dirty {
            remote.dirty = false;
            self.perform(Operation::Refresh, window, cx);
        }
    }
}

pub(super) fn problem_label(issue: Problem) -> &'static str {
    match issue {
        Problem::Offline => "ios-host-offline",
        Problem::Revoked => "ios-host-revoked",
        Problem::Incompatible => "ios-host-incompatible",
        Problem::Invalid => "ios-host-invalid",
        Problem::NeedWindow => "ios-host-window",
        Problem::InvalidCode => "ios-host-invalid-code",
        Problem::FreshCode => "ios-host-fresh-code",
        Problem::Pending => "ios-host-pending",
        Problem::Changed => "ios-task-changed",
        Problem::Refused => "ios-task-refused",
        Problem::NoModel => "ios-task-model-missing",
        Problem::PendingSend => "ios-task-pending",
        Problem::CannotSend => "ios-task-cannot-send",
        Problem::UnsupportedCommand => "ios-task-no-command",
    }
}
