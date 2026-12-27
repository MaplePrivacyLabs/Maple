//! One typed, foreground application for native clients. The Tokio runtime
//! hosts both the presentation loop and the serialized account worker.
//! UniFFI futures wait on a watch channel. They never drive network IO.
mod activity;
pub use activity::ActivityItem;
mod files;
mod frames;
mod intents;
mod markdown;
mod model;
mod organization;
mod phone;
pub use crate::remote::catalog::Shelf;
pub use markdown::{BlockStyle, RichBlock, RichSpan};
pub use organization::{Organize, ProjectEdit, TaskEdit, TaskList};
mod report;
mod resume;
mod search;
mod side;
mod stream;
pub use search::{HostMatches, Matches};
mod text;
mod tools;
pub use report::{Delegation, ToolReport};
pub use side::{AnswerState, Aside};
pub use tools::*;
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
    time::{Instant, sleep_until},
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
    edited: Arc<tokio::sync::Notify>,
    trim: Arc<tokio::sync::Notify>,
    lifecycle: watch::Sender<Lifecycle>,
    generate_summaries: watch::Sender<bool>,
    frames: Receiver,
}

#[derive(uniffi::Enum)]
pub enum Deployment {
    Local,
    DevRelay,
    Dev,
}

impl Deployment {
    fn profile(&self, compiled: &str) -> Option<Profile> {
        match (self, compiled) {
            (Self::Local, "local") => Profile::local(
                option_env!("WORK_SIMULATOR_API")?,
                option_env!("WORK_SIMULATOR_PROJECT")?,
            )
            .ok(),
            (Self::DevRelay, "dev-relay") => Profile::hosted_dev(crate::Route::DevRelay).ok(),
            (Self::Dev, "dev") => Profile::hosted_dev(crate::Route::Dev).ok(),
            _ => None,
        }
    }
}

/// A stale archive or a misconfigured app must fail before the worker can
/// touch the Keychain or restore a session. The client can assert its build
/// identity but cannot supply a server, relay or project.
#[uniffi::export]
pub fn start_work(expected: Deployment) -> Option<Arc<WorkCore>> {
    // On a physical phone even a misconfigured Xcode target must never
    // initialize the unpackaged client or read simulator credentials.
    #[cfg(all(target_os = "ios", not(target_env = "sim")))]
    if !matches!(expected, Deployment::Dev) {
        return None;
    }
    #[derive(serde::Deserialize)]
    struct Build<'a> {
        lane: &'a str,
    }
    let build: Build = serde_json::from_slice(&crate::MOBILE_BUILD).ok()?;
    WorkCore::start(expected.profile(build.lane)?)
}

#[uniffi::export]
impl WorkCore {
    /// Backpressure and double taps are synchronous refusals. The actor
    /// validates again against the current host, run, queue and request.
    pub fn dispatch(&self, ticket: u64, intent: Intent) -> bool {
        // Changing the lifecycle and accepting an action are ordered. If
        // suspension wins, nothing can be queued against the old screen.
        let activity = self.lifecycle.borrow();
        if *activity != Lifecycle::Active
            || ticket == 0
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
        let activity = self.lifecycle.borrow();
        if *activity != Lifecycle::Active {
            return;
        }
        let current = self.frames.borrow();
        if current.as_ref().and_then(|p| p.editor()) == Some(editor)
            && let Ok(mut edit) = self.edits.lock()
        {
            *edit = Some((editor, Zeroizing::new(text)));
            self.edited.notify_one();
        }
    }

    /// A memory warning can arrive without a foreground screen or a valid
    /// command ticket. Drop idle interpreters on the driver, never the UI.
    pub fn memory_pressure(&self) {
        self.trim.notify_one();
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
            if next == Lifecycle::Background {
                self.active_ticket.store(0, Ordering::Release);
            }
            *current = next;
            true
        });
    }

    /// The controller's own preference, independent of desktop settings.
    /// Existing labels in the task history are always readable.
    pub fn set_summary_generation(&self, enabled: bool) {
        self.generate_summaries.send_replace(enabled);
    }

    pub async fn next_frame(&self, after: u64) -> Option<WorkFrame> {
        frames::next(self.frames.clone(), after).await
    }

    /// Stop the session and finish the frame stream. Safe to call again
    /// during cancellation. Keep this separate from the native wrapper's
    /// lifetime. UniFFI's Kotlin AutoCloseable already owns close().
    pub fn shutdown(&self) {
        self.lifecycle.send_replace(Lifecycle::Closed);
    }
}

