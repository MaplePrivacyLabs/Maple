//! Viewer-side bulk task deletion.
//!
//! The viewer deliberately reuses the existing per-task `delete_session`
//! operation. Older paired hosts therefore need no new wire method or
//! capability. One operation runs per computer at a time; different computers
//! can make progress independently.

use std::collections::{HashMap, HashSet, VecDeque};

use super::*;
use crate::settings::SidebarItemKey;

#[cfg(test)]
static TEST_CONTROL: std::sync::Mutex<()> = std::sync::Mutex::new(());
#[cfg(test)]
static TEST_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(test)]
static TEST_REQUESTS: std::sync::Mutex<Vec<PendingBulkDeleteStep>> =
    std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(super) struct TestPauseGuard {
    _guard: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
pub(super) fn pause_for_test() -> TestPauseGuard {
    let guard = TEST_CONTROL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    TEST_PAUSED.store(true, std::sync::atomic::Ordering::Release);
    TestPauseGuard { _guard: guard }
}

#[cfg(test)]
impl Drop for TestPauseGuard {
    fn drop(&mut self) {
        TEST_PAUSED.store(false, std::sync::atomic::Ordering::Release);
        TEST_REQUESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }
}

#[cfg(test)]
pub(super) fn take_requests_for_test() -> Vec<SidebarItemKey> {
    std::mem::take(
        &mut *TEST_REQUESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
    .into_iter()
    .map(|pending| pending.target)
    .collect()
}

/// The deletes sent so far, whole, as a reply would complete them.
#[cfg(test)]
pub(super) fn take_pending_for_test() -> Vec<PendingBulkDeleteStep> {
    std::mem::take(
        &mut *TEST_REQUESTS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
    )
}

/// Mutable controller state lives on `MapleApp`, not in a worker future. Every
/// step rechecks authority before it starts the next delete.
pub(super) struct ActiveBulkDelete {
    pub(super) id: u64,
    account: String,
    source: gpui::WeakEntity<ChatScreen>,
    pub(super) queues: HashMap<Option<String>, VecDeque<SidebarItemKey>>,
    pub(super) scopes: HashMap<Option<String>, (gpui::EntityId, Option<[u8; 16]>)>,
    pub(super) in_flight: HashSet<Option<String>>,
    pub(super) remaining: usize,
    pub(super) deleted: usize,
    pub(super) failed: usize,
    pub(super) first_error: Option<UiText>,
}

pub(super) struct PendingBulkDeleteStep {
    pub(super) batch_id: u64,
    pub(super) target: SidebarItemKey,
    pub(super) account: String,
    pub(super) owner: gpui::EntityId,
    pub(super) grant: Option<[u8; 16]>,
    /// The owner's connection when the delete went out (`host_epoch`): a
    /// reply from an earlier one removes nothing by itself, as a single
    /// delete's does not.
    pub(super) epoch: u64,
}

impl MapleApp {
    pub(super) fn bulk_task_delete(
        &mut self,
        source: Entity<ChatScreen>,
        request: BulkTaskDeleteRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(account) = self
            .user_id
            .clone()
            .filter(|_| self.has_chat(source.entity_id()))
        else {
            return;
        };
        if self.bulk_delete.is_some() {
            source.update(cx, |chat, cx| {
                chat.sidebar_task_action_notice(UiText::key("chat-bulk-delete-in-progress"), cx);
            });
            return;
        }

        let mut unique = HashSet::new();
        let targets = request
            .targets
            .into_iter()
            .filter(|target| unique.insert(target.clone()))
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return;
        }
        let remaining = targets.len();
        let mut queues = HashMap::<Option<String>, VecDeque<SidebarItemKey>>::new();
        for target in targets {
            queues
                .entry(target.computer.clone())
                .or_default()
                .push_back(target);
        }

        // Preserve the existing active-task fallback, but avoid falling into
        // another task that this same batch is about to remove.
        for (computer, queue) in &mut queues {
            let Some((owner, _)) = self.computer_owner(computer.as_deref()) else {
                continue;
            };
            let Some(open) = owner
                .read(cx)
                .open_session_for_task_actions()
                .map(str::to_owned)
            else {
                continue;
            };
            if let Some(index) = queue.iter().position(|target| target.id == open)
                && let Some(target) = queue.remove(index)
            {
                queue.push_back(target);
            }
        }

        let scopes = queues
            .keys()
            .filter_map(|computer| {
                self.computer_owner(computer.as_deref())
                    .filter(|(chat, _)| chat.read(cx).project_names_available())
                    .map(|(chat, grant)| (computer.clone(), (chat.entity_id(), grant)))
            })
            .collect();
        let batch_id = self.next_bulk_delete_id.wrapping_add(1);
        self.next_bulk_delete_id = batch_id;
        let mut computers = queues.keys().cloned().collect::<Vec<_>>();
        computers.sort();
        self.bulk_delete = Some(ActiveBulkDelete {
            id: batch_id,
            account,
            source: source.downgrade(),
            queues,
            scopes,
            in_flight: HashSet::new(),
            remaining,
            deleted: 0,
            failed: 0,
            first_error: None,
        });
        for computer in computers {
            self.advance_bulk_delete(batch_id, computer, cx);
        }
    }

    /// Start the next operation for one computer. The owner, grant and
    /// connection are checked here, not only when the whole batch was accepted.
    fn advance_bulk_delete(
        &mut self,
        batch_id: u64,
        computer: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(batch) = self
            .bulk_delete
            .as_ref()
            .filter(|batch| batch.id == batch_id)
        else {
            return;
        };
        if batch.in_flight.contains(&computer)
            || batch
                .queues
                .get(&computer)
                .is_none_or(|queue| queue.is_empty())
        {
            return;
        }
        let Some((owner, grant)) =
            self.computer_owner(computer.as_deref())
                .filter(|(chat, grant)| {
                    chat.read(cx).project_names_available()
                        && !chat.read(cx).connection_ended()
                        && batch.scopes.get(&computer) == Some(&(chat.entity_id(), *grant))
                })
        else {
            self.fail_bulk_host(batch_id, computer, UiText::key("native-task-unavailable"));
            self.finish_bulk_delete_if_ready(batch_id, cx);
            return;
        };

        let Some(batch) = self.bulk_delete.as_mut() else {
            return;
        };
        let Some(target) = batch
            .queues
            .get_mut(&computer)
            .and_then(VecDeque::pop_front)
        else {
            return;
        };
        batch.in_flight.insert(computer.clone());
        let pending = PendingBulkDeleteStep {
            batch_id,
            target: target.clone(),
            account: batch.account.clone(),
            owner: owner.entity_id(),
            grant,
            epoch: owner.read(cx).host_epoch(),
        };
        #[cfg(test)]
        if TEST_PAUSED.load(std::sync::atomic::Ordering::Acquire) {
            TEST_REQUESTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(pending);
            return;
        }
        let backend = owner.read(cx).execution_backend();
        let executor = backend.clone();
        let account = pending.account.clone();
        let session_id = pending.target.id.clone();
        let bridge = ui::task::call(
            &executor,
            async move { backend.delete_session(&account, &session_id).await },
            cx,
            move |app, result, cx| app.complete_bulk_delete_step(pending, result, cx),
        );
        ui::task::retain(&self.remote_bridges, bridge);
    }

    pub(super) fn complete_bulk_delete_step(
        &mut self,
        pending: PendingBulkDeleteStep,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        let Some(_batch) = self
            .bulk_delete
            .as_ref()
            .filter(|batch| batch.id == pending.batch_id && batch.account == pending.account)
        else {
            return;
        };
        if self.user_id.as_deref() != Some(&pending.account) {
            // No queued request admitted for the previous account may run.
            self.bulk_delete = None;
            return;
        }
        let computer = pending.target.computer.clone();
        let owner = self
            .computer_owner(computer.as_deref())
            .filter(|(chat, grant)| {
                chat.entity_id() == pending.owner
                    && *grant == pending.grant
                    && !chat.read(cx).connection_ended()
            });
        let (owner, outcome) = match owner {
            Some(owner) => (Some(owner), result.map_err(UiText::Raw)),
            None => (None, Err(UiText::key("native-task-connection-changed"))),
        };

        if let Some(owner) = owner
            && outcome.is_ok()
        {
            owner.0.update(cx, |chat, cx| {
                chat.apply_sidebar_task_action(
                    &pending.target.id,
                    &TaskAction::Delete,
                    None,
                    pending.epoch,
                    cx,
                );
            });
            self.forget_deleted_task_target(&pending.target, cx);
        }
        self.record_bulk_step_result(pending.batch_id, &computer, outcome, cx);
    }

    fn record_bulk_step_result(
        &mut self,
        batch_id: u64,
        computer: &Option<String>,
        outcome: Result<(), UiText>,
        cx: &mut Context<Self>,
    ) {
        {
            let Some(batch) = self
                .bulk_delete
                .as_mut()
                .filter(|batch| batch.id == batch_id)
            else {
                return;
            };
            batch.in_flight.remove(computer);
            batch.remaining = batch.remaining.saturating_sub(1);
            match outcome {
                Ok(()) => batch.deleted += 1,
                Err(error) => {
                    batch.failed += 1;
                    if batch.first_error.is_none() {
                        batch.first_error = Some(error);
                    }
                }
            }
        }
        self.advance_bulk_delete(batch_id, computer.clone(), cx);
        self.finish_bulk_delete_if_ready(batch_id, cx);
    }

    fn fail_bulk_host(&mut self, batch_id: u64, computer: Option<String>, error: UiText) {
        let Some(batch) = self
            .bulk_delete
            .as_mut()
            .filter(|batch| batch.id == batch_id)
        else {
            return;
        };
        let failed = batch
            .queues
            .remove(&computer)
            .map_or(0, |queue| queue.len());
        batch.remaining = batch.remaining.saturating_sub(failed);
        batch.failed += failed;
        if failed > 0 && batch.first_error.is_none() {
            batch.first_error = Some(error);
        }
    }

    fn finish_bulk_delete_if_ready(&mut self, batch_id: u64, cx: &mut Context<Self>) {
        let ready = self.bulk_delete.as_ref().is_some_and(|batch| {
            batch.id == batch_id && batch.remaining == 0 && batch.in_flight.is_empty()
        });
        if !ready {
            return;
        }
        let Some(batch) = self.bulk_delete.take() else {
            return;
        };
        let total = batch.deleted + batch.failed;
        let notice = if batch.failed == 0 {
            UiText::message(
                "chat-bulk-delete-complete",
                [("count", batch.deleted.into())],
            )
        } else {
            UiText::context_args(
                "chat-bulk-delete-incomplete",
                [
                    ("deleted", batch.deleted.into()),
                    ("total", total.into()),
                    ("failed", batch.failed.into()),
                ],
                "error",
                batch
                    .first_error
                    .unwrap_or_else(|| UiText::key("native-task-unavailable")),
            )
        };
        if let Some(source) = batch.source.upgrade()
            && self.has_chat(source.entity_id())
        {
            source.update(cx, |chat, cx| {
                chat.sidebar_task_action_notice(notice, cx);
            });
        }
        // Individual owner lists are already current. Refresh the projected
        // other-computer rows and bounded pages once, not once per deleted task.
        self.sync_computers(cx);
        if let Some(source) = batch.source.upgrade()
            && self.has_chat(source.entity_id())
        {
            source.update(cx, |chat, cx| chat.refresh_sidebar_task_actions(cx));
        }
    }

    /// Remove a confirmed deletion from every open sidebar's transient
    /// multi-selection while leaving failed tasks selected for retry.
    pub(super) fn forget_deleted_task_target(
        &mut self,
        target: &SidebarItemKey,
        cx: &mut Context<Self>,
    ) {
        for chat in self.local_chat.iter().chain(
            self.remote_computers
                .values()
                .filter_map(|computer| computer.chat.as_ref()),
        ) {
            chat.update(cx, |chat, cx| chat.forget_sidebar_task_target(target, cx));
        }
    }
}
