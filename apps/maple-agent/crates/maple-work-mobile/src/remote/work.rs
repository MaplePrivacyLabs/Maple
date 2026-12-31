//! One visible task per connection. Mutations are addressed to that exact
//! task and grant. The display never substitutes a title or a host name for ID.
use super::{
    ControllerStore, Details, Issue, Link, Notice, Operation, Page, Problem, Snapshot, Update,
};
use crate::tasks::{self, Event, SendDecision, SendDisposition, SendOutcome, TaskDetail};
use std::sync::Arc;
use uuid::Uuid;

fn task_error(err: tasks::TaskError) -> Issue {
    match err {
        tasks::TaskError::UnsupportedSettings => Problem::Incompatible,
        tasks::TaskError::MissingModel => Problem::NoModel,
        tasks::TaskError::UnsupportedCommand => Problem::UnsupportedCommand,
        tasks::TaskError::EmptyMessage => Problem::CannotSend,
        _ => Problem::Changed,
    }
    .into()
}

fn decision_notice(decision: SendDecision) -> Notice {
    match decision {
        SendDecision::Admitted {
            disposition: SendDisposition::Queued | SendDisposition::UpdatedQueued,
            ..
        } => Notice::Queued,
        SendDecision::Admitted {
            disposition: SendDisposition::Steered,
            ..
        } => Notice::Steered,
        SendDecision::Admitted { .. } => Notice::Sent,
        SendDecision::Rejected { .. } => Notice::Changed,
    }
}

// The phone opens an empty session before its first prompt. Desktop still
// calls that composer New Task. Only a deliberate override used for that
// first send should carry over to other tasks on this computer.
pub(super) fn remember_first_pick(
    chat: &TaskDetail,
    action: &tasks::MessageAction,
    picked: Option<&str>,
    notice: Notice,
) -> bool {
    notice == Notice::Sent
        && matches!(action, tasks::MessageAction::Send)
        && picked.is_some()
        && chat.session.message_count == 0
        && chat.before.is_none()
        && !chat.live_has_more
        && chat.timeline.is_empty()
}

// A host restart, restore or unlock can change the authority incarnation.
// Never infer non-delivery from the absence of a receipt in a different store.
pub(super) fn missing_send(previous: Option<Uuid>, current: Option<&str>) -> Notice {
    if previous.is_some_and(|id| !id.is_nil() && current == Some(&id.to_string())) {
        Notice::NotSent
    } else {
        Notice::Interrupted
    }
}

impl Link {
    pub(super) fn check(&self, store: &ControllerStore) -> Result<(), Issue> {
        if store.peers().get(&self.host).and_then(|p| p.host_grant) != Some(self.grant) {
            return Err(Problem::Revoked.into());
        }
        if !self.client.is_open() {
            return Err(Problem::Offline.into());
        }
        Ok(())
    }

    pub(super) fn active(&self, task: &str) -> Result<Arc<TaskDetail>, Issue> {
        self.chat
            .as_ref()
            .filter(|c| c.session.id == task)
            .cloned()
            .ok_or(Problem::Changed.into())
    }

    pub(super) fn peer(&self) -> Result<&tasks::PeerInfo, Issue> {
        self.peer.as_ref().ok_or(Problem::Incompatible.into())
    }

    fn question(&self, task: &str, request: &str) -> Result<&Event, Issue> {
        self.active(task)?;
        self.questions
            .iter()
            .find(|q| {
                matches!(q, Event::Question{session_id,request_id,..}
            if session_id==task && request_id==request)
            })
            .ok_or(Problem::Changed.into())
    }

    pub(super) async fn recover(
        &mut self,
        store: &mut ControllerStore,
    ) -> Result<Option<Notice>, Issue> {
        let Some(saved) = store.uncertain(&self.host) else {
            return Ok(None);
        };
        if saved.grant != self.grant {
            return Err(Problem::Revoked.into());
        }
        let id = saved.id;
        let Some(peer) = self.peer.as_ref().filter(|p| p.supports_task_settings()) else {
            return Ok(Some(Notice::Pending));
        };
        let resolve = tasks::resolve_send(peer, id).map_err(task_error)?;
        // This seals a missing receipt. Only an explicit new action can send.
        let notice = match self.client.request(resolve).await? {
            SendOutcome::Pending => return Ok(Some(Notice::Pending)),
            SendOutcome::Missing => {
                let nav = self
                    .client
                    .request(tasks::navigation_bootstrap(&self.account))
                    .await?;
                missing_send(saved.incarnation, nav.store_incarnation.as_deref())
            }
            SendOutcome::Interrupted => Notice::Interrupted,
            SendOutcome::Finished(Ok(result)) => decision_notice(result),
            SendOutcome::Finished(Err(_)) => Notice::Refused,
        };
        store.resolve_send(&self.host, id)?;
        Ok(Some(notice))
    }