impl WorkCore {
    fn channels(dev_relay: bool) -> (Self, Driver, mpsc::Receiver<crate::Job>) {
        let (commands, incoming) = mpsc::channel(1);
        let (lifecycle, activity) = watch::channel(Lifecycle::Active);
        // Wait for the native preference before starting any utility calls.
        let (generate_summaries, preference) = watch::channel(false);
        let edits = Arc::new(Mutex::new(None));
        let (out, frames) = watch::channel(None);
        let active_ticket = Arc::new(AtomicU64::new(0));
        let (sender, jobs) = mpsc::channel(2);
        let edited = Arc::new(tokio::sync::Notify::new());
        let trim = Arc::new(tokio::sync::Notify::new());
        let driver = Driver {
            trim: trim.clone(),
            edited: edited.clone(),
            account: Account(sender),
            model: Model::new(dev_relay),
            resume: None,
            commands: incoming,
            ticket: active_ticket.clone(),
            lifecycle: activity,
            generate_summaries: preference,
            drafts: edits.clone(),
            out,
        };
        let client = Self {
            trim,
            edited,
            commands,
            active_ticket,
            edits,
            lifecycle,
            generate_summaries,
            frames,
        };
        (client, driver, jobs)
    }

    fn start(profile: Profile) -> Option<Arc<Self>> {
        let (client, mut driver, jobs) = Self::channels(profile.is_dev_relay());
        driver.model.profile = Some(profile);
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
        Some(Arc::new(client))
    }
}

struct Driver {
    account: Account,
    model: Model,
    resume: Option<resume::Resume>,
    commands: mpsc::Receiver<(u64, Intent)>,
    ticket: Arc<AtomicU64>,
    lifecycle: watch::Receiver<Lifecycle>,
    generate_summaries: watch::Receiver<bool>,
    drafts: Edits,
    edited: Arc<tokio::sync::Notify>,
    trim: Arc<tokio::sync::Notify>,
    out: Publisher,
}

impl Driver {
    /// A late keyboard edit belongs to the next draft. The reply can only
    /// consume the text that was actually sent.
    fn capture(&mut self) -> bool {
        self.drafts
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
            .is_some_and(|(editor, text)| self.model.edit(editor, text))
    }

    fn received(&mut self, reply: Reply, refresh: bool, sending: bool) -> Option<Request> {
        let edited = self.capture();
        self.model.received(reply, refresh, sending, edited)
    }

    fn publish(&mut self, busy: bool) {
        if self.hold_presentation(busy) {
            return;
        }
        if !busy {
            self.update_summaries();
        }
        self.model.ticket += 1;
        self.ticket
            .store(if busy { 0 } else { self.model.ticket }, Ordering::Release);
        Publication::publish(&self.out, Some(self.model.state(busy)), self.model.rows());
    }

    fn update_summaries(&mut self) {
        let enabled = *self.generate_summaries.borrow_and_update() && self.model.history.is_none();
        self.model
            .summaries
            .update(self.model.snapshot.as_mut().filter(|_| enabled));
    }

    async fn suspend(&mut self) -> Option<Request> {
        // The lifecycle branch wins select! even if dispatch already
        // accepted a sign-out. Finish that specific job on its own account.
        // All other queued commands expire with this screen.
        let sign_out = match self.commands.try_recv() {
            Ok((ticket, Intent::SignOut)) if ticket == self.model.ticket => {
                self.model.accept(Intent::SignOut)
            }
            _ => None,
        };
        self.freeze_presentation();
        self.model.phone.drain().await;
        self.model.suspend();
        self.publish(true);
        if let Some(request) = sign_out {
            let _ = self.account.request(request).await;
        }
        let _ = self.account.request(Request::Suspend).await;
        loop {
            let activity = *self.lifecycle.borrow_and_update();
            match activity {
                Lifecycle::Closed => return None,
                Lifecycle::Background => tokio::select! {
                    changed = self.lifecycle.changed() => changed.ok()?,
                    _ = self.trim.notified() => self.model.phone.trim_idle(),
                },
                Lifecycle::Active => {
                    self.model.stage = Stage::Restoring;
                    return Some(Request::Restore);
                }
            }
        }
    }

