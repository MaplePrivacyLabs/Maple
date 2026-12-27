//! Turn an explicit user action into at most one job, pinned to this model.
//! Reconnects may issue reads or receipt lookups, never replay these jobs.
use super::{
    model::{Model, PanelState},
    view::*,
};
use crate::{
    Credentials, Issue, Request,
    remote::{Action, HistoryRequest, Operation, Page, PairState, Problem},
    tasks::{self, Event, MessageAction, PermissionDecision, Section},
};
use zeroize::Zeroizing;

impl Model {
    pub fn accept(&mut self, intent: Intent) -> Option<Request> {
        self.issue = None;
        if let Some(state) = &mut self.snapshot {
            state.notice = None;
        }
        match self.command(intent) {
            Ok(request) => request,
            Err(issue) => {
                self.issue = Some(issue);
                None
            }
        }
    }

    pub(super) fn command(&mut self, intent: Intent) -> Result<Option<Request>, Issue> {
        // Sidebar actions are destination-specific. A local ID must never
        // be interpreted by the remote browser (or the reverse).
        match intent {
            Intent::Workspaces | Intent::OpenPhoneChat { .. } | Intent::AllPhoneChats => {
                return self.show_phone(intent);
            }
            Intent::DeletePhoneChat {
                id,
                confirmed: true,
            } => return self.delete_phone_chat(id),
            Intent::OpenWorkspaceTask { .. } | Intent::NewWorkspaceTask { .. } => {
                return self.open_workspace(intent);
            }
            Intent::Connect { .. } if self.stage != Stage::Computers => {
                return self.open_workspace(intent);
            }
            _ => {}
        }
        if !matches!(intent, Intent::SignOut)
            && (self.phone.visible() || matches!(intent, Intent::ThisPhone))
        {
            return self.on_phone(intent);
        }
        if let Some(result) = self.builtin(&intent) {
            return result;
        }
        let changed = Issue::Remote(Problem::Changed);
        let operation = match intent {
            Intent::SignIn { email, password } if self.stage == Stage::SignedOut => {
                return Ok(Some(Request::SignIn(Credentials::new(email, password)?)));
            }
            Intent::Register {
                email,
                password,
                confirmation,
            } if self.stage == Stage::SignedOut => {
                return Ok(Some(Request::SignIn(Credentials::register(
                    email,
                    password,
                    confirmation,
                )?)));
            }
            Intent::Browser { login } if self.stage == Stage::SignedOut && self.dev_relay => {
                return Ok(Some(Request::Browser(login.take()?)));
            }
            Intent::Restore if self.stage == Stage::Blocked => {
                self.stage = Stage::Restoring;
                return Ok(Some(Request::Restore));
            }
            Intent::SignOut if self.account.is_some() || self.stage == Stage::Blocked => {
                self.library.clear_drafts();
                self.clear_session(Stage::Restoring, None);
                return Ok(Some(Request::SignOut));
            }
            Intent::Find { text, more } => return self.find(text, more),
            Intent::OpenMatch { endpoint, task } => return self.open_found(endpoint, task),
            Intent::Nickname { endpoint, value } => return self.nickname(endpoint, value),
            Intent::Features { action } if self.stage == Stage::Projects => {
                use crate::remote::features::FeatureAction;
                if !matches!(action, FeatureAction::Read)
                    && !matches!(&self.panel,Some(PanelState::Features(choices)) if choices.permits(&action))
                {
                    return Err(changed);
                }
                Operation::Features(action)
            }
            Intent::Maintenance { action } if self.stage == Stage::Projects => {
                use crate::remote::maintenance::{Command, UpdateAction};
                if matches!(action, UpdateAction::Install { .. })
                    && self.snapshot.as_ref().is_none_or(|s| s.unresolved)
                {
                    return Err(Problem::PendingSend.into());
                }
                let command = match &mut self.panel {
                    Some(PanelState::Maintenance(s)) => s.take(action)?,
                    None if matches!(action, UpdateAction::Status) => Command::Status,
                    _ => return Err(changed),
                };
                Operation::Maintenance(command)
            }
            Intent::Organize { action } if self.stage == Stage::Projects => {
                return self.organize(action);
            }
            Intent::Discover if self.stage == Stage::Computers => {
                return Ok(Some(Request::Discover));
            }
            Intent::Connect { endpoint } => return self.connect(endpoint, None),
            Intent::Pair { endpoint, code } => {
                return self.connect(endpoint, Some(Zeroizing::new(code)));
            }
            Intent::Reconnect
                if self.stage == Stage::Disconnected
                    && self
                        .selected
                        .as_ref()
                        .is_some_and(|p| p.pairing != PairState::New) =>
            {
                self.attempts = 0;
                return Ok(self.join(None));
            }
            Intent::Forget { endpoint } => {
                if !self
                    .selected
                    .as_ref()
                    .is_some_and(|host| host.endpoint == endpoint && host.pairing != PairState::New)
                    && !(self.stage == Stage::Computers
                        && self
                            .peers
                            .iter()
                            .any(|h| h.endpoint() == endpoint && h.state != PairState::New))
                {
                    return Err(changed);
                }
                if self.selected.is_none() {
                    let peer = self
                        .peers
                        .iter()
                        .find(|p| p.endpoint() == endpoint)
                        .ok_or(changed)?;
                    self.selected = Some(Peer::new(peer, &self.peers));
                }
                self.detach();
                self.stage = Stage::Connecting;
                return Ok(Some(Request::Remote(Action::Forget { host: endpoint })));
            }
            Intent::Computers if self.selected.is_some() => {
                let link = self.link;
                self.detach();
                self.selected = None;
                self.library.remember(None);
                self.reopen = None;
                self.attempts = 0;
                self.stage = Stage::Computers;
                return Ok(Some(link.map_or(Request::Discover, |id| {
                    Request::Remote(Action::Leave(id))
                })));
            }
            Intent::DismissPanel => {
                self.panel = None;
                return Ok(None);
            }
            Intent::BackToLive => {
                self.history = None;
                self.read_visible();
                return Ok(None);
            }
            Intent::Refresh => Operation::Refresh,
            Intent::Projects => Operation::Projects,
            Intent::CheckDelivery if self.snapshot.as_ref().is_some_and(|s| s.unresolved) => {
                Operation::Resolve
            }
            Intent::MoreProjects if self.stage == Stage::Projects => Operation::NextProjects,
            Intent::MoreTasks { root, active } if self.stage == Stage::Projects => {
                Operation::MoreTasks(
                    root,
                    if active {
                        Section::Active
                    } else {
                        Section::Settled
                    },
                )
            }
            Intent::OpenActivity { id } => return self.jump(id),
            Intent::OpenTask { id } => {
                if self.stage != Stage::Projects
                    || !self
                        .snapshot
                        .as_ref()
                        .ok_or(changed)?
                        .visible_tasks()
                        .any(|task| task.uuid == id)
                {
                    return Err(changed);
                }
                Operation::Open(id)
            }
            Intent::StartTask { project } => {
                self.validate_models(Some(&project))?;
                Operation::NewTask {
                    root: project,
                    model: None,
                }
            }
            Intent::ChooseModel { project } => {
                self.validate_models(project.as_deref())?;
                self.panel = Some(PanelState::Choosing(project));
                Operation::Models
            }
            Intent::PickModel { model } => {
                let Some(PanelState::Models(project, choices, _)) = &self.panel else {
                    return Err(changed);
                };
                let state = self.snapshot.as_ref().ok_or(changed)?;
                if !choices.contains(&model) || !state.can_send || state.unresolved {
                    return Err(changed);
                }
                if let Some(root) = project {
                    let op = Operation::NewTask {
                        root: root.clone(),
                        model: Some(model),
                    };
                    self.panel = None;
                    op
                } else {
                    if state.run().is_some() || state.question().is_some() {
                        return Err(changed);
                    }
                    let detail = state.chat().ok_or(changed)?;
                    self.next_model =
                        (detail.session.model.as_ref() != Some(&model)).then_some(model);
                    self.panel = None;
                    return Ok(None);
                }
            }
            Intent::ToolDetail { .. }
            | Intent::Agents
            | Intent::StopChild { .. }
            | Intent::ToggleIntegration { .. }
            | Intent::Ask { .. }
            | Intent::ClearAside
            | Intent::Compact
            | Intent::Commands
            | Intent::InsertCommand { .. }
            | Intent::ProjectTrust
            | Intent::SetTrust { .. }
            | Intent::Folder { .. } => return self.tools(intent),
            other => self.chat_command(other)?,
        };
        self.on_link(operation).map(Some).ok_or(changed)
    }