    /// Listing a computer does not start an agent. A cold desktop daemon
    /// needs the same bootstrap as its own UI before model or task commands.
    /// TaskBootstrap takes no client-supplied folder or model overrides.
    pub(super) async fn ensure_runtime(&mut self) -> Result<(), Issue> {
        if !self.runtime_ready {
            let status = self
                .client
                .request(tasks::task_bootstrap(&self.account))
                .await?;
            if !status.running {
                return Err(Problem::Refused.into());
            }
            self.runtime_ready = true;
        }
        Ok(())
    }

    async fn subscribe(&mut self, task: Option<&str>) -> Result<(), Issue> {
        self.client.subscribe(task).await
    }

    pub(super) async fn open(
        &mut self,
        store: &ControllerStore,
        task: String,
        notice: Option<Notice>,
    ) -> Result<Snapshot, Issue> {
        self.subscribe(Some(&task)).await?;
        let chat = self
            .client
            .request(tasks::open_task(&self.account, &task))
            .await?;
        if chat.session.id != task {
            return Err(Problem::Invalid.into());
        }
        self.chat = Some(Arc::new(chat.with_summaries()));
        self.groups = None;
        self.show(store, notice).await
    }

    pub(super) async fn overview(
        &mut self,
        store: &ControllerStore,
        notice: Option<Notice>,
    ) -> Result<Snapshot, Issue> {
        self.subscribe(None).await?;
        self.groups = Some(
            self.client
                .request(tasks::list_project_groups(&self.account, None))
                .await?,
        );
        self.chat = None;
        self.refresh_catalog().await?;
        self.show(store, notice).await
    }

    pub(super) async fn show(
        &mut self,
        store: &ControllerStore,
        notice: Option<Notice>,
    ) -> Result<Snapshot, Issue> {
        let mut notice = notice;
        self.reconcile_edit(&mut notice).await?;
        let navigation = self
            .client
            .request(tasks::navigation_bootstrap(&self.account))
            .await?;
        self.runtime_ready = navigation.runtime_status.running;
        self.questions = navigation.pending_questions.clone();
        let page = match &self.chat {
            Some(chat) => {
                if chat.store_incarnation.is_some()
                    && navigation.store_incarnation.is_some()
                    && chat.store_incarnation != navigation.store_incarnation
                {
                    return Err(Problem::Changed.into());
                }
                Page::Chat(chat.clone())
            }
            None => {
                let groups = self.groups.as_mut().ok_or(Problem::Changed)?;
                include_empty_projects(groups, &navigation);
                Page::Projects(groups.clone())
            }
        };
        let children = if let Some(chat) = &self.chat
            && self.runtime_ready
        {
            self.optional(tasks::session_subagents(&self.account, &chat.session.id))
                .await?
        } else {
            None
        };
        Ok(Snapshot {
            catalog: self.catalog.clone().filter(|_| self.chat.is_none()),
            editing: self.hold.as_ref().map(|hold| hold.id().to_owned()),
            children,
            navigation,
            page,
            notice,
            unresolved: store.uncertain(&self.host).is_some(),
            can_send: self
                .peer
                .as_ref()
                .is_some_and(|p| p.supports_task_settings()),
        })
    }

    pub(super) async fn refresh(
        &mut self,
        store: &ControllerStore,
        notice: Option<Notice>,
    ) -> Result<Snapshot, Issue> {
        if let Some(chat) = &self.chat {
            let id = &chat.session.id;
            let latest = self
                .client
                .request(tasks::open_task(&self.account, id))
                .await?;
            if &latest.session.id != id {
                return Err(Problem::Invalid.into());
            }
            self.chat = Some(Arc::new(latest.with_summaries()));
        } else {
            self.refresh_catalog().await?;
            self.groups = Some(
                self.client
                    .request(tasks::list_project_groups(&self.account, None))
                    .await?,
            );
        }
        self.show(store, notice).await
    }