    /// Keep one serialized authority request and its ticket. Continue
    /// rendering the current task while its baseline is valid.
    async fn request(&mut self, request: Request, stream: &mut stream::Stream) -> Option<Reply> {
        let signing_out = matches!(request, Request::SignOut);
        let browser = matches!(request, Request::Browser(_));
        // The busy publication just flushed all pending paints. Carry
        // a hard gap across that boundary: leave subsequent deltas in
        // the bounded feed until the recovery snapshot has arrived.
        let recover = std::mem::take(stream).needs_baseline();
        let mut receive = !recover
            && matches!(&request, Request::Remote(Action::On(_, op))
            if !matches!(op, Operation::Projects | Operation::Open(_) | Operation::NewTask{..}))
            && self
                .model
                .snapshot
                .as_ref()
                .is_some_and(|s| s.chat().is_some());
        let response = self.account.request(request);
        tokio::pin!(response);
        loop {
            tokio::select! {
                biased;
                // Drop the waiter before scheduling Suspend on this same worker.
                lifecycle = self.lifecycle.changed(), if !signing_out => {
                    // Launching a system browser can stop the activity. Only
                    // an explicit, bounded login from SignedOut may survive it.
                    if !browser || lifecycle.is_err() || *self.lifecycle.borrow() == Lifecycle::Closed {
                        return None;
                    }
                }
                _ = self.trim.notified() => self.model.phone.trim_idle(),
                reply = &mut response => {
                    let reply = reply.unwrap_or(Reply::Blocked(Issue::Unavailable));
                    if browser && *self.lifecycle.borrow() == Lifecycle::Background {
                        // A completed login in the background must release
                        // its SDK client and verify again before discovery.
                        if matches!(reply, Reply::SignedIn(_)) {
                            return None;
                        }
                        // Preserve the reason for a failed browser return.
                        while *self.lifecycle.borrow_and_update() == Lifecycle::Background {
                            self.lifecycle.changed().await.ok()?;
                        }
                        if *self.lifecycle.borrow() == Lifecycle::Closed {
                            return None;
                        }
                    }
                    return Some(reply);
                },
                _ = wait_until(stream.due()) => stream.publish(&self.model, &self.out, true),
                change = next_change(&mut self.model.feed), if receive => match change {
                    Some(change) => stream.observe(&mut self.model, change),
                    // The normal idle branch handles a closed feed after
                    // processing the receipt or RPC error.
                    None => receive = false,
                }
            }
        }
    }

