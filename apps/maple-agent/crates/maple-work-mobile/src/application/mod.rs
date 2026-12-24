//! One typed, foreground application for native clients. The Tokio runtime
//! hosts both the presentation loop and the serialized account worker.
//! UniFFI futures wait on a watch channel. They never drive network IO.
mod frames;
mod intents;
mod model;
mod view;

pub use frames::{RowKind, RowPatch, TranscriptRow, WorkFrame};
pub use view::*;

use frames::{Publication, Publisher, Receiver};
use model::Model;
use std::{
    future::pending,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{mpsc, watch},
    time::{Instant, sleep, sleep_until},
};
use zeroize::Zeroizing;

use crate::{
    Account, Change, Feed, Issue, Profile, Reply, Request,
    remote::{Action, Operation, Paint, Problem},
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    Active,
    Background,
    Closed,
}

type Edits = Arc<Mutex<Option<(u64, Zeroizing<String>)>>>;

#[derive(uniffi::Object)]
pub struct WorkCore {
    commands: mpsc::Sender<(u64, Intent)>,
    active_ticket: Arc<AtomicU64>,
    edits: Edits,
    lifecycle: watch::Sender<Lifecycle>,
    frames: Receiver,
}

/// Only the selected build may choose the deployment. There is no production
/// route, arbitrary URL or configuration over the native bridge.
#[uniffi::export]
pub fn start_work() -> Option<Arc<WorkCore>> {
    let profile = match option_env!("WORK_SIMULATOR_PROFILE")? {
        "local" => Profile::local(
            option_env!("WORK_SIMULATOR_API")?,
            option_env!("WORK_SIMULATOR_PROJECT")?,
        ),
        "dev-relay" => Profile::dev_relay(),
        _ => return None,
    }
    .ok()?;
    WorkCore::start(profile)
}

#[uniffi::export]
impl WorkCore {
    /// Backpressure and double taps are synchronous refusals. The actor
    /// validates again against the current host, run, queue and request.
    pub fn dispatch(&self, ticket: u64, intent: Intent) -> bool {
        if ticket == 0
            || self
                .active_ticket
                .compare_exchange(ticket, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return false;
        }
        if self.commands.try_send((ticket, intent)).is_err() {
            let _ =
                self.active_ticket
                    .compare_exchange(0, ticket, Ordering::AcqRel, Ordering::Acquire);
            return false;
        }
        true
    }

    /// The keyboard never waits for a render round-trip. Keep just the last
    /// edit. A late callback from an old text field cannot rebind a draft.
    pub fn edit_draft(&self, editor: u64, text: String) {
        let current = self.frames.borrow();
        if current.as_ref().and_then(|p| p.editor()) == Some(editor)
            && let Ok(mut edit) = self.edits.lock()
        {
            *edit = Some((editor, Zeroizing::new(text)));
        }
    }

    pub fn foreground(&self, active: bool) {
        self.lifecycle.send_if_modified(|current| {
            let next = if active {
                Lifecycle::Active
            } else {
                Lifecycle::Background
            };
            if *current == Lifecycle::Closed || *current == next {
                return false;
            }
            *current = next;
            true
        });
    }

    pub async fn next_frame(&self, after: u64) -> Option<WorkFrame> {
        frames::next(self.frames.clone(), after).await
    }

    pub fn close(&self) {
        self.lifecycle.send_replace(Lifecycle::Closed);
    }
}

impl WorkCore {
    fn start(profile: Profile) -> Option<Arc<Self>> {
        let (commands, incoming) = mpsc::channel(1);
        let (lifecycle, activity) = watch::channel(Lifecycle::Active);
        let edits = Arc::new(Mutex::new(None));
        let (out, frames) = watch::channel(None);
        let active_ticket = Arc::new(AtomicU64::new(0));
        let (sender, jobs) = mpsc::channel(2);
        let driver = Driver {
            account: Account(sender),
            model: Model::new(profile.is_dev_relay()),
            commands: incoming,
            ticket: active_ticket.clone(),
            lifecycle: activity,
            drafts: edits.clone(),
            out,
        };
        std::thread::Builder::new()
            .name("work-mobile".into())
            .spawn(move || {
                let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                else {
                    return;
                };
                runtime.block_on(async move {
                    // Let the worker drain a committed sign-out even if the UI closes.
                    tokio::join!(driver.run(), Account::run(profile, jobs));
                });
            })
            .ok()?;
        Some(Arc::new(Self {
            commands,
            active_ticket,
            edits,
            lifecycle,
            frames,
        }))
    }
}