    async fn more(&mut self, root: String, section: tasks::Section) -> Result<(), Issue> {
        let group = self
            .groups
            .as_mut()
            .and_then(|groups| groups.groups.iter_mut().find(|g| g.project.root == root))
            .ok_or(Problem::Changed)?;
        let cursor = match section {
            tasks::Section::Active => &mut group.more.active,
            tasks::Section::Settled => &mut group.more.settled,
            tasks::Section::Archived => return Err(Problem::Changed.into()),
        };
        let token = cursor.as_deref().ok_or(Problem::Changed)?;
        let page = self
            .client
            .request(tasks::list_tasks(
                &self.account,
                section,
                Some(&root),
                Some(token),
            ))
            .await?;
        if page.tasks.iter().any(|task| task.project_root != root) {
            return Err(Problem::Invalid.into());
        }
        for task in page.tasks {
            if !group.tasks.iter().any(|t| t.uuid == task.uuid) {
                group.tasks.push(task);
            }
        }
        *cursor = page.next_cursor;
        Ok(())
    }

    async fn send(
        &mut self,
        store: &mut ControllerStore,
        task: String,
        text: String,
        attachments: Vec<String>,
        action: tasks::MessageAction,
        next_model: Option<String>,
    ) -> Result<Notice, Issue> {
        let chat = self.active(&task)?;
        if store.uncertain(&self.host).is_some() {
            return Err(Problem::PendingSend.into());
        }
        if self
            .questions
            .iter()
            .any(|q| matches!(q,Event::Question{session_id,..}if session_id==&task))
        {
            return Err(Problem::CannotSend.into());
        }
        let model = next_model
            .as_deref()
            .or(chat.session.model.as_deref())
            .ok_or(Problem::NoModel)?;
        self.ensure_runtime().await?;
        let catalog = self
            .client
            .request(tasks::model_catalog_entry(&self.account, model))
            .await?;
        let id = Uuid::new_v4();
        if next_model.is_some() && catalog.is_none() {
            return Err(Problem::NoModel.into());
        }
        let text = if let tasks::MessageAction::EditQueued { queue_id } = &action {
            self.verify_edit(&chat, queue_id)?;
            let latest = self
                .client
                .request(tasks::open_task(&self.account, &task))
                .await?;
            if latest.session.id != task
                || latest.store_incarnation != chat.store_incarnation
                || latest.queue.revision != chat.queue.revision
            {
                return Err(Problem::Changed.into());
            }
            text
        } else {
            self.resolve_prompt(&chat.session.project_root, text)
                .await?
        };
        let send = tasks::prepare_message(
            &self.account,
            self.peer()?,
            &chat,
            id,
            tasks::Message {
                text: &text,
                attachments: &attachments,
                action: &action,
                catalog: catalog.as_ref(),
                next_model: next_model.as_deref(),
            },
        )
        .map_err(task_error)?;
        self.check(store)?;
        let incarnation = chat
            .store_incarnation
            .as_deref()
            .and_then(|s| Uuid::try_parse(s).ok())
            .filter(|i| !i.is_nil())
            .ok_or(Problem::Changed)?;
        store.begin_send(&self.host, self.grant, &task, incarnation, id)?;
        let notice = match self.client.request(send).await {
            Ok(decision) => decision_notice(decision),
            Err(_) => {
                // Even an undecodable reply can follow successful admission.
                // Leave the original ID in protected storage across process loss.
                return Ok(Notice::Pending);
            }
        };
        store.resolve_send(&self.host, id)?;
        if remember_first_pick(&chat, &action, next_model.as_deref(), notice)
            && self.remember_model(model).await.is_err()
        {
            return Ok(Notice::DefaultUnavailable);
        }
        Ok(notice)
    }

    // Saving a preference is best effort. A failure must never retry a
    // session creation or a message that the host already accepted.
    async fn remember_model(&self, model: &str) -> Result<(), Notice> {
        self.client
            .request(tasks::save_default_model(&self.account, model))
            .await
            .map_err(|_| Notice::DefaultUnavailable)
    }

    // An unavailable optional statistic must not block the conversation.
    pub(super) async fn optional<T: serde::de::DeserializeOwned>(
        &self,
        request: tasks::Request<T>,
    ) -> Result<Option<T>, Issue> {
        match self.client.request(request).await {
            Ok(value) => Ok(Some(value)),
            Err(maple_work_remote::client::Failure::Rejected) => Ok(None),
            Err(other) => Err(other.into()),
        }
    }