    async fn run(mut self) {
        let mut job = Some(Request::Restore);
        let mut heartbeat = Instant::now();
        let mut save_at = None;
        let mut stream = stream::Stream::default();
        loop {
            if let Some(request) = job.take() {
                self.publish(true);
                let sending = matches!(&request, Request::Remote(Action::On(_, Operation::Send { action, .. })) if !matches!(action, crate::tasks::MessageAction::SteerQueued{..}|crate::tasks::MessageAction::EditQueued{..}));
                let refresh = matches!(request, Request::Remote(Action::On(_, Operation::Refresh)));
                if sending {
                    // A process death after admission must not restore this
                    // message as if the user had never tapped Send.
                    self.model.retire_saved_editor();
                }
                let result = self.request_with_resume(request, &mut stream).await;
                let Some(mut reply) = result else {
                    if self.lifecycle.has_changed().is_err() {
                        return;
                    }
                    let edited = self.capture();
                    if sending {
                        if !edited {
                            self.model.text = Zeroizing::default();
                        }
                        self.model.files.active.clear();
                    }
                    job = self.suspend().await;
                    if job.is_none() {
                        return;
                    }
                    continue;
                };
                stream.reconcile(&self.model, &mut reply);
                job = self.received(reply, refresh, sending);
                if sending {
                    self.model.persist_editor()
                }
                if stream.refresh() && job.is_none() && self.model.link.is_some() {
                    job = self.model.on_link(Operation::Refresh);
                }
                heartbeat = Instant::now() + Duration::from_secs(60);
                if job.is_some() {
                    continue;
                }
            }
            self.publish(false);
            stream = stream::Stream::default();
            loop {
                let deadline = self
                    .model
                    .retry_at
                    .or_else(|| self.model.link.map(|_| heartbeat))
                    .or_else(|| {
                        (self.model.stage == Stage::Computers
                            && self
                                .model
                                .peers
                                .iter()
                                .any(|p| p.state == crate::remote::PairState::Paired))
                        .then_some(heartbeat)
                    });
                self.model.phone.discover(&self.account);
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
                    update = self.model.phone.changed() => {
                        let rows_only = matches!(update, phone::Change::Paint);
                        self.capture();
                        job = self.model.phone_changed(update);
                        if self.model.account.is_none() { break; }
                        if job.is_none() && (self.model.phone.visible() || !rows_only) {
                            // Reuse the last state during token streaming. In particular, do
                            // not copy the chat list or a long draft across FFI on every paint.
                            let state = (!rows_only).then(|| self.model.state(false));
                            Publication::publish(&self.out, state, self.model.rows());
                        }
                        if job.is_none() { continue; }
                    }
                    _ = self.trim.notified() => {
                        self.model.phone.trim_idle();
                        continue;
                    }
                    _ = self.edited.notified() => {
                        save_at=Some(Instant::now()+Duration::from_millis(650));
                        continue;
                    }
                    _ = wait_until(save_at) => {
                        self.capture();
                        self.model.persist_editor();
                        save_at=None;
                        continue;
                    }
                    _ = wait_until(deadline) => {
                        self.capture();
                        job = if self.model.retry_at.is_some() {
                            self.model.join(None)
                        } else if self.model.stage == Stage::Computers {
                            Some(Request::Discover)
                        } else { self.model.on_link(Operation::Refresh) };
                    }
                    success=crate::remote::controls::finished(&mut self.model.compaction)=>{
                        self.model.compaction=None;
                        self.capture();
                        if success {job=self.model.on_link(Operation::Refresh)}
                        else {self.model.issue=Some(Problem::CompactFailed.into())}
                    }
                    _ = self.model.files.notify.notified(), if self.resume.is_none() => {
                        self.capture();
                        Publication::publish(&self.out, Some(self.model.state(false)), self.model.rows());
                        continue;
                    }
                    _ = self.model.activity.changed(), if self.resume.is_none() => {
                        self.capture();
                        self.model.activity.refresh();
                        self.model.read_visible();
                        // An unrelated task must never invalidate a focused approval
                        // button, consume a pending command, or change the editor.
                        Publication::publish(&self.out, Some(self.model.state(false)), self.model.rows());
                        continue;
                    }
                    _ = wait_until(stream.due()) => {
                        self.update_summaries();
                        stream.publish(&self.model, &self.out, false);
                        continue;
                    }
                    _ = self.generate_summaries.changed() => {
                        self.update_summaries();
                        continue;
                    }
                    _ = self.model.summaries.changed(), if self.resume.is_none() => {
                        self.update_summaries();
                        // An optional label never takes the action ticket
                        // or forces an authority read on the computer.
                        Publication::publish(&self.out, None, self.model.rows());
                        continue;
                    }
                    first = next_change(&mut self.model.feed) => {
                        self.capture();
                        let Some(first) = first else {
                            self.model.lose(Problem::Offline.into());
                            break;
                        };
                        stream.observe(&mut self.model, first);
                        if !stream.refresh() {continue}
                        // A turn ends with adjacent session and terminal events.
                        // Include just the already queued burst in the same read.
                        // Never wait for a future event or drain without a bound.
                        let queued = self.model.feed.as_ref().map_or(0, Feed::len);
                        for _ in 0..queued {
                            let Some(change) = self.model.feed.as_mut().and_then(|f| f.try_recv().ok()) else {
                                break;
                            };
                            stream.observe(&mut self.model, change);
                        }
                        job = self.model.on_link(Operation::Refresh);
                    }
                }
                break;
            }
        }
    }
}

async fn wait_until(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) if deadline <= Instant::now() => (),
        Some(deadline) => sleep_until(deadline).await,
        None => pending().await,
    }
}

async fn next_change(feed: &mut Option<Feed>) -> Option<Change> {
    match feed {
        Some(feed) => feed.recv().await,
        None => pending().await,
    }
}

#[cfg(test)]
mod tests;