struct Driver {
    account: Account,
    model: Model,
    commands: mpsc::Receiver<(u64, Intent)>,
    ticket: Arc<AtomicU64>,
    lifecycle: watch::Receiver<Lifecycle>,
    drafts: Edits,
    out: Publisher,
}

impl Driver {
    fn capture(&mut self) {
        if let Some((editor, text)) = self.drafts.lock().ok().and_then(|mut slot| slot.take()) {
            self.model.edit(editor, text);
        }
    }

    fn publish(&mut self, busy: bool) {
        self.model.ticket += 1;
        self.ticket
            .store(if busy { 0 } else { self.model.ticket }, Ordering::Release);
        Publication::publish(&self.out, Some(self.model.state(busy)), self.model.rows());
    }

    async fn suspend(&mut self) -> Option<Request> {
        self.model.suspend();
        self.publish(true);
        let _ = self.account.request(Request::Suspend).await;
        loop {
            let activity = *self.lifecycle.borrow_and_update();
            match activity {
                Lifecycle::Closed => return None,
                Lifecycle::Background => self.lifecycle.changed().await.ok()?,
                Lifecycle::Active => {
                    self.model.stage = Stage::Restoring;
                    return Some(Request::Restore);
                }
            }
        }
    }

    async fn run(mut self) {
        let mut job = Some(Request::Restore);
        let mut heartbeat = Instant::now();
        loop {
            if let Some(request) = job.take() {
                self.publish(true);
                let sending = matches!(&request, Request::Remote(Action::On(_, Operation::Send { text, .. })) if !text.is_empty());
                let refresh = matches!(request, Request::Remote(Action::On(_, Operation::Refresh)));
                let signing_out = matches!(request, Request::SignOut);
                let response = self.account.request(request);
                let result = tokio::select! {
                    biased;
                    status = self.lifecycle.changed(), if !signing_out => {
                        if status.is_err() { return; }
                        self.capture();
                        if sending { self.model.text = Zeroizing::default(); }
                        // Drop the waiter before scheduling Suspend on this same worker.
                        None
                    }
                    result = response => Some(result),
                };
                let Some(reply) = result else {
                    job = self.suspend().await;
                    if job.is_none() {
                        return;
                    }
                    continue;
                };
                self.capture();
                job = self.model.received(
                    reply.unwrap_or(Reply::Blocked(Issue::Unavailable)),
                    refresh,
                    sending,
                );
                heartbeat = Instant::now() + Duration::from_secs(60);
                if job.is_some() {
                    continue;
                }
            }
            self.publish(false);
            loop {
                let deadline = self
                    .model
                    .retry_at
                    .or_else(|| self.model.link.map(|_| heartbeat));
                tokio::select! {
                    biased;
                    status = self.lifecycle.changed() => {
                        if status.is_err() { return; }
                        self.capture();
                        job = self.suspend().await;
                        if job.is_none() { return; }
                    }
                    command = self.commands.recv() => {
                        let Some((ticket, intent)) = command else { return };
                        if ticket != self.model.ticket { continue; }
                        self.capture();
                        job = self.model.accept(intent);
                    }
                    _ = wait_until(deadline) => {
                        self.capture();
                        job = if self.model.retry_at.is_some() {
                            self.model.join(None)
                        } else { self.model.on_link(Operation::Refresh) };
                    }
                    first = next_change(&mut self.model.feed) => {
                        self.capture();
                        let Some(first) = first else {
                            self.model.lose(Problem::Offline.into());
                            break;
                        };
                        let changes = batch(&mut self.model.feed, first).await;
                        let Some(state) = self.model.snapshot.as_mut() else { break };
                        match state.fold(changes) {
                            Paint::Unchanged => continue,
                            Paint::Timeline => {
                                if self.model.history.is_none() {
                                    Publication::publish(&self.out, None, self.model.rows());
                                }
                                continue;
                            }
                            Paint::Refresh => job = self.model.on_link(Operation::Refresh),
                        }
                    }
                }
                break;
            }
        }
    }
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}

async fn next_change(feed: &mut Option<Feed>) -> Option<Change> {
    match feed {
        Some(feed) => feed.next().await,
        None => pending().await,
    }
}

// Drain while waiting, rather than sleeping with the host's bounded feed full.
async fn batch(feed: &mut Option<Feed>, first: Change) -> Vec<Change> {
    let delay = sleep(Duration::from_millis(48));
    tokio::pin!(delay);
    let mut changes = vec![first];
    while changes.len() < 128 {
        tokio::select! {
            biased;
            _ = &mut delay => break,
            next = next_change(feed) => match next {
                Some(item) => changes.push(item),
                None => break,
            }
        }
    }
    changes
}

#[cfg(test)]
mod tests;