    async fn models(&mut self) -> Result<(Vec<String>, Option<String>), Issue> {
        self.ensure_runtime().await?;
        let models = self
            .client
            .request(tasks::available_model_ids(&self.account))
            .await?;
        let saved = if self.chat.is_none() {
            self.optional(tasks::saved_model(&self.account))
                .await?
                .flatten()
                .filter(|id| models.contains(id))
        } else {
            None
        };

        Ok((models, saved))
    }

    pub(super) async fn details(
        &mut self,
        task: String,
        next_model: Option<String>,
    ) -> Result<Update, Issue> {
        let chat = self.active(&task)?;
        self.ensure_runtime().await?;
        let model = next_model.or_else(|| chat.session.model.clone());
        let usage = self
            .optional(tasks::context_usage(&self.account, &task, model.as_deref()))
            .await?
            .flatten()
            .filter(|(used, limit)| *used >= 0 && *limit > 0);
        let thinking = if let Some(model) = &model {
            self.optional(tasks::thinking_state(&self.account, &task, model))
                .await?
        } else {
            None
        };
        let integrations = self
            .optional(tasks::tools::integrations(&self.account, &task))
            .await?;
        Ok(Update::Details(Box::new(Details {
            task,
            model,
            usage,
            thinking,
            integrations,
        })))
    }