    fn validate_models(&self, project: Option<&str>) -> Result<(), Issue> {
        let changed = Issue::Remote(Problem::Changed);
        let state = self.snapshot.as_ref().ok_or(changed)?;
        if !state.can_send || state.unresolved || self.history.is_some() {
            return Err(changed);
        }
        match (project, &state.page) {
            (Some(root), Page::Projects(groups))
                if groups
                    .groups
                    .iter()
                    .any(|g| g.project.root == root && !g.project.truncated) => {}
            (None, Page::Chat(_)) if state.run().is_none() && state.question().is_none() => {}
            _ => return Err(changed),
        }

        Ok(())
    }

    fn connect(
        &mut self,
        endpoint: String,
        code: Option<Zeroizing<String>>,
    ) -> Result<Option<Request>, Issue> {
        let host = self
            .peers
            .iter()
            .find(|p| p.endpoint() == endpoint)
            .ok_or(Problem::Changed)?;
        if self.stage != Stage::Computers || (host.state == PairState::New) != code.is_some() {
            return Err(Problem::Changed.into());
        }
        if host.remaining().is_zero() {
            return Err(Problem::Offline.into());
        }
        self.selected = Some(Peer::new(host, &self.peers));
        self.reopen = None;
        self.attempts = 0;
        Ok(self.join(code))
    }