    pub(super) async fn perform(
        &mut self,
        store: &mut ControllerStore,
        storage: &crate::Storage,
        user: Uuid,
        op: Operation,
    ) -> Result<Update, Issue> {
        if self.hold.is_some()
            && !matches!(
                &op,
                Operation::Refresh
                    | Operation::EndEdit { .. }
                    | Operation::Send {
                        action: tasks::MessageAction::EditQueued { .. },
                        ..
                    }
            )
        {
            self.release_edit().await?;
        }
        let snapshot = match op {
            Operation::Features(action) => return self.features(store, action).await,
            Operation::Maintenance(action) => {
                return self.update_host(store, storage, user, action).await;
            }
            Operation::BeginEdit { task, id, revision } => {
                return self.start_edit(store, &task, &id, revision).await;
            }
            Operation::EndEdit { task, id } => {
                let chat = self.active(&task)?;
                self.verify_edit(&chat, &id)?;
                self.release_edit().await?;
                self.refresh(store, None).await?
            }
            Operation::Project(command) => return self.project(store, command).await,
            Operation::Control { task, control } => {
                return self.control(store, task, control).await;
            }
            Operation::Ask {
                task,
                request,
                question,
                prior,
            } => {
                self.active(&task)?;
                self.ensure_runtime().await?;
                self.client
                    .request(tasks::tools::ask(
                        &self.account,
                        &task,
                        &request,
                        &prior,
                        &question,
                    ))
                    .await?;
                return Ok(Update::Asked);
            }
            Operation::ListTasks { shelf, pins, more } => {
                return self.browse_tasks(store, shelf, pins, more).await;
            }
            Operation::Organize {
                incarnation,
                change,
            } => return self.organize(store, incarnation, change).await,
            Operation::Refresh => self.refresh(store, None).await?,
            Operation::Projects => self.overview(store, None).await?,
            Operation::Open(task) => self.open(store, task, None).await?,
            Operation::Expand(row) => {
                let chat = self.active(&row.task_id)?;
                if row.rows_epoch != chat.rows_epoch {
                    return Err(Problem::Changed.into());
                }
                return Ok(Update::Expanded(super::Expansion::start(
                    self.client.transport(),
                    self.account.clone(),
                    row,
                )));
            }
            Operation::History(request) => {
                let chat = self.active(&request.task)?;
                if !request.matches(&chat) {
                    return Err(Problem::Changed.into());
                }
                let page = self
                    .client
                    .request(tasks::history_before(
                        &self.account,
                        &request.task,
                        &request.cursor,
                    ))
                    .await?;
                return Ok(Update::History(Box::new(request.finish(page)?)));
            }
            Operation::NextProjects => {
                let groups = self.groups.as_mut().ok_or(Problem::Changed)?;
                let token = groups.next_cursor.as_deref().ok_or(Problem::Changed)?;
                let page = self
                    .client
                    .request(tasks::list_project_groups(&self.account, Some(token)))
                    .await?;
                for group in page.groups {
                    if !groups
                        .groups
                        .iter()
                        .any(|g| g.project.root == group.project.root)
                    {
                        groups.groups.push(group);
                    }
                }
                groups.next_cursor = page.next_cursor;
                self.show(store, None).await?
            }
            Operation::MoreTasks(root, section) => {
                self.more(root, section).await?;
                self.show(store, None).await?
            }
            Operation::Details { task, next_model } => return self.details(task, next_model).await,
            Operation::Effort { task, model, level } => {
                self.active(&task)?;
                let current = self
                    .client
                    .request(tasks::thinking_state(&self.account, &task, &model))
                    .await?;
                if !current.levels.contains(&level) {
                    return Err(Problem::Changed.into());
                }
                let reply = self
                    .client
                    .request(tasks::set_thinking_level(
                        &self.account,
                        &task,
                        &model,
                        &level,
                    ))
                    .await?;
                if reply.current != level {
                    return Err(Problem::Changed.into());
                }
                return self.details(task, Some(model)).await;
            }
            Operation::Upload {
                task,
                picked,
                notify,
            } => {
                self.active(&task)?;
                return Ok(Update::Uploading(super::files::start_uploads(
                    self.client.transport(),
                    &self.account,
                    &task,
                    picked,
                    notify,
                )?));
            }
            Operation::Discard { task, operation } => {
                self.active(&task)?;
                self.client
                    .request(tasks::files::cancel(&self.account, &task, &operation))
                    .await?;
                return Ok(Update::Discarded);
            }
            Operation::Download { task, file } => {
                self.active(&task)?;
                let reader = file.reader(self.peer.as_ref())?;
                return Ok(Update::Downloading(super::files::Download::start(
                    self.client.transport(),
                    self.account.clone(),
                    task,
                    reader,
                )));
            }
            Operation::Send {
                task,
                attachments,
                text,
                action,
                next_model,
            } => {
                let editing = matches!(action, tasks::MessageAction::EditQueued { .. });
                let notice = self
                    .send(store, task, text, attachments, action, next_model)
                    .await?;
                if editing && matches!(notice, Notice::Sent | Notice::Queued) {
                    // Updating or sending the queued message releases its hold atomically.
                    self.hold = None;
                }
                // After dispatch a failed read cannot authorize restoring and
                // sending the message again. Drop this link and read afresh.
                self.refresh(store, Some(notice))
                    .await
                    .map_err(|err| match err {
                        Issue::Remote(Problem::Refused | Problem::Changed) => {
                            Issue::Remote(Problem::Offline)
                        }
                        other => other,
                    })?
            }
            Operation::RemoveQueued { task, id } => {
                let chat = self.active(&task)?;
                let command =
                    tasks::cancel_queued_message(&self.account, &chat, &id).map_err(task_error)?;
                let updated = self.client.request(command).await?;
                let removed = !updated.items.iter().any(|item| item.queue_id == id);
                let notice = if removed {
                    Notice::Removed
                } else {
                    Notice::Changed
                };
                self.refresh(store, Some(notice)).await?
            }
            Operation::Resolve => {
                let notice = self.recover(store).await?;
                self.refresh(store, notice).await?
            }
            Operation::Cancel { task, run } => {
                self.active(&task)?;
                let status = self
                    .client
                    .request(tasks::task_bootstrap(&self.account))
                    .await?;
                if status.active_runs.get(&task) != Some(&run) {
                    return Err(Problem::Changed.into());
                }
                self.client
                    .request(tasks::cancel_run(&self.account, &run))
                    .await?;
                self.refresh(store, Some(Notice::Cancelled)).await?
            }
            Operation::Permission {
                task,
                request,
                decision,
            } => {
                let command = tasks::answer_permission(
                    &self.account,
                    self.question(&task, &request)?,
                    decision,
                )
                .map_err(task_error)?;
                let accepted = self.client.request(command).await?;
                let notice = if accepted {
                    Notice::Answered
                } else {
                    Notice::Changed
                };
                self.refresh(store, Some(notice)).await?
            }
            Operation::Skip { task, request } => {
                let command = tasks::skip_question(&self.account, self.question(&task, &request)?)
                    .map_err(task_error)?;
                let accepted = self.client.request(command).await?;
                self.refresh(
                    store,
                    Some(if accepted {
                        Notice::Answered
                    } else {
                        Notice::Changed
                    }),
                )
                .await?
            }
            Operation::Answer {
                task,
                request,
                answers,
            } => {
                let command = tasks::answer_question(
                    &self.account,
                    self.question(&task, &request)?,
                    &answers,
                )
                .map_err(task_error)?;
                let accepted = self.client.request(command).await?;
                let notice = if accepted {
                    Notice::Answered
                } else {
                    Notice::Changed
                };
                self.refresh(store, Some(notice)).await?
            }
            Operation::Mode { task, mode } => {
                let detail = self.active(&task)?;
                let id = Uuid::new_v4();
                let change =
                    tasks::update_task_settings(&self.account, self.peer()?, &detail, id, mode)
                        .map_err(task_error)?;
                let notice = match self.client.request(change).await {
                    Ok(tasks::SettingsUpdate::Applied { session, .. })
                        if session.id == task && session.permission_mode == mode =>
                    {
                        Notice::Updated
                    }
                    Ok(_) => Notice::Changed,
                    Err(failure) if !self.client.is_open() => return Err(failure.into()),
                    Err(_) => {
                        // Never replay a mode change. Retire precisely the
                        // request we sent using its original base revision.
                        let resolve = tasks::resolve_task_settings_change(
                            &self.account,
                            self.peer()?,
                            &detail,
                            id,
                        )
                        .map_err(task_error)?;
                        let resolved = self.client.request(resolve).await?;
                        if resolved.session.id == task
                            && resolved.session.permission_mode == mode
                            && !resolved.retired
                        {
                            Notice::Updated
                        } else {
                            Notice::Changed
                        }
                    }
                };
                self.refresh(store, Some(notice)).await?
            }
            Operation::Models => {
                let (models, saved) = self.models().await?;
                return Ok(Update::Models(models, saved));
            }
            Operation::NewTask { root, model } => {
                let select = needs_workspace_selection(self.groups.as_ref(), &root)?;
                let remember = model.is_some();
                self.ensure_runtime().await?;
                let model = match model {
                    Some(id) => id,
                    // The host orders the available choices with its saved
                    // pick first, or the catalog default if that pick is gone.
                    None => self
                        .client
                        .request(tasks::available_model_ids(&self.account))
                        .await?
                        .into_iter()
                        .next()
                        .ok_or(Problem::NoModel)?,
                };
                let entry = self
                    .client
                    .request(tasks::model_catalog_entry(&self.account, &model))
                    .await?
                    .ok_or(Problem::NoModel)?;
                if select {
                    // The Mac advertises Maple Workspace before its first
                    // use. Desktop selects it to create the directory. This
                    // never changes trust or retries CreateSession.
                    self.check(store)?;
                    let selected = self
                        .client
                        .request(tasks::tools::choose_folder(&self.account, &root))
                        .await?;
                    if selected.project_root != root {
                        return Err(Problem::Changed.into());
                    }
                }
                self.check(store)?;
                let session = self
                    .client
                    .request(tasks::create_session(
                        &self.account,
                        &root,
                        Some(&model),
                        Some(&entry),
                    ))
                    .await?;
                let notice = if remember {
                    self.remember_model(&model).await.err()
                } else {
                    None
                };
                self.open(store, session.session.id, notice).await?
            }
        };
        Ok(Update::Viewed(snapshot))
    }
}

pub(super) fn needs_workspace_selection(
    groups: Option<&tasks::GroupPage>,
    root: &str,
) -> Result<bool, Issue> {
    let group = groups
        .and_then(|page| {
            page.groups
                .iter()
                .find(|item| !item.project.truncated && item.project.root == root)
        })
        .ok_or(Problem::Changed)?;
    Ok(group.project.is_default_workspace && group.tasks.is_empty())
}

// The group query intentionally filters tasks without a first message. Keep
// host-advertised empty projects selectable for starting work. On a paged
// response defer this merge until all real groups have been visited.
pub(super) fn include_empty_projects(
    groups: &mut tasks::GroupPage,
    nav: &tasks::NavigationBootstrap,
) {
    if groups.next_cursor.is_some() {
        return;
    }
    for project in nav
        .recent_projects
        .iter()
        .chain(nav.default_project.as_ref())
    {
        if !project.truncated
            && !project.root.is_empty()
            && !groups.groups.iter().any(|g| g.project.root == project.root)
        {
            groups.groups.push(tasks::ProjectGroup {
                project: project.clone(),
                tasks: Vec::new(),
                more: tasks::ProjectCursors {
                    active: None,
                    settled: None,
                },
            });
        }
    }
}