    fn chat_command(&mut self, intent: Intent) -> Result<Operation, Issue> {
        let changed = Issue::Remote(Problem::Changed);
        let state = self.snapshot.as_ref().ok_or(changed)?;
        let chat = state.chat().ok_or(changed)?;
        let task = chat.session.id.clone();
        if matches!(intent, Intent::Earlier | Intent::Newer) {
            let page = match (&self.history, intent) {
                (None, Intent::Earlier) => HistoryRequest::first(state),
                (Some(page), Intent::Earlier) => page.older(),
                (Some(page), Intent::Newer) => page.newer(),
                _ => None,
            };
            return Ok(Operation::History(page.ok_or(changed)?));
        }
        if let Intent::ExpandRow { row } = intent {
            let item = self
                .row(&row)
                .filter(|item| item.truncated.is_some())
                .ok_or(changed)?;
            return Ok(Operation::Expand(
                item.persisted
                    .clone()
                    .filter(|r| r.task_id == task && r.rows_epoch == chat.rows_epoch)
                    .ok_or(changed)?,
            ));
        }
        if let Intent::OpenFile { row, file } = intent {
            let item = self.row(&row).ok_or(changed)?;
            if !super::files::references(item).contains(&file) {
                return Err(changed);
            }
            return Ok(Operation::Download { task, file });
        }
        if self.history.is_some() {
            return Err(changed);
        }
        let editable = state.can_send && !state.unresolved;
        let can_send = editable && state.question().is_none() && !self.compacting();
        let queued = |id: &str, revision| {
            chat.queue.revision == revision
                && chat
                    .queue
                    .items
                    .iter()
                    .any(|item| item.session_id == task && item.queue_id == id)
        };
        Ok(match intent {
            Intent::Inspect => Operation::Details {
                task,
                next_model: self.next_model.clone(),
            },
            Intent::SetEffort { level } => {
                let Some(PanelState::Details(details)) = &self.panel else {
                    return Err(changed);
                };
                if details.task != task
                    || !details
                        .thinking
                        .as_ref()
                        .is_some_and(|s| s.levels.contains(&level))
                {
                    return Err(changed);
                }
                Operation::Effort {
                    task,
                    model: details.model.clone().ok_or(changed)?,
                    level,
                }
            }
            Intent::Attach { editor, picked }
                if editor == self.editor
                    && can_send
                    && !picked.is_empty()
                    && self.files.active.len() + picked.len() <= tasks::files::MAX_FILES =>
            {
                Operation::Upload {
                    task,
                    picked,
                    notify: self.files.notify.clone(),
                }
            }
            Intent::DiscardFile { operation } if editable => {
                let index = self
                    .files
                    .active
                    .iter()
                    .position(|file| file.operation() == operation)
                    .ok_or(changed)?;
                self.files.active.remove(index);
                Operation::Discard { task, operation }
            }
            Intent::Submit { text, delivery }
                if can_send && (!text.trim().is_empty() || !self.files.active.is_empty()) =>
            {
                let attachments = self
                    .files
                    .active
                    .iter()
                    .map(|file| file.id())
                    .collect::<Option<Vec<_>>>()
                    .ok_or(Problem::CannotSend)?;
                let action = match delivery {
                    Delivery::Send if state.run().is_none() => MessageAction::Send,
                    Delivery::Queue { run } if state.run() == Some(&run) => MessageAction::Enqueue,
                    Delivery::Steer { run } if state.run() == Some(&run) => {
                        MessageAction::Steer { run_id: run }
                    }
                    _ => return Err(changed),
                };
                self.text = Zeroizing::new(text.clone());
                Operation::Send {
                    task,
                    attachments,
                    next_model: self.next_model.clone(),
                    text,
                    action,
                }
            }
            Intent::Stop { run } if state.run() == Some(&run) => Operation::Cancel { task, run },
            Intent::RemoveQueued { id, revision } if editable && queued(&id, revision) => {
                Operation::RemoveQueued { task, id }
            }
            Intent::BeginEdit { id, revision }
                if can_send && queued(&id, revision) && state.editing.is_none() =>
            {
                Operation::BeginEdit { task, id, revision }
            }
            Intent::EndEdit { id } if state.editing.as_ref() == Some(&id) => {
                Operation::EndEdit { task, id }
            }
            Intent::EditQueued { id, revision, text }
                if can_send
                    && state.editing.as_ref() == Some(&id)
                    && queued(&id, revision)
                    && !chat.queue_previews.contains(&id)
                    && !text.trim().is_empty() =>
            {
                Operation::Send {
                    task,
                    text,
                    attachments: vec![],
                    next_model: None,
                    action: MessageAction::EditQueued { queue_id: id },
                }
            }
            Intent::SteerQueued { id, revision, run }
                if can_send && queued(&id, revision) && state.run() == Some(&run) =>
            {
                Operation::Send {
                    task,
                    attachments: Vec::new(),
                    next_model: None,
                    text: String::new(),
                    action: MessageAction::SteerQueued {
                        run_id: run,
                        queue_id: id,
                    },
                }
            }
            Intent::SetAccess {
                mode,
                revision,
                confirmed,
            } if editable
                && chat.session.config_revision == Some(revision)
                && chat.store_incarnation.is_some()
                && (mode != Access::FullAccess || confirmed) =>
            {
                Operation::Mode {
                    task,
                    mode: mode.into(),
                }
            }
            Intent::Decide { request, allow } => {
                let (id, prompt) = tasks::permission_prompt(state.question().ok_or(changed)?)
                    .map_err(|_| changed)?;
                if request != id || (allow && !prompt.has_reviewable_action()) {
                    return Err(changed);
                }
                Operation::Permission {
                    task,
                    request,
                    decision: if allow {
                        PermissionDecision::AllowOnce
                    } else {
                        PermissionDecision::Deny
                    },
                }
            }
            Intent::SkipQuestion { request } => {
                if !matches!(super::Review::current(state),Some(super::Review{id,kind:super::ReviewKind::Questions{..}}) if id == request)
                {
                    return Err(changed);
                }
                Operation::Skip { task, request }
            }
            Intent::Answer { request, answers } => {
                let Some(Event::Question {
                    request_id,
                    questions,
                    ..
                }) = state.question()
                else {
                    return Err(changed);
                };
                if request != *request_id
                    || questions.len() != answers.len()
                    || questions.is_empty()
                    || questions.iter().zip(&answers).any(|(q, a)| {
                        q.id == "permission"
                            || q.permission.is_some()
                            || a.is_empty()
                            || (!q.multi_select && a.len() != 1)
                            || a.iter().any(|s| s.trim().is_empty())
                    })
                {
                    return Err(changed);
                }
                Operation::Answer {
                    task,
                    request,
                    answers,
                }
            }
            _ => return Err(changed),
        })
    }
}
