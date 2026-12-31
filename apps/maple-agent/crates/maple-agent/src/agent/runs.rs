//! Runs: one at a time per task, the desktop queue, steering and Stop.
//!
//! A run is Maple's unit of work on a task: it starts with a prompt and ends
//! when Pi's session settles and no queued message is left to send. Its
//! events reach the host as [`AgentRunEvent`]s tagged with the run's id.
//!
//! Messages sent while a desktop run works wait in the task's queue as
//! chips the user can edit, cancel or steer in. When the session settles,
//! the run sends the waiting chips together, as one turn, before it ends.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use pi_ai::{Content, ImageContent, Message, StopReason};
use pi_coding_agent::Delivery;
use pi_coding_agent::extensions::CustomMessageDraft;
use pi_coding_agent::{
    AgentSession, AgentSessionError, AgentSessionEvent, PromptOptions, PromptOutcome,
    SessionMessage,
};
use tokio::sync::{Notify, mpsc, watch};
use tokio_util::sync::CancellationToken;

use super::attachments::{
    AgentAttachment, AgentAttachmentStore, attachment_prompt, prompt_has_inline_images,
};
use super::config::unix_ms;
use super::runtime::AgentRuntime;
use super::store::SessionFacts;
use super::surface::{AGENT_SURFACE_INACTIVE_ERROR, AgentSurfaceAccess};
use super::timeline::{LiveTimeline, MAPLE_NOTICE_ENTRY, STOPPED_NOTICE_TEXT, error_item};
use super::{
    AgentCompactingActivity, AgentDesktopQueueSnapshot, AgentEventDispatcher, AgentPermissionMode,
    AgentQueueControlRequest, AgentQueuedMessage, AgentRunEvent, AgentRunTerminal, AgentRunUsage,
    AgentRuntimeHandle, AgentSendMessageRequest, AgentServiceEvent, AgentTaskState,
    AgentTimelineItem, MessageAction, SendDisposition, SendRejectionReason, TaskSettingsSnapshot,
    emit_agent_event,
};

mod live;
mod shell_progress;
use live::LiveSnapshot;
use shell_progress::ShellProgress;

const AGENT_RUN_EVENT_CAPACITY: usize = 256;
const MAX_DESKTOP_QUEUE_ITEMS: usize = 16;
const MAX_DESKTOP_QUEUE_TEXT_BYTES: usize = 32 * 1024;
const QUEUED_MESSAGE_ATTACHMENTS_ERROR: &str =
    "New attachments cannot be added while sending a queued message";
const EMPTY_PROMPT_ERROR: &str = "Prompt cannot be empty";
const IMAGE_ATTACHMENT_PREPARATION_ERROR: &str = "Maple could not prepare an image attachment. Your message was not sent and is being kept for retry. Remove or replace the attachment, then send it again.";
/// How often Stop repeats its abort until the run's prompt returns.
const STOP_REPEAT_INTERVAL: Duration = Duration::from_millis(100);
/// How long Stop and shutdown wait for a run to end before aborting it.
pub(super) const RUN_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

static NEXT_TIMELINE_REVISION: AtomicU64 = AtomicU64::new(1);

pub(super) fn next_timeline_revision() -> u64 {
    NEXT_TIMELINE_REVISION.fetch_add(1, Ordering::SeqCst)
}

static NEXT_RUN_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_QUEUE_ID: AtomicU64 = AtomicU64::new(1);

fn next_run_id() -> String {
    let sequence = NEXT_RUN_ID.fetch_add(1, Ordering::Relaxed);
    format!("run_{}_{sequence}", unix_ms())
}

fn next_queue_id() -> String {
    let sequence = NEXT_QUEUE_ID.fetch_add(1, Ordering::Relaxed);
    format!("queue_{}_{sequence}", unix_ms())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A message on its way to the model: what the user typed, the images they
/// attached, and, for a model that sees images, the images themselves.
#[derive(Clone, Debug, Default)]
struct Outgoing {
    text: String,
    attachments: Vec<AgentAttachment>,
    images: Vec<ImageContent>,
    /// Set for a message to the model alone, such as a background agent's
    /// result: Pi gets it as a custom message of this type, which the
    /// timeline does not show. It is never a chip the user sees, and goes
    /// to the model on its own.
    hidden: Option<&'static str>,
    /// Permission mode active when this message was queued (preserved across
    /// cancellation requeue so widening checks cannot be bypassed).
    enqueued_mode: Option<AgentPermissionMode>,
}

impl Outgoing {
    fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            ..Self::default()
        }
    }

    fn hidden(custom_type: &'static str, text: String) -> Self {
        Self {
            text,
            hidden: Some(custom_type),
            ..Self::default()
        }
    }

    /// A message read back from the text Pi was given, as when steering
    /// goes back to the queue. Its images are then referred to by source.
    fn from_prompt(prompt: String, store: &AgentAttachmentStore, session_id: &str) -> Self {
        match store.split_owned_prompt(session_id, &prompt) {
            Some((text, attachments)) => Self {
                text,
                images: attachments
                    .iter()
                    .filter(|attachment| attachment.is_image() && prompt_has_inline_images(&prompt))
                    .map(|attachment| ImageContent {
                        data: attachment.source.clone(),
                        mime_type: attachment.mime_type.clone(),
                    })
                    .collect(),
                attachments,
                ..Self::default()
            },
            None => Self::text(prompt),
        }
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty() && self.attachments.is_empty()
    }

    /// Resolve only this message's selected images just before it enters Pi.
    /// The queue keeps references, while Pi still receives ordinary pixels for
    /// its normal image normalization and context-token accounting.
    async fn prompt(
        &self,
        store: &AgentAttachmentStore,
        session_id: &str,
    ) -> Result<(String, Vec<ImageContent>), AgentSessionError> {
        let text = attachment_prompt(&self.text, &self.attachments, !self.images.is_empty());
        if self.images.is_empty() {
            return Ok((text, Vec::new()));
        }
        let store = store.clone();
        let session_id = session_id.to_string();
        let images = self.images.clone();
        tokio::task::spawn_blocking(move || {
            let mut messages = [Message::User(pi_ai::UserMessage {
                content: std::iter::once(Content::text(text))
                    .chain(images.into_iter().map(Content::Image))
                    .collect(),
                timestamp: 0,
            })];
            store.prepare_outgoing_context(&session_id, &mut messages)?;
            let Message::User(user) = &mut messages[0] else {
                unreachable!()
            };
            let mut text = Vec::new();
            let mut images = Vec::new();
            for block in std::mem::take(&mut user.content) {
                match block {
                    Content::Text(block) => text.push(block.text),
                    Content::Image(image) => images.push(image),
                }
            }
            Ok::<_, String>((text.join("\n\n"), images))
        })
        .await
        .map_err(|error| attachment_preparation_error(&error.to_string()))?
        .map_err(|error| attachment_preparation_error(&error))
    }

    /// A hidden message as the custom message Pi gets; `None` for a
    /// message the user sent.
    fn custom_draft(&self) -> Option<CustomMessageDraft> {
        Some(CustomMessageDraft {
            custom_type: self.hidden?.to_string(),
            content: vec![Content::text(self.text.clone())],
            display: false,
            details: None,
        })
    }

    /// Steer a message the user sent into the session's turn. A hidden
    /// message never is: it goes to the model as a turn of its own.
    async fn steer(
        &self,
        session: &AgentSession,
        store: &AgentAttachmentStore,
        session_id: &str,
    ) -> Result<PromptOutcome, AgentSessionError> {
        debug_assert!(self.hidden.is_none(), "a hidden message is not steered");
        let (text, images) = self.prompt(store, session_id).await?;
        session.steer(&text, images).await
    }
}

fn attachment_preparation_error(error: &str) -> AgentSessionError {
    log::warn!("Failed to prepare Agent image attachments: {error}");
    AgentSessionError::Failed(IMAGE_ATTACHMENT_PREPARATION_ERROR.to_string())
}

/// After a steering failure, keep that message and every later one in order.
/// The prompt already in flight can finish without losing its accepted input.
#[derive(Default)]
struct DeferredSteering {
    messages: Vec<Outgoing>,
    failure: Option<AgentTimelineItem>,
}

impl DeferredSteering {
    async fn steer(
        &mut self,
        message: Outgoing,
        session: &AgentSession,
        store: &AgentAttachmentStore,
        session_id: &str,
        events: &RunEvents,
    ) {
        if self.failure.is_none()
            && let Err(error) = message.steer(session, store, session_id).await
        {
            let item = error_item(error.to_string());
            events.publish(AgentRunEvent::Error(item.clone()));
            self.failure = Some(item);
        } else if self.failure.is_none() {
            return;
        }
        self.messages.push(message);
    }
}

/// Result of a guarded desktop message send: either admitted (with its run
/// handle and disposition) or rejected without starting/queueing because the
/// task's authoritative configuration changed before admission.
pub enum AgentSendOutcome {
    Admitted {
        handle: Box<AgentRunHandle>,
        disposition: SendDisposition,
        queue_id: Option<String>,
    },
    Rejected {
        reason: SendRejectionReason,
        current: TaskSettingsSnapshot,
    },
}

/// Resolved desktop message action, normalizing explicit [`MessageAction`] and
/// legacy `(steer, queue_id)` callers through one path.
#[derive(Clone, Copy)]
enum EffectiveAction<'a> {
    Send,
    Enqueue,
    Steer,
    EditQueued(&'a str),
    SteerQueued(&'a str),
}

impl<'a> EffectiveAction<'a> {
    fn from_request(request: &'a AgentSendMessageRequest) -> Self {
        match request.action.as_ref() {
            Some(MessageAction::Send) => Self::Send,
            Some(MessageAction::Enqueue) => Self::Enqueue,
            Some(MessageAction::Steer { .. }) => Self::Steer,
            Some(MessageAction::EditQueued { queue_id }) => Self::EditQueued(queue_id.as_str()),
            Some(MessageAction::SteerQueued { queue_id, .. }) => {
                Self::SteerQueued(queue_id.as_str())
            }
            None => match (request.steer, request.queue_id.as_deref()) {
                (true, Some(queue_id)) => Self::SteerQueued(queue_id),
                (false, Some(queue_id)) => Self::EditQueued(queue_id),
                (true, None) => Self::Steer,
                (false, None) => Self::Send,
            },
        }
    }

    fn has_queue_id(self) -> bool {
        matches!(self, Self::EditQueued(_) | Self::SteerQueued(_))
    }
}

fn mode_rank(mode: AgentPermissionMode) -> u8 {
    match mode {
        AgentPermissionMode::ReadOnly => 0,
        AgentPermissionMode::Auto => 1,
        AgentPermissionMode::FullAccess => 2,
    }
}

fn mode_widened(enqueued: AgentPermissionMode, live: AgentPermissionMode) -> bool {
    mode_rank(live) > mode_rank(enqueued)
}

/// What a send started, staged or steered.
pub struct AgentRunHandle {
    /// The run that took the message: a new one, or the run a staged or
    /// steered message joined.
    pub run_id: String,
    /// The run's events, for a caller that follows the run itself. Empty
    /// for a message that joined a run.
    pub events: mpsc::Receiver<AgentRunEvent>,
    /// How the run ended, once it has.
    pub terminal: watch::Receiver<Option<AgentRunTerminal>>,
    /// The tokens the run used, once it has ended.
    pub usage: watch::Receiver<Option<AgentRunUsage>>,
    /// Whether `events` dropped events because its reader fell behind.
    pub event_overflowed: Arc<AtomicBool>,
    /// The chip a staged message became.
    pub queued: Option<AgentQueuedMessage>,
    pub queue: AgentDesktopQueueSnapshot,
}

impl AgentRunHandle {
    /// A handle for a message that joined `run_id` rather than starting it.
    fn joined(
        run_id: String,
        queued: Option<AgentQueuedMessage>,
        queue: AgentDesktopQueueSnapshot,
    ) -> Self {
        let (_events_tx, events) = mpsc::channel(1);
        let (_terminal_tx, terminal) = watch::channel(None);
        let (_usage_tx, usage) = watch::channel(None);
        Self {
            run_id,
            events,
            terminal,
            usage,
            event_overflowed: Arc::new(AtomicBool::new(false)),
            queued,
            queue,
        }
    }
}

/// Publishes one run's events, in order, to the host and to the run's own
/// bounded channel. A slow reader of the channel never holds the run back:
/// events that do not fit are dropped and the overflow is flagged.
#[derive(Clone)]
pub(super) struct RunEvents {
    dispatcher: AgentEventDispatcher,
    session_id: Arc<str>,
    run_id: Arc<str>,
    sender: mpsc::Sender<AgentRunEvent>,
    overflowed: Arc<AtomicBool>,
    order: Arc<Mutex<LiveSnapshot>>,
}

impl RunEvents {
    fn new(
        dispatcher: AgentEventDispatcher,
        session_id: &str,
        run_id: &str,
    ) -> (Self, mpsc::Receiver<AgentRunEvent>) {
        let (sender, receiver) = mpsc::channel(AGENT_RUN_EVENT_CAPACITY);
        (
            Self {
                dispatcher,
                session_id: Arc::from(session_id),
                run_id: Arc::from(run_id),
                sender,
                overflowed: Arc::new(AtomicBool::new(false)),
                order: Arc::new(Mutex::new(LiveSnapshot::default())),
            },
            receiver,
        )
    }

    pub(super) fn publish(&self, event: AgentRunEvent) {
        self.publish_row(event, None, false);
    }

    fn publish_row(&self, mut event: AgentRunEvent, tool: Option<&str>, completed: bool) {
        let mut live = lock(&self.order);
        live.drain_changes(&self.session_id);
        let mut shared = event.clone();
        match &mut shared {
            AgentRunEvent::TimelineItem(item)
            | AgentRunEvent::Error(item)
            | AgentRunEvent::QueuePromoted { item, .. } => {
                item.revision = next_timeline_revision();
                *item = live.row(item.clone(), &self.run_id, tool, completed);
                if let AgentRunEvent::TimelineItem(original)
                | AgentRunEvent::Error(original)
                | AgentRunEvent::QueuePromoted { item: original, .. } = &mut event
                {
                    original.live = item.live.clone();
                    original.persisted = item.persisted.clone();
                    original.revision = item.revision;
                }
            }
            AgentRunEvent::HistoryReplaced => {
                live.epoch += 1;
            }
            _ => {}
        }
        {
            emit_agent_event(
                &self.dispatcher,
                AgentServiceEvent::Run {
                    session_id: self.session_id.to_string(),
                    run_id: self.run_id.to_string(),
                    event: shared,
                },
            );
        }
        if let Err(mpsc::error::TrySendError::Full(_)) = self.sender.try_send(event) {
            self.overflowed.store(true, Ordering::Release);
        }
    }

    /// Publish the row of an entry Maple appended itself, linked to the row
    /// the store keeps for that entry.
    fn publish_entry_row(&self, entry_id: &str, item: AgentTimelineItem) {
        {
            let mut live = lock(&self.order);
            live.drain_changes(&self.session_id);
            live.note_entry_row(entry_id, &item.id);
        }
        self.publish(AgentRunEvent::TimelineItem(item));
    }

    fn watch_store(&self, store: &Arc<crate::store::Store>, account: crate::store::AccountId) {
        let mut live = lock(&self.order);
        live.changes = Some(store.subscribe_changes());
        live.resolver = Some((Arc::clone(store), account));
    }

    fn watch_sources(&self, receipts: Option<crate::store::SourceReceipts>) {
        lock(&self.order).source_receipts = receipts;
    }

    fn drain_sources(&self) {
        lock(&self.order).drain_sources();
    }

    fn begin_message(&self) {
        lock(&self.order).begin_message();
    }

    fn note_source(&self, entry: &pi_coding_agent::session::SessionEntry) {
        let mut live = lock(&self.order);
        if let Some(receipt) = crate::store::SourceReceipt::of(entry) {
            live.note_source(receipt);
        }
        live.drain_changes(&self.session_id);
    }

    fn end_message(&self, message: &SessionMessage) -> Vec<AgentTimelineItem> {
        let mut live = lock(&self.order);
        let rows = live.end_message(message);
        live.drain_changes(&self.session_id);
        rows
    }
}

/// A run that has started and not yet finished.
struct ActiveRun {
    session_id: String,
    /// Cancelled by Stop.
    stopped: CancellationToken,
    /// Whether staged messages may still join the run. False once the run
    /// has sent its last queued messages, or was stopped.
    accepting: bool,
    /// Whether Pi is currently running automatic compaction inside this run.
    compacting: bool,
    events: RunEvents,
    /// The task's session, once the run has it.
    session: Option<AgentSession>,
    /// One ordered inbox, including messages sent before the session is ready.
    steers: mpsc::UnboundedSender<Outgoing>,
    task: Option<tokio::task::JoinHandle<()>>,
}

/// Active manual `/compact` work sharing the scheduler lock with [`ActiveRun`],
/// guaranteeing atomic exclusion against sends, deletes, unloads, and second
/// compactions without turning maintenance into a stageable chat run.
struct ManualCompaction {
    stopped: CancellationToken,
    session: Option<AgentSession>,
}

/// Active rewind holding the task against sends, deletes, unloads and other
/// rewinds, the way [`ManualCompaction`] holds it for `/compact`. Deliberately
/// separate from the compaction slot: a rewind is not a compaction and must
/// not surface in `RuntimeStatus` as one.
struct ManualRewind {
    stopped: CancellationToken,
    session: Option<AgentSession>,
}

/// RAII lease for one rewind. Dropping it on completion, error, or
/// cancellation removes the scheduler slot and wakes waiters; the runtime
/// status does not change, since a rewind reports nothing there.
pub(super) struct RewindGuard {
    runtime: Arc<AgentRuntime>,
    session_id: String,
}

impl RewindGuard {
    pub(super) fn attach_session(&self, session: AgentSession) {
        let mut state = self.runtime.runs.state();
        if let Some(activity) = state.rewinds.get_mut(&self.session_id) {
            activity.session = Some(session.clone());
            if activity.stopped.is_cancelled() {
                session.abort();
            }
        }
    }
}

impl Drop for RewindGuard {
    fn drop(&mut self) {
        let removed = self
            .runtime
            .runs
            .state()
            .rewinds
            .remove(&self.session_id)
            .is_some();
        if removed {
            self.runtime.runs.finished.notify_waiters();
        }
    }
}

/// RAII lease for one manual `/compact` operation. Dropping it on completion,
/// error, or cancellation removes the scheduler slot, wakes waiters, and
/// broadcasts updated runtime status.
pub(super) struct CompactionGuard {
    runtime: Arc<AgentRuntime>,
    session_id: String,
    stopped: CancellationToken,
}

impl CompactionGuard {
    pub(super) fn stopped(&self) -> &CancellationToken {
        &self.stopped
    }

    pub(super) fn attach_session(&self, session: AgentSession) {
        let mut state = self.runtime.runs.state();
        if let Some(activity) = state.compactions.get_mut(&self.session_id) {
            activity.session = Some(session.clone());
            if activity.stopped.is_cancelled() {
                session.abort();
            }
        }
    }
}

impl Drop for CompactionGuard {
    fn drop(&mut self) {
        let removed = self
            .runtime
            .runs
            .state()
            .compactions
            .remove(&self.session_id)
            .is_some();
        if removed {
            self.runtime.runs.finished.notify_waiters();
            self.runtime.emit_desktop_status();
        }
    }
}

impl ActiveRun {
    fn stageable(&self) -> bool {
        self.accepting && !self.stopped.is_cancelled()
    }

    fn steer(&mut self, message: Outgoing) {
        if self.steers.send(message).is_err() {
            log::warn!("The Agent run ended before it could accept steering");
        }
    }
}

/// A message waiting behind a run, with the images it shows a model that
/// sees them. A hidden message waits the same way, but the user never sees
/// it in the queue.
#[derive(Clone)]
struct Chip {
    message: AgentQueuedMessage,
    images: Vec<ImageContent>,
    hidden: Option<&'static str>,
    /// Permission mode active when the user queued or edited this chip. Used
    /// to revalidate queued work before promoting it if permissions widened.
    enqueued_mode: Option<AgentPermissionMode>,
}

impl Chip {
    fn new(
        session_id: &str,
        message: Outgoing,
        enqueued_mode: Option<AgentPermissionMode>,
    ) -> Self {
        let queue_id = next_queue_id();
        Self {
            message: AgentQueuedMessage {
                message_id: queue_id.clone(),
                queue_id,
                session_id: session_id.to_string(),
                text: message.text,
                attachments: message.attachments,
                created_ms: unix_ms(),
            },
            images: message.images,
            hidden: message.hidden,
            enqueued_mode,
        }
    }

    fn outgoing(self) -> Outgoing {
        Outgoing {
            text: self.message.text,
            attachments: self.message.attachments,
            images: self.images,
            hidden: self.hidden,
            enqueued_mode: self.enqueued_mode,
        }
    }
}

#[derive(Default)]
struct DesktopQueue {
    revision: u64,
    items: VecDeque<Chip>,
    /// A chip the user is editing; nothing is sent while one is.
    editing: Option<String>,
}

impl DesktopQueue {
    fn snapshot(&self) -> AgentDesktopQueueSnapshot {
        AgentDesktopQueueSnapshot {
            revision: self.revision,
            items: self
                .items
                .iter()
                .filter(|chip| chip.hidden.is_none())
                .map(|chip| chip.message.clone())
                .collect(),
        }
    }

    fn changed(&mut self) -> AgentDesktopQueueSnapshot {
        self.revision = self.revision.saturating_add(1);
        self.snapshot()
    }
}

fn empty_snapshot() -> AgentDesktopQueueSnapshot {
    AgentDesktopQueueSnapshot {
        revision: 0,
        items: Vec::new(),
    }
}

/// A runtime's active runs and its tasks' desktop queues.
#[derive(Default)]
pub(super) struct Runs {
    state: Mutex<RunsState>,
    /// Notified whenever a run ends.
    finished: Notify,
}

#[derive(Default)]
struct RunsState {
    runs: HashMap<String, ActiveRun>,
    compactions: HashMap<String, ManualCompaction>,
    rewinds: HashMap<String, ManualRewind>,
    queues: HashMap<String, DesktopQueue>,
}

impl RunsState {
    fn run_of(&self, session_id: &str) -> Option<(&String, &ActiveRun)> {
        self.runs
            .iter()
            .find(|(_, run)| run.session_id == session_id)
    }

    fn queue(&mut self, session_id: &str) -> &mut DesktopQueue {
        self.queues.entry(session_id.to_string()).or_default()
    }

    fn snapshot(&self, session_id: &str) -> AgentDesktopQueueSnapshot {
        self.queues
            .get(session_id)
            .map(DesktopQueue::snapshot)
            .unwrap_or_else(empty_snapshot)
    }

    fn remove_chip(
        &mut self,
        session_id: &str,
        queue_id: &str,
    ) -> Result<(Chip, AgentDesktopQueueSnapshot), String> {
        let Some(queue) = self.queues.get_mut(session_id) else {
            return Err("Queued Agent message is no longer available".to_string());
        };
        let Some(index) = queue
            .items
            .iter()
            .position(|item| item.message.queue_id == queue_id)
        else {
            return Err("Queued Agent message has already been sent".to_string());
        };
        let removed = queue.items.remove(index).expect("index was just found");
        if queue.editing.as_deref() == Some(queue_id) {
            queue.editing = None;
        }
        Ok((removed, queue.changed()))
    }

    /// Every chip, unless one is being edited.
    fn take_chips(&mut self, session_id: &str) -> Option<(Vec<Chip>, AgentDesktopQueueSnapshot)> {
        let queue = self.queues.get_mut(session_id)?;
        if queue.items.is_empty() || queue.editing.is_some() {
            return None;
        }
        let items = queue.items.drain(..).collect();
        Some((items, queue.changed()))
    }

    /// The hidden messages waiting behind a run, which leave the queue.
    fn take_hidden_chips(&mut self, session_id: &str) -> Vec<Chip> {
        let Some(queue) = self.queues.get_mut(session_id) else {
            return Vec::new();
        };
        let (hidden, visible): (VecDeque<Chip>, VecDeque<Chip>) = queue
            .items
            .drain(..)
            .partition(|chip| chip.hidden.is_some());
        queue.items = visible;
        hidden.into()
    }

    /// Every chip the user sees, unless one is being edited; hidden
    /// messages stay queued.
    fn take_visible_chips(
        &mut self,
        session_id: &str,
    ) -> Option<(Vec<Chip>, AgentDesktopQueueSnapshot)> {
        let queue = self.queues.get_mut(session_id)?;
        if queue.editing.is_some() || queue.items.iter().all(|chip| chip.hidden.is_some()) {
            return None;
        }
        let (hidden, visible): (VecDeque<Chip>, VecDeque<Chip>) = queue
            .items
            .drain(..)
            .partition(|chip| chip.hidden.is_some());
        queue.items = hidden;
        Some((visible.into(), queue.changed()))
    }
}

impl Runs {
    pub(super) fn while_all_idle<T>(
        &self,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let state = self.state();
        if !state.runs.is_empty() || !state.compactions.is_empty() {
            return Err("Agent work is active".into());
        }
        action()
    }

    pub(super) fn while_idle<T>(
        &self,
        session_id: &str,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let state = self.state();
        if state.run_of(session_id).is_some() {
            return Err("The task is running; its model cannot change".into());
        }
        if state.compactions.contains_key(session_id) {
            return Err(super::tasks::COMPACTING_BUSY_ERROR.into());
        }
        action()
    }

    pub(super) fn snapshot_marker(&self, session_id: &str) -> Option<(String, u64)> {
        self.state().run_of(session_id).map(|(id, run)| {
            let mut live = lock(&run.events.order);
            live.drain_changes(session_id);
            (id.clone(), live.epoch)
        })
    }

    pub(super) fn live_snapshot_page(
        &self,
        session_id: &str,
        max_rows: usize,
        max_bytes: usize,
    ) -> (Option<(String, u64)>, u64, Vec<AgentTimelineItem>, bool) {
        let state = self.state();
        if let Some((id, run)) = state.run_of(session_id) {
            let mut live = lock(&run.events.order);
            live.drain_changes(session_id);
            let (items, more) = live::bounded_tail(&live.items, max_rows, max_bytes);
            return (
                Some((id.clone(), live.epoch)),
                NEXT_TIMELINE_REVISION.load(Ordering::SeqCst) - 1,
                items,
                more || live.resync_required,
            );
        }
        (
            None,
            NEXT_TIMELINE_REVISION.load(Ordering::SeqCst) - 1,
            Vec::new(),
            false,
        )
    }

    fn state(&self) -> MutexGuard<'_, RunsState> {
        lock(&self.state)
    }

    /// Desktop runs by task id, as the status reports them.
    pub(super) fn desktop_runs(&self) -> HashMap<String, String> {
        self.state()
            .runs
            .iter()
            .map(|(run_id, run)| (run.session_id.clone(), run_id.clone()))
            .collect()
    }

    /// Tasks currently compacting (either inside an active run or via manual
    /// `/compact`), sorted deterministically by task id.
    pub(super) fn compacting_sessions(&self) -> Vec<AgentCompactingActivity> {
        let state = self.state();
        let mut activities: Vec<AgentCompactingActivity> = state
            .runs
            .iter()
            .filter(|(_, run)| run.compacting)
            .map(|(run_id, run)| AgentCompactingActivity {
                session_id: run.session_id.clone(),
                run_id: Some(run_id.clone()),
            })
            .chain(
                state
                    .compactions
                    .keys()
                    .map(|session_id| AgentCompactingActivity {
                        session_id: session_id.clone(),
                        run_id: None,
                    }),
            )
            .collect();
        activities.sort_by(|left, right| {
            left.session_id
                .cmp(&right.session_id)
                .then_with(|| left.run_id.cmp(&right.run_id))
        });
        activities
    }

    /// The tasks with any active chat run, manual compaction or rewind.
    pub(super) fn running_task_ids(&self) -> HashSet<String> {
        let state = self.state();
        state
            .runs
            .values()
            .map(|run| run.session_id.clone())
            .chain(state.compactions.keys().cloned())
            .chain(state.rewinds.keys().cloned())
            .collect()
    }

    /// Whether a chat run is currently active on `session_id`.
    pub(super) fn is_running(&self, session_id: &str) -> bool {
        self.state().run_of(session_id).is_some()
    }

    /// Whether `session_id` has any active scheduler activity (chat run,
    /// manual compaction or rewind). Use this for deletion, unloading,
    /// eviction, and maintenance exclusion.
    pub(super) fn is_busy(&self, session_id: &str) -> bool {
        let state = self.state();
        state.run_of(session_id).is_some()
            || state.compactions.contains_key(session_id)
            || state.rewinds.contains_key(session_id)
    }

    /// Whether `session_id` is currently compacting (manual `/compact` or
    /// mid-run auto-compaction).
    #[cfg(test)]
    pub(super) fn is_compacting(&self, session_id: &str) -> bool {
        let state = self.state();
        state.compactions.contains_key(session_id)
            || state
                .run_of(session_id)
                .is_some_and(|(_, run)| run.compacting)
    }

    /// Whether desktop messages can currently stage behind an active chat run.
    #[cfg(test)]
    pub(super) fn can_stage_messages(&self, session_id: &str) -> bool {
        let state = self.state();
        !state.compactions.contains_key(session_id)
            && state
                .run_of(session_id)
                .is_some_and(|(_, run)| run.stageable())
    }

    pub(super) fn queue_snapshot(&self, session_id: &str) -> AgentDesktopQueueSnapshot {
        self.state().snapshot(session_id)
    }

    pub(super) fn clear_queue(&self, session_id: &str) {
        self.state().queues.remove(session_id);
    }

    /// Stop every run, manual compaction and rewind and wait for them to
    /// end, aborting runs that take longer than [`RUN_SHUTDOWN_TIMEOUT`].
    pub(super) async fn stop_all(&self) {
        let tasks: Vec<tokio::task::JoinHandle<()>> = {
            let mut state = self.state();
            state.queues.clear();
            for compaction in state.compactions.values() {
                compaction.stopped.cancel();
                if let Some(session) = &compaction.session {
                    session.abort();
                }
            }
            for rewind in state.rewinds.values() {
                rewind.stopped.cancel();
                if let Some(session) = &rewind.session {
                    session.abort();
                }
            }
            state
                .runs
                .values_mut()
                .filter_map(|run| {
                    run.accepting = false;
                    run.stopped.cancel();
                    if let Some(session) = &run.session {
                        session.abort();
                    }
                    run.task.take()
                })
                .collect()
        };
        join_tasks(tasks, RUN_SHUTDOWN_TIMEOUT).await;
        let deadline = tokio::time::Instant::now() + RUN_SHUTDOWN_TIMEOUT;
        loop {
            let finished = self.finished.notified();
            tokio::pin!(finished);
            finished.as_mut().enable();
            {
                let state = self.state();
                if state.compactions.is_empty() && state.rewinds.is_empty() {
                    break;
                }
                for compaction in state.compactions.values() {
                    compaction.stopped.cancel();
                    if let Some(session) = &compaction.session {
                        session.abort();
                    }
                }
                for rewind in state.rewinds.values() {
                    rewind.stopped.cancel();
                    if let Some(session) = &rewind.session {
                        session.abort();
                    }
                }
            }
            if tokio::time::timeout_at(deadline, finished).await.is_err() {
                break;
            }
        }
        {
            let mut state = self.state();
            state.runs.clear();
            state.compactions.clear();
            state.rewinds.clear();
        }
        self.finished.notify_waiters();
    }
}

/// Wait for `tasks`, aborting those still running after `timeout`. Every
/// task is joined either way, so none outlives the call.
async fn join_tasks(mut tasks: Vec<tokio::task::JoinHandle<()>>, timeout: Duration) {
    let graceful = futures_util::future::join_all(tasks.iter_mut());
    if tokio::time::timeout(timeout, graceful).await.is_err() {
        for task in &tasks {
            task.abort();
        }
        let _ = futures_util::future::join_all(tasks).await;
    }
}

/// A run registered by a send and not set up yet.
struct NewRun {
    run_id: String,
    prompts: Vec<Outgoing>,
    /// Chips atomically reserved from the queue at registration; published as
    /// removed when the run launches, or restored if startup fails.
    consumed_chips: Vec<Chip>,
    consumed_snapshot: Option<AgentDesktopQueueSnapshot>,
    stopped: CancellationToken,
    receiver: mpsc::Receiver<AgentRunEvent>,
    events: RunEvents,
    steers: mpsc::UnboundedReceiver<Outgoing>,
}

/// What a send asks for once the queue and the task's run are considered.
enum Plan {
    /// The message joined a run (queued, steered, or updated an existing chip).
    Joined(AgentRunHandle, SendDisposition),
    /// A new run starts with these prompts, after taking these chips.
    Start(NewRun),
    /// The task's run is ending; try again once it has.
    Wait,
    /// Admission was rejected because queued work would run under widened permissions.
    Rejected(SendRejectionReason, TaskSettingsSnapshot),
}

enum TakeChips {
    Ready(Vec<Chip>, AgentDesktopQueueSnapshot),
    None,
    HeldForPolicyWidening(AgentPermissionMode),
}

fn combined_marker(
    main: Option<(String, u64)>,
    external_revision: u64,
) -> Option<super::AgentRunMarker> {
    if main.is_none() && external_revision == 0 {
        return None;
    }
    let (run_id, epoch) = main.unwrap_or_default();
    Some(super::AgentRunMarker {
        run_id,
        epoch,
        external_revision,
    })
}

async fn runtime_marker(runtime: &AgentRuntime, task: &str) -> Option<super::AgentRunMarker> {
    combined_marker(
        runtime.runs.snapshot_marker(task),
        runtime.external_agents.live_revision(task).await,
    )
}

/// A run registered to start that has not launched yet. Dropped before it
/// launches, as when its caller is cancelled while it waits on the task, it
/// forgets the run, which would otherwise keep the task busy with nothing to
/// end it.
struct Unlaunched<'a> {
    runtime: &'a AgentRuntime,
    run_id: Option<String>,
}

impl Unlaunched<'_> {
    /// The run is launching: its own task ends it from here.
    fn launched(mut self) {
        self.run_id = None;
    }
}

impl Drop for Unlaunched<'_> {
    fn drop(&mut self) {
        if let Some(run_id) = self.run_id.take() {
            self.runtime.forget_run(&run_id);
        }
    }
}

impl AgentRuntimeHandle {
    /// A run marker without loading Pi or reading transcript payloads.
    pub async fn live_task_marker(
        &self,
        task: &str,
    ) -> Result<Option<super::AgentRunMarker>, String> {
        self.verify_generation().await?;
        Ok(match self.current_runtime().await? {
            Some(runtime) => runtime_marker(&runtime, task).await,
            None => None,
        })
    }

    /// Capture only the bounded active overlay between stable committed/source
    /// markers. Whole-history replay remains in history_forward_page.
    pub async fn live_task_page(
        &self,
        task: &str,
        max_rows: usize,
        max_bytes: usize,
    ) -> Result<super::AgentLivePage, String> {
        self.verify_generation().await?;
        if max_rows == 0 || max_rows > 500 || !(256..=4 * 1024 * 1024).contains(&max_bytes) {
            return Err("Invalid live page limits".into());
        }
        let tasks = self.store()?;
        let runtime = self.current_runtime().await?;
        for _ in 0..16 {
            let before_run = match &runtime {
                Some(runtime) => runtime_marker(runtime, task).await,
                None => None,
            };
            let (stamp_store, stamp_task) = (Arc::clone(tasks.store()), task.to_string());
            let account = tasks.account();
            let before = tokio::task::spawn_blocking(move || {
                stamp_store.task_history_stamp(account, &stamp_task)
            })
            .await
            .map_err(|_| "Live page worker failed".to_string())?
            .map_err(|error| error.to_string())?;
            let (main_marker, revision, mut items, mut has_more) = runtime
                .as_ref()
                .map(|runtime| runtime.runs.live_snapshot_page(task, max_rows, max_bytes))
                .unwrap_or((
                    None,
                    NEXT_TIMELINE_REVISION.load(Ordering::SeqCst) - 1,
                    Vec::new(),
                    false,
                ));
            let external_revision = match &runtime {
                Some(runtime) => runtime.external_agents.live_revision(task).await,
                None => 0,
            };
            let marker = combined_marker(main_marker, external_revision);
            if let Some(runtime) = &runtime {
                for external in runtime.external_agents.live_rows(task).await {
                    let previous = items.iter_mut().find(|item| {
                        match (&item.persisted, &external.persisted) {
                            (Some(a), Some(b)) => {
                                a.task_id == b.task_id
                                    && a.rows_epoch == b.rows_epoch
                                    && a.row_seq == b.row_seq
                            }
                            _ => item.live.is_some() && item.live == external.live,
                        }
                    });
                    if let Some(previous) = previous {
                        let persisted = external
                            .persisted
                            .clone()
                            .or_else(|| previous.persisted.clone());
                        let alias = external.live.clone().or_else(|| previous.live.clone());
                        super::timeline::merge_item(previous, external);
                        previous.persisted = persisted;
                        previous.live = alias;
                    } else {
                        items.push(external);
                    }
                }
                if let Some(failure) = runtime.failures.get(task) {
                    items.push(failure);
                }
            }
            let (items, omitted) = live::bounded_tail(&items, max_rows, max_bytes);
            has_more |= omitted;
            let (stamp_store, stamp_task) = (Arc::clone(tasks.store()), task.to_string());
            let after = tokio::task::spawn_blocking(move || {
                stamp_store.task_history_stamp(account, &stamp_task)
            })
            .await
            .map_err(|_| "Live page worker failed".to_string())?
            .map_err(|error| error.to_string())?;
            let after_run = match &runtime {
                Some(runtime) => runtime_marker(runtime, task).await,
                None => None,
            };
            if before != after || before_run != marker || marker != after_run {
                continue;
            }
            return Ok(super::AgentLivePage {
                marker,
                stored_marker: (after.rows_epoch, after.last_seq),
                timeline_revision: revision,
                items,
                has_more,
                queue: runtime
                    .as_ref()
                    .map(|runtime| runtime.runs.queue_snapshot(task))
                    .unwrap_or(super::AgentDesktopQueueSnapshot {
                        revision: 0,
                        items: Vec::new(),
                    }),
            });
        }
        Err("The task changed while its live page was read; reload and try again".into())
    }

    /// Send a message to a task: start a run, or join the task's run as a
    /// queued chip, in-place queue edit, or steering.
    pub async fn send_message(
        &self,
        request: AgentSendMessageRequest,
    ) -> Result<AgentRunHandle, String> {
        match self.send_message_guarded(request).await? {
            AgentSendOutcome::Admitted { handle, .. } => Ok(*handle),
            AgentSendOutcome::Rejected { .. } => {
                Err("Task settings changed before this message could be sent".to_string())
            }
        }
    }

    /// Send a desktop message with optional Strict CAS settings precondition
    /// enforcement, returning a typed [`AgentSendOutcome`] that preserves
    /// authoritative settings on mismatch without starting or queueing work.
    pub async fn send_message_guarded(
        &self,
        request: AgentSendMessageRequest,
    ) -> Result<AgentSendOutcome, String> {
        self.verify_generation().await?;
        self.ensure_accepting_new_work()?;
        self.ensure_task_history_ready(&request.session_id).await?;
        let runtime = self.runtime().await?;
        let session_id = request.session_id.clone();
        let outcome = runtime.send_desktop_guarded(request).await?;
        if matches!(outcome, AgentSendOutcome::Admitted { .. }) {
            let tasks = runtime.store.clone();
            // Admission already succeeded. A metadata failure must not tell the
            // caller to resend a message which is running, queued, or steering.
            let recorded = tokio::task::spawn_blocking(move || {
                tasks
                    .store()
                    .touch_task_project(tasks.account(), &session_id, pi_ai::now_ms())
            })
            .await;
            if !matches!(recorded, Ok(Ok(()))) {
                log::warn!("Could not update recent project use after accepting a message");
            }
        }
        Ok(outcome)
    }

    /// Drop a message that waits behind the task's run.
    pub async fn cancel_queued_message(
        &self,
        request: AgentQueueControlRequest,
    ) -> Result<AgentDesktopQueueSnapshot, String> {
        let runtime = self.runtime().await?;
        let snapshot = {
            let mut state = runtime.runs.state();
            let (_, snapshot) = state.remove_chip(&request.session_id, &request.queue_id)?;
            snapshot
        };
        runtime.publish_queue(&request.session_id, snapshot.clone());
        Ok(snapshot)
    }

    /// Take a chip out of the queue to edit it in the composer.
    pub async fn unqueue_message_for_edit(
        &self,
        request: AgentQueueControlRequest,
    ) -> Result<AgentQueuedMessage, String> {
        let runtime = self.runtime().await?;
        let (removed, snapshot) = runtime
            .runs
            .state()
            .remove_chip(&request.session_id, &request.queue_id)?;
        runtime.publish_queue(&request.session_id, snapshot);
        Ok(removed.message)
    }

    /// Hold the queue while the user edits a chip: nothing is sent until
    /// the edit ends.
    pub async fn begin_queued_message_edit(
        &self,
        request: AgentQueueControlRequest,
    ) -> Result<(), String> {
        let runtime = self.runtime().await?;
        let mut state = runtime.runs.state();
        let Some(queue) = state.queues.get_mut(&request.session_id) else {
            return Err("Queued Agent message is no longer available".to_string());
        };
        if !queue
            .items
            .iter()
            .any(|item| item.message.queue_id == request.queue_id)
        {
            return Err("Queued Agent message has already been sent".to_string());
        }
        queue.editing = Some(request.queue_id);
        Ok(())
    }

    /// Release the hold of [`Self::begin_queued_message_edit`].
    pub async fn end_queued_message_edit(
        &self,
        request: AgentQueueControlRequest,
    ) -> Result<(), String> {
        let runtime = self.runtime().await?;
        let mut state = runtime.runs.state();
        if let Some(queue) = state.queues.get_mut(&request.session_id)
            && queue.editing.as_deref() == Some(request.queue_id.as_str())
        {
            queue.editing = None;
        }
        Ok(())
    }

    /// Stop a desktop run and any Maple subagents running for its task. The
    /// reply so far is kept, and the task gets a "Stopped by user" notice.
    pub async fn cancel_desktop_run(&self, run_id: String) -> Result<(), String> {
        let Some(runtime) = self.current_runtime().await? else {
            return Ok(());
        };
        let session_id = runtime.stop_run_session(&run_id);
        if let Some(session_id) = session_id {
            runtime.external_agents.stop_native_turns(&session_id).await;
        }
        Ok(())
    }

    /// Stop the shared task regardless of the interface that admitted it.
    pub async fn cancel_session(&self, session_id: &str) -> Result<(), String> {
        let runtime = self.runtime().await?;
        runtime
            .stop_task_run(session_id, RUN_SHUTDOWN_TIMEOUT)
            .await;
        Ok(())
    }

    /// Inject at Pi's next steering boundary without starting a new turn.
    /// False means the run settled before admission and consumed no message.
    pub async fn steer_surface_message(
        &self,
        access: &AgentSurfaceAccess,
        request: AgentSendMessageRequest,
    ) -> Result<bool, String> {
        let runtime = self.runtime().await?;
        if request.session_id != access.session_id() || !runtime.surface_holds(access) {
            return Err(AGENT_SURFACE_INACTIVE_ERROR.into());
        }
        let message = runtime.outgoing(&request).await?;
        if message.is_empty() {
            return Err(EMPTY_PROMPT_ERROR.into());
        }
        let mut state = runtime.runs.state();
        let Some(run) = state
            .runs
            .values_mut()
            .find(|run| run.session_id == request.session_id && run.stageable())
        else {
            return Ok(false);
        };
        run.steers
            .send(message)
            .map_err(|_| "The task stopped before accepting steering".to_string())?;
        Ok(true)
    }

    /// Send a calling surface's prompt to a task it holds: a run of its own,
    /// once the task's last run has ended, whose events go to the surface
    /// alone. Nothing is queued or steered. Cancelling `cancellation` stops
    /// the run, as Stop does, or the send while it waits.
    pub async fn send_surface_message(
        &self,
        access: &AgentSurfaceAccess,
        request: AgentSendMessageRequest,
        cancellation: CancellationToken,
    ) -> Result<AgentRunHandle, String> {
        self.verify_generation().await?;
        self.ensure_accepting_new_work()?;
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => return Err("The prompt was cancelled before admission".into()),
            result = self.ensure_task_history_ready(&request.session_id) => result?,
        }
        let runtime = self.runtime().await?;
        runtime.send_surface(access, request, cancellation).await
    }
}

impl AgentRuntime {
    /// Atomically claim the manual `/compact` activity slot for `session_id`
    /// under the shared scheduler lock. Fails if a chat run or another manual
    /// compaction is already active on the task.
    pub(super) fn begin_manual_compaction(
        self: &Arc<Self>,
        session_id: &str,
    ) -> Result<CompactionGuard, String> {
        let stopped = {
            let mut state = self.runs.state();
            if state.compactions.contains_key(session_id) {
                return Err(super::tasks::ALREADY_COMPACTING_ERROR.to_string());
            }
            if state.run_of(session_id).is_some() {
                return Err("This Agent task is already running".to_string());
            }
            let stopped = self.lifetime.child_token();
            state.compactions.insert(
                session_id.to_string(),
                ManualCompaction {
                    stopped: stopped.clone(),
                    session: None,
                },
            );
            stopped
        };
        self.emit_desktop_status();
        Ok(CompactionGuard {
            runtime: Arc::clone(self),
            session_id: session_id.to_string(),
            stopped,
        })
    }

    /// Atomically claim the rewind slot for `session_id` under the shared
    /// scheduler lock. Fails if a chat run, a manual compaction or another
    /// rewind is already active on the task. Unlike a compaction, a rewind
    /// does not surface in `RuntimeStatus`.
    pub(super) fn begin_rewind(self: &Arc<Self>, session_id: &str) -> Result<RewindGuard, String> {
        {
            let mut state = self.runs.state();
            if state.rewinds.contains_key(session_id)
                || state.compactions.contains_key(session_id)
                || state.run_of(session_id).is_some()
            {
                return Err(super::tasks::REWIND_BUSY_ERROR.to_string());
            }
            let stopped = self.lifetime.child_token();
            state.rewinds.insert(
                session_id.to_string(),
                ManualRewind {
                    stopped,
                    session: None,
                },
            );
        };
        Ok(RewindGuard {
            runtime: Arc::clone(self),
            session_id: session_id.to_string(),
        })
    }

    fn set_run_compacting(&self, run_id: &str, compacting: bool) {
        let changed = {
            let mut state = self.runs.state();
            state.runs.get_mut(run_id).is_some_and(|run| {
                let prev = run.compacting;
                run.compacting = compacting;
                prev != compacting
            })
        };
        if changed {
            self.emit_desktop_status();
        }
    }

    pub(super) fn publish_queue(&self, session_id: &str, snapshot: AgentDesktopQueueSnapshot) {
        let events = self
            .runs
            .state()
            .run_of(session_id)
            .map(|(_, run)| run.events.clone());
        if let Some(events) = events {
            events.publish(AgentRunEvent::QueueChanged(snapshot));
        }
    }

    async fn send_surface(
        self: &Arc<Self>,
        access: &AgentSurfaceAccess,
        request: AgentSendMessageRequest,
        cancellation: CancellationToken,
    ) -> Result<AgentRunHandle, String> {
        let session_id = request.session_id.clone();
        if session_id != access.session_id() {
            return Err("Agent surface access does not match this task".to_string());
        }
        if request.steer
            || request.queue_id.is_some()
            || matches!(
                request.action,
                Some(
                    MessageAction::Enqueue
                        | MessageAction::Steer { .. }
                        | MessageAction::EditQueued { .. }
                        | MessageAction::SteerQueued { .. }
                )
            )
        {
            return Err("A calling surface's message is never queued".to_string());
        }
        if !self.surface_holds(access) || self.store.get(&session_id)?.is_none() {
            return Err(AGENT_SURFACE_INACTIVE_ERROR.to_string());
        }
        let message = self.outgoing(&request).await?;
        if message.is_empty() {
            return Err(EMPTY_PROMPT_ERROR.to_string());
        }
        let run = {
            let mut state = self.runs.state();
            if cancellation.is_cancelled() {
                return Err("The prompt was cancelled before admission".into());
            }
            if state.compactions.contains_key(&session_id) {
                return Err(super::tasks::COMPACTING_BUSY_ERROR.into());
            }
            if state.rewinds.contains_key(&session_id) {
                return Err(super::tasks::REWIND_BUSY_ERROR.into());
            }
            if state.run_of(&session_id).is_some() {
                return Err("This task already has an active run".into());
            }
            self.register_run(&mut state, &session_id, vec![message], Vec::new())
        };
        // Once admitted, work belongs to the host. Transport cancellation or
        // EOF affects only the projection; explicit Stop uses cancel_session.
        let handle = self.start_run(&request, run).await?;
        self.settle_provisional(&session_id);
        Ok(handle)
    }

    /// Stop the task's run, whoever drives it, along with any Maple subagents
    /// working for the task, and wait at most `timeout` for them to end.
    pub(super) async fn stop_task_run(&self, session_id: &str, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        let stop_subagents = self.external_agents.stop_native_turns(session_id);
        let stop_run = async {
            loop {
                let finished = self.runs.finished.notified();
                tokio::pin!(finished);
                finished.as_mut().enable();
                {
                    let mut state = self.runs.state();
                    let mut active = false;
                    if let Some(run) = state
                        .runs
                        .values_mut()
                        .find(|run| run.session_id == session_id)
                    {
                        active = true;
                        run.accepting = false;
                        run.stopped.cancel();
                        if let Some(session) = &run.session {
                            session.abort();
                        }
                    }
                    if let Some(compaction) = state.compactions.get(session_id) {
                        active = true;
                        compaction.stopped.cancel();
                        if let Some(session) = &compaction.session {
                            session.abort();
                        }
                    }
                    if let Some(rewind) = state.rewinds.get(session_id) {
                        active = true;
                        rewind.stopped.cancel();
                        if let Some(session) = &rewind.session {
                            session.abort();
                        }
                    }
                    if !active {
                        return;
                    }
                }
                if tokio::time::timeout_at(deadline, finished).await.is_err() {
                    return;
                }
            }
        };
        let _ = tokio::time::timeout_at(deadline, async {
            tokio::join!(stop_run, stop_subagents);
        })
        .await;
    }

    #[cfg(test)]
    pub(super) fn stop_run(&self, run_id: &str) -> Result<(), String> {
        let _ = self.stop_run_session(run_id);
        Ok(())
    }

    fn stop_run_session(&self, run_id: &str) -> Option<String> {
        let mut state = self.runs.state();
        let run = state.runs.get_mut(run_id)?;
        let session_id = run.session_id.clone();
        run.accepting = false;
        run.stopped.cancel();
        if let Some(session) = &run.session {
            session.abort();
        }
        Some(session_id)
    }

    #[cfg(test)]
    async fn send_desktop(
        self: &Arc<Self>,
        request: AgentSendMessageRequest,
    ) -> Result<AgentRunHandle, String> {
        match self.send_desktop_guarded(request).await? {
            AgentSendOutcome::Admitted { handle, .. } => Ok(*handle),
            AgentSendOutcome::Rejected { .. } => {
                Err("Task settings changed before this message could be sent".to_string())
            }
        }
    }

    async fn send_desktop_guarded(
        self: &Arc<Self>,
        request: AgentSendMessageRequest,
    ) -> Result<AgentSendOutcome, String> {
        let action = EffectiveAction::from_request(&request);
        if action.has_queue_id() && !request.attachments.is_empty() {
            return Err(QUEUED_MESSAGE_ATTACHMENTS_ERROR.to_string());
        }
        let message = self.outgoing(&request).await?;
        let gate = self.store.ensure_gate_seeded(&request.session_id).await?;
        loop {
            let finished = self.runs.finished.notified();
            tokio::pin!(finished);
            finished.as_mut().enable();
            let plan = {
                // Hold the task gate's shared read lock across both the
                // precondition check and synchronous run/queue admission, then
                // drop it BEFORE waiting or launching the run.
                let gate_guard = gate.read().await;
                let Some(live) = gate_guard.as_ref() else {
                    return Err(format!("Failed to find Agent task {}", request.session_id));
                };
                if let Some(expected) = request.expected_settings.as_ref() {
                    if live.incarnation != expected.incarnation {
                        return Ok(AgentSendOutcome::Rejected {
                            reason: SendRejectionReason::IncarnationMismatch,
                            current: live.snapshot(),
                        });
                    }
                    if live.revision != expected.revision || live.mode != expected.permission_mode {
                        return Ok(AgentSendOutcome::Rejected {
                            reason: SendRejectionReason::SettingsMismatch,
                            current: live.snapshot(),
                        });
                    }
                }
                let live_snapshot = live.snapshot();
                let live_mode = Some(live.mode);
                self.plan_desktop_send(&request, &message, live_mode, Some(&live_snapshot))?
            };
            match plan {
                Plan::Rejected(reason, current) => {
                    return Ok(AgentSendOutcome::Rejected { reason, current });
                }
                Plan::Joined(handle, disposition) => {
                    let queue_id = handle.queued.as_ref().map(|item| item.queue_id.clone());
                    return Ok(AgentSendOutcome::Admitted {
                        handle: Box::new(handle),
                        disposition,
                        queue_id,
                    });
                }
                Plan::Wait => {
                    tokio::select! {
                        _ = &mut finished => {}
                        _ = self.lifetime.cancelled() => {
                            return Err(super::RUNTIME_NOT_RUNNING_ERROR.to_string());
                        }
                    }
                }
                Plan::Start(run) => {
                    let handle = self.start_run(&request, run).await?;
                    return Ok(AgentSendOutcome::Admitted {
                        handle: Box::new(handle),
                        disposition: SendDisposition::Started,
                        queue_id: None,
                    });
                }
            }
        }
    }

    /// Resolve committed IDs as one batch before accepting the message. The
    /// transcript and queue carry file references; only selected model context
    /// materializes image pixels at the provider boundary.
    async fn outgoing(&self, request: &AgentSendMessageRequest) -> Result<Outgoing, String> {
        let text = request.text.trim().to_string();
        if request.attachments.is_empty() {
            return Ok(Outgoing::text(text));
        }
        let session_id = request.session_id.clone();
        if self.store.get(&session_id)?.is_none() {
            return Err(format!("Failed to find Agent task {session_id}"));
        }
        let store = AgentAttachmentStore::new(Arc::clone(self.store.store()), self.store.account());
        let ids = request.attachments.clone();
        let attachments =
            tokio::task::spawn_blocking(move || store.resolve_and_pin(&session_id, &ids))
                .await
                .map_err(|error| format!("Failed to prepare attachments: {error}"))??;
        let images = if request.vision_capable {
            attachments
                .iter()
                .filter(|attachment| attachment.is_image())
                .map(|attachment| ImageContent {
                    data: attachment.source.clone(),
                    mime_type: attachment.mime_type.clone(),
                })
                .collect()
        } else {
            Vec::new()
        };
        Ok(Outgoing {
            text,
            attachments,
            images,
            hidden: None,
            enqueued_mode: None,
        })
    }

    /// Decide what a desktop send does, and register a new run atomically
    /// with that decision.
    fn plan_desktop_send(
        &self,
        request: &AgentSendMessageRequest,
        message: &Outgoing,
        live_mode: Option<AgentPermissionMode>,
        live_snapshot: Option<&TaskSettingsSnapshot>,
    ) -> Result<Plan, String> {
        let text = message.text.as_str();
        let session_id = request.session_id.as_str();
        let action = EffectiveAction::from_request(request);
        let mut state = self.runs.state();
        if state.compactions.contains_key(session_id) {
            return Err(super::tasks::COMPACTING_BUSY_ERROR.to_string());
        }
        if state.rewinds.contains_key(session_id) {
            return Err(super::tasks::REWIND_BUSY_ERROR.to_string());
        }
        let joinable = match state.run_of(session_id) {
            Some((run_id, run)) if run.stageable() => Some(run_id.clone()),
            Some(_) => return Ok(Plan::Wait),
            None => None,
        };

        if let Some(run_id) = joinable {
            match action {
                EffectiveAction::EditQueued(queue_id) => {
                    let (updated, snapshot) =
                        update_chip_text(&mut state, session_id, queue_id, text, live_mode)?;
                    let events = state.runs[&run_id].events.clone();
                    drop(state);
                    events.publish(AgentRunEvent::QueueChanged(snapshot.clone()));
                    return Ok(Plan::Joined(
                        AgentRunHandle::joined(run_id, Some(updated), snapshot),
                        SendDisposition::UpdatedQueued,
                    ));
                }
                EffectiveAction::SteerQueued(queue_id) => {
                    if !text.is_empty() {
                        update_chip_text(&mut state, session_id, queue_id, text, live_mode)?;
                    }
                    let (removed, snapshot) = state.remove_chip(session_id, queue_id)?;
                    let run = state.runs.get_mut(&run_id).expect("the run was just found");
                    run.steer(removed.outgoing());
                    let events = run.events.clone();
                    let queue = state.snapshot(session_id);
                    drop(state);
                    events.publish(AgentRunEvent::QueueChanged(snapshot));
                    return Ok(Plan::Joined(
                        AgentRunHandle::joined(run_id, None, queue),
                        SendDisposition::Steered,
                    ));
                }
                EffectiveAction::Steer => {
                    let mut steered = Vec::new();
                    let snapshot = if message.is_empty() {
                        let Some((items, snapshot)) = state.take_visible_chips(session_id) else {
                            return Err(if state.snapshot(session_id).items.is_empty() {
                                EMPTY_PROMPT_ERROR.to_string()
                            } else {
                                "Queued messages cannot be steered while one is being edited"
                                    .to_string()
                            });
                        };
                        steered.extend(items.into_iter().map(Chip::outgoing));
                        Some(snapshot)
                    } else {
                        let mut steered_msg = message.clone();
                        steered_msg.enqueued_mode = live_mode;
                        steered.push(steered_msg);
                        None
                    };
                    let run = state.runs.get_mut(&run_id).expect("the run was just found");
                    for message in steered {
                        run.steer(message);
                    }
                    let events = run.events.clone();
                    let queue = state.snapshot(session_id);
                    drop(state);
                    if let Some(snapshot) = snapshot {
                        events.publish(AgentRunEvent::QueueChanged(snapshot));
                    }
                    return Ok(Plan::Joined(
                        AgentRunHandle::joined(run_id, None, queue),
                        SendDisposition::Steered,
                    ));
                }
                EffectiveAction::Send | EffectiveAction::Enqueue => {
                    if message.is_empty() {
                        return Err(EMPTY_PROMPT_ERROR.to_string());
                    }
                    if text.len() > MAX_DESKTOP_QUEUE_TEXT_BYTES {
                        return Err("Queued Agent message is too large".to_string());
                    }
                    let queue = state.queue(session_id);
                    if queue.items.len() >= MAX_DESKTOP_QUEUE_ITEMS {
                        return Err("Agent task already has too many queued messages".to_string());
                    }
                    let chip = Chip::new(session_id, message.clone(), live_mode);
                    let queued = chip.message.clone();
                    queue.items.push_back(chip);
                    let snapshot = queue.changed();
                    let events = state.runs[&run_id].events.clone();
                    drop(state);
                    events.publish(AgentRunEvent::QueueChanged(snapshot.clone()));
                    return Ok(Plan::Joined(
                        AgentRunHandle::joined(run_id, Some(queued), snapshot),
                        SendDisposition::Queued,
                    ));
                }
            }
        }

        // No run: start one. A chip the user steers goes alone; a chip edited
        // in place updates its existing queue entry (releasing any edit hold)
        // and runs the queue in order without duplicating it; otherwise
        // leftover chips go first and the draft after them. Chips are removed
        // only once the run launches, so a setup failure leaves them in place.
        let leftover_widened = |state: &RunsState, exclude_id: Option<&str>| {
            let Some(live) = live_mode else {
                return false;
            };
            state.queues.get(session_id).is_some_and(|queue| {
                queue.items.iter().any(|chip| {
                    chip.hidden.is_none()
                        && exclude_id != Some(chip.message.queue_id.as_str())
                        && chip
                            .enqueued_mode
                            .is_some_and(|enqueued| mode_widened(enqueued, live))
                })
            })
        };
        let (prompts, consumed) = match action {
            EffectiveAction::SteerQueued(queue_id) => {
                if !text.is_empty() {
                    update_chip_text(&mut state, session_id, queue_id, text, live_mode)?;
                }
                let chip = state
                    .queues
                    .get(session_id)
                    .and_then(|queue| {
                        queue
                            .items
                            .iter()
                            .find(|item| item.message.queue_id == queue_id)
                    })
                    .ok_or_else(|| "Queued Agent message has already been sent".to_string())?;
                (vec![chip.clone().outgoing()], vec![queue_id.to_string()])
            }
            EffectiveAction::EditQueued(queue_id) => {
                if leftover_widened(&state, Some(queue_id))
                    && let Some(snapshot) = live_snapshot
                {
                    return Ok(Plan::Rejected(
                        SendRejectionReason::SettingsMismatch,
                        snapshot.clone(),
                    ));
                }
                update_chip_text(&mut state, session_id, queue_id, text, live_mode)?;
                let leftover: Vec<Chip> = state
                    .queues
                    .get(session_id)
                    .map(|queue| queue.items.iter().cloned().collect())
                    .unwrap_or_default();
                let consumed = leftover
                    .iter()
                    .map(|chip| chip.message.queue_id.clone())
                    .collect();
                let prompts: Vec<Outgoing> = leftover.into_iter().map(Chip::outgoing).collect();
                if prompts.is_empty() {
                    return Err(EMPTY_PROMPT_ERROR.to_string());
                }
                (prompts, consumed)
            }
            EffectiveAction::Send | EffectiveAction::Enqueue | EffectiveAction::Steer => {
                if leftover_widened(&state, None)
                    && let Some(snapshot) = live_snapshot
                {
                    return Ok(Plan::Rejected(
                        SendRejectionReason::SettingsMismatch,
                        snapshot.clone(),
                    ));
                }
                let leftover: Vec<Chip> = state
                    .queues
                    .get(session_id)
                    .map(|queue| queue.items.iter().cloned().collect())
                    .unwrap_or_default();
                let consumed = leftover
                    .iter()
                    .map(|chip| chip.message.queue_id.clone())
                    .collect();
                let mut prompts: Vec<Outgoing> = leftover.into_iter().map(Chip::outgoing).collect();
                if !message.is_empty() {
                    prompts.push(message.clone());
                }
                if prompts.is_empty() {
                    return Err(EMPTY_PROMPT_ERROR.to_string());
                }
                (prompts, consumed)
            }
        };
        Ok(Plan::Start(
            self.register_run(&mut state, session_id, prompts, consumed),
        ))
    }

    /// Register a run of `surface` for `session_id`, to start with
    /// `prompts`. A desktop run's events also go to the host.
    fn register_run(
        &self,
        state: &mut RunsState,
        session_id: &str,
        prompts: Vec<Outgoing>,
        consumed: Vec<String>,
    ) -> NewRun {
        self.host.cancel_integrity_check();
        let run_id = next_run_id();
        let (events, receiver) = RunEvents::new(self.host.events.clone(), session_id, &run_id);
        events.watch_store(self.store.store(), self.store.account());
        // Stopping the runtime stops the run, also before it has a task.
        let stopped = self.lifetime.child_token();
        let (steers, steering) = mpsc::unbounded_channel();
        // Atomically reserve consumed queue chips at registration so no
        // concurrent edit or steer can mutate a chip whose clone is already
        // preparing to launch. Restored if startup fails.
        let mut consumed_chips = Vec::with_capacity(consumed.len());
        let mut consumed_snapshot = None;
        for queue_id in &consumed {
            if let Ok((chip, snapshot)) = state.remove_chip(session_id, queue_id) {
                consumed_chips.push(chip);
                consumed_snapshot = Some(snapshot);
            }
        }
        state.runs.insert(
            run_id.clone(),
            ActiveRun {
                session_id: session_id.to_string(),
                stopped: stopped.clone(),
                accepting: true,
                compacting: false,
                events: events.clone(),
                session: None,
                steers,
                task: None,
            },
        );
        NewRun {
            run_id,
            prompts,
            consumed_chips,
            consumed_snapshot,
            stopped,
            receiver,
            events,
            steers: steering,
        }
    }

    /// Set up a registered run and start it.
    async fn start_run(
        self: &Arc<Self>,
        request: &AgentSendMessageRequest,
        run: NewRun,
    ) -> Result<AgentRunHandle, String> {
        match self
            .prepare_run_session(request, &run.prompts, &run.events)
            .await
        {
            Ok(session) => self.launch_run(&request.session_id, run, session),
            Err(error) => {
                self.restore_failed_run_start(&request.session_id, run);
                Err(error)
            }
        }
    }

    /// Drop a registered run that could not start, restoring any reserved queue
    /// chips and any steering messages accepted while session prep ran.
    fn restore_failed_run_start(&self, session_id: &str, mut run: NewRun) {
        let mut accepted_steers = Vec::new();
        while let Ok(message) = run.steers.try_recv() {
            if message.hidden.is_none() {
                accepted_steers.push(message);
            }
        }
        let snapshot = {
            let mut state = self.runs.state();
            state.runs.remove(&run.run_id);
            if run.consumed_chips.is_empty() && accepted_steers.is_empty() {
                None
            } else {
                let queue = state.queue(session_id);
                for message in accepted_steers.into_iter().rev() {
                    let mode = message.enqueued_mode;
                    queue.items.push_front(Chip::new(session_id, message, mode));
                }
                for chip in run.consumed_chips.into_iter().rev() {
                    queue.items.push_front(chip);
                }
                Some(queue.changed())
            }
        };
        if let Some(snapshot) = snapshot {
            run.events.publish(AgentRunEvent::QueueChanged(snapshot));
        }
        self.runs.finished.notify_waiters();
    }

    /// Drop a registered run that could not start.
    fn forget_run(&self, run_id: &str) {
        self.runs.state().runs.remove(run_id);
        self.runs.finished.notify_waiters();
    }

    /// Hand the model a message the user does not see, such as a background
    /// agent's result: behind the task's run, as its next turn, or in a run
    /// of its own. The task must be loaded.
    pub(super) async fn deliver_hidden(
        self: &Arc<Self>,
        session_id: &str,
        custom_type: &'static str,
        text: String,
    ) -> Result<(), String> {
        let message = Outgoing::hidden(custom_type, text);
        loop {
            let finished = self.runs.finished.notified();
            tokio::pin!(finished);
            finished.as_mut().enable();
            let plan = {
                let mut state = self.runs.state();
                if state.compactions.contains_key(session_id)
                    || state.rewinds.contains_key(session_id)
                {
                    Plan::Wait
                } else {
                    match state.run_of(session_id) {
                        Some((run_id, run)) if run.stageable() => {
                            let run_id = run_id.clone();
                            state.queue(session_id).items.push_back(Chip::new(
                                session_id,
                                message.clone(),
                                None,
                            ));
                            let queue = state.snapshot(session_id);
                            Plan::Joined(
                                AgentRunHandle::joined(run_id, None, queue),
                                SendDisposition::Queued,
                            )
                        }
                        Some(_) => Plan::Wait,
                        // Chips left from an earlier run wait for the user's
                        // next send; the message goes alone.
                        None => Plan::Start(self.register_run(
                            &mut state,
                            session_id,
                            vec![message.clone()],
                            Vec::new(),
                        )),
                    }
                }
            };
            match plan {
                Plan::Joined(_, _) | Plan::Rejected(_, _) => return Ok(()),
                Plan::Wait => {
                    tokio::select! {
                        _ = &mut finished => {}
                        _ = self.lifetime.cancelled() => {
                            return Err(super::RUNTIME_NOT_RUNNING_ERROR.to_string());
                        }
                    }
                }
                Plan::Start(run) => {
                    // Registered before the task is looked up, so an unload
                    // sees the task busy; dropped here, the run goes too.
                    let unlaunched = Unlaunched {
                        runtime: self,
                        run_id: Some(run.run_id.clone()),
                    };
                    let Some(session) = self.loaded_session(session_id).await else {
                        return Err(format!("Agent task {session_id} is not open"));
                    };
                    self.wake(session_id)?;
                    unlaunched.launched();
                    return self.launch_run(session_id, run, session).map(|_| ());
                }
            }
        }
    }

    /// A run is new activity: it wakes a settled task, which stays active
    /// until it is settled again by hand.
    fn wake(&self, session_id: &str) -> Result<(), String> {
        let settled = self
            .store
            .get(session_id)?
            .is_some_and(|row| row.state == AgentTaskState::Settled);
        if settled
            && let Some(woken) = self
                .store
                .update(session_id, |row| row.state = AgentTaskState::Active)?
        {
            emit_agent_event(
                &self.host.events,
                AgentServiceEvent::SessionUpdated {
                    session_id: session_id.to_string(),
                    run_id: None,
                    session: woken.summary(),
                },
            );
        }
        Ok(())
    }

    /// Start a registered run on the task's session.
    fn launch_run(
        self: &Arc<Self>,
        session_id: &str,
        run: NewRun,
        session: AgentSession,
    ) -> Result<AgentRunHandle, String> {
        let NewRun {
            run_id,
            prompts,
            consumed_chips,
            consumed_snapshot,
            stopped,
            receiver,
            events,
            mut steers,
        } = run;

        // Desktop sends and background hidden deliveries share this path.
        events.watch_sources(self.store.source_receipts(session_id));
        let (terminal_tx, terminal) = watch::channel(None);
        let (usage_tx, usage) = watch::channel(None);
        let overflowed = Arc::clone(&events.overflowed);
        // Spawned under the registry's lock, and only while the runtime
        // lives: shutdown cancels the lifetime before it collects the runs'
        // tasks, so it joins every task there is.
        let mut state = self.runs.state();
        if self.lifetime.is_cancelled() || !state.runs.contains_key(&run_id) {
            state.runs.remove(&run_id);
            let mut accepted_steers = Vec::new();
            while let Ok(message) = steers.try_recv() {
                if message.hidden.is_none() {
                    accepted_steers.push(message);
                }
            }
            let restored = if consumed_chips.is_empty() && accepted_steers.is_empty() {
                None
            } else {
                let queue = state.queue(session_id);
                for message in accepted_steers.into_iter().rev() {
                    let mode = message.enqueued_mode;
                    queue.items.push_front(Chip::new(session_id, message, mode));
                }
                for chip in consumed_chips.into_iter().rev() {
                    queue.items.push_front(chip);
                }
                Some(queue.changed())
            };
            drop(state);
            if let Some(snapshot) = restored {
                events.publish(AgentRunEvent::QueueChanged(snapshot));
            }
            self.runs.finished.notify_waiters();
            return Err(super::RUNTIME_NOT_RUNNING_ERROR.to_string());
        }
        let queue = state.snapshot(session_id);
        let run = state
            .runs
            .get_mut(&run_id)
            .expect("checked above, under the same lock");
        run.session = Some(session.clone());
        if let Some(snapshot) = consumed_snapshot {
            events.publish(AgentRunEvent::QueueChanged(snapshot));
        }
        events.publish(AgentRunEvent::Started);
        run.task = Some(tokio::spawn(Arc::clone(self).drive_run(DrivenRun {
            run_id: run_id.clone(),
            session_id: session_id.to_string(),
            session,
            events,
            prompts,
            stopped,
            terminal: terminal_tx,
            usage: usage_tx,
            steers,
        })));
        drop(state);
        Ok(AgentRunHandle {
            run_id,
            events: receiver,
            terminal,
            usage,
            event_overflowed: overflowed,
            queued: None,
            queue,
        })
    }

    /// The task's session for a run, with the task woken and named.
    async fn prepare_run_session(
        &self,
        request: &AgentSendMessageRequest,
        prompts: &[Outgoing],
        events: &RunEvents,
    ) -> Result<AgentSession, String> {
        let session_id = request.session_id.as_str();
        let row = self
            .store
            .get(session_id)?
            .ok_or_else(|| format!("Failed to find Agent task {session_id}"))?;
        // A started task may run on another model: it switches from this run.
        let model_id = request.model.clone().unwrap_or_else(|| self.model.clone());
        let model = self
            .pi_model(
                &model_id,
                request.context_limit.map(|limit| limit as u64),
                Some(request.vision_capable),
            )
            .await;
        let (session, switched) = self.switch_task_session(&row, model).await?;
        if let Some((entry_id, notice)) = switched {
            // Surfaces show the task's new model from the start of the run.
            if let Some(row) = self.store.get(session_id)? {
                events.publish(AgentRunEvent::SessionUpdated(row.summary()));
            }
            events.publish_entry_row(&entry_id, notice);
        }
        self.failures.clear(session_id);
        self.wake(session_id)?;
        // Named from the first message with text: images alone say nothing,
        // and a hidden message is not the user's.
        if super::tasks::names_from_prompt(&row)
            && let Some(first) = prompts
                .iter()
                .filter(|message| message.hidden.is_none())
                .map(|message| message.text.as_str())
                .find(|text| !text.is_empty())
        {
            let title = super::tasks::session_title_from_prompt(first);
            if let Some(named) = self
                .store
                .update(session_id, |row| row.title = title.clone())?
            {
                events.publish(AgentRunEvent::SessionUpdated(named.summary()));
                self.generate_title(session_id, first, title);
            }
        }
        Ok(session)
    }

    async fn drive_run(self: Arc<Self>, run: DrivenRun) {
        let DrivenRun {
            run_id,
            session_id,
            session,
            events,
            mut prompts,
            stopped,
            terminal,
            usage,
            mut steers,
        } = run;
        let attachments =
            AgentAttachmentStore::new(Arc::clone(self.store.store()), self.store.account());
        let watch = RunWatch {
            state: Arc::default(),
            shells: ShellProgress::new(session.extension_context().cwd()),
        };
        let shell_status = watch.shells.start(events.clone());
        let listener = session.subscribe({
            let events = events.clone();
            let watch = watch.clone();
            let live = Mutex::new(LiveTimeline::default());
            let runtime = Arc::downgrade(&self);
            let run_id = run_id.clone();
            move |event| watch.observe(event, &live, &events, &runtime, &run_id)
        });

        // The task's MCP servers and built-in CUA start with its run, which
        // waits a little for them, as Pi's first prompt does.
        let vision = session
            .model()
            .is_some_and(|model| model.input.contains(&pi_ai::InputModality::Image));
        if let Some(notice) = self
            .start_task_integrations(&session_id, vision, &stopped)
            .await
        {
            events.publish(AgentRunEvent::SetupWarning(notice));
        }

        let mut failure = None;
        let mut prompted = false;
        let mut unsubmitted = Vec::new();
        let mut deferred = DeferredSteering::default();
        while !stopped.is_cancelled() {
            // Consecutive messages of the same visibility go together as one
            // turn: visible user messages via steering, hidden messages by
            // appending earlier ones before triggering the turn with the last.
            let first_hidden = prompts
                .first()
                .is_some_and(|message| message.hidden.is_some());
            let batch = prompts
                .iter()
                .position(|message| message.hidden.is_some() != first_hidden)
                .unwrap_or(prompts.len());
            if batch == 0 {
                break;
            }
            let mut sending: Vec<Outgoing> = prompts.drain(..batch).collect();
            let result = if first_hidden {
                if stopped.is_cancelled() {
                    unsubmitted.extend(sending);
                    break;
                }
                while let Ok(message) = steers.try_recv() {
                    deferred
                        .steer(message, &session, &attachments, &session_id, &events)
                        .await;
                }
                if stopped.is_cancelled() || deferred.failure.is_some() {
                    unsubmitted.extend(sending);
                    break;
                }
                let last = sending.pop().expect("hidden batch is non-empty");
                let context = session.extension_context();
                for draft in sending.iter().filter_map(Outgoing::custom_draft) {
                    context.send_message(draft, Delivery::Append);
                }
                prompted = true;
                let draft = last
                    .custom_draft()
                    .expect("hidden message has a custom draft");
                until_stopped(
                    &session,
                    &stopped,
                    with_steering(
                        &session,
                        &attachments,
                        &session_id,
                        &mut steers,
                        &mut deferred,
                        &events,
                        session.send_custom_message(draft),
                    ),
                )
                .await
            } else {
                let first = sending.remove(0);
                // Preparation can fail before Pi records the first message. Keep
                // ownership of the entire batch until that preparation succeeds.
                let (text, images) = match first.prompt(&attachments, &session_id).await {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        failure = Some(error.to_string());
                        unsubmitted.push(first);
                        unsubmitted.extend(sending);
                        break;
                    }
                };
                if stopped.is_cancelled() {
                    unsubmitted.push(first);
                    unsubmitted.extend(sending);
                    break;
                }
                // Steering queued before the prompt joins its first turn, so
                // several messages make one turn.
                while let Ok(message) = steers.try_recv() {
                    deferred
                        .steer(message, &session, &attachments, &session_id, &events)
                        .await;
                }
                for message in sending {
                    deferred
                        .steer(message, &session, &attachments, &session_id, &events)
                        .await;
                }
                if stopped.is_cancelled() {
                    unsubmitted.push(first);
                    break;
                }
                prompted = true;
                let options = PromptOptions {
                    images,
                    expand: false,
                    ..PromptOptions::default()
                };
                until_stopped(
                    &session,
                    &stopped,
                    with_steering(
                        &session,
                        &attachments,
                        &session_id,
                        &mut steers,
                        &mut deferred,
                        &events,
                        session.prompt(&text, options),
                    ),
                )
                .await
            };
            if let Err(error) = result {
                // What was not sent yet goes back to the queue below.
                failure = Some(error.to_string());
                break;
            }
            if stopped.is_cancelled() || deferred.failure.is_some() {
                break;
            }
            // A message steered in after Pi's last look would wait for the
            // task's next prompt; send it now, before the messages still
            // waiting and the queued chips.
            // Close admission under the same lock used by send, then drain
            // everything accepted before that boundary before clearing Pi's queue.
            // Revalidate queued user chips against the live TaskGate so a
            // widening permission change never promotes previously queued work
            // without explicit confirmation.
            // Hold the task gate's shared read lock across synchronous
            // `take_chips_or_close` so a concurrent widening commit cannot land
            // between reading `live_mode` and promoting previously queued chips.
            let chips = {
                let gate = self.store.gate(&session_id);
                let gate_guard = gate.read().await;
                let live_mode = gate_guard.as_ref().map(|state| state.mode);
                self.take_chips_or_close(&run_id, &session_id, live_mode)
            };
            while let Ok(message) = steers.try_recv() {
                deferred
                    .steer(message, &session, &attachments, &session_id, &events)
                    .await;
            }
            if deferred.failure.is_some() {
                if let TakeChips::Ready(chips, snapshot) = chips {
                    events.publish(AgentRunEvent::QueueChanged(snapshot));
                    prompts.extend(chips.into_iter().map(Chip::outgoing));
                }
                break;
            }
            let (stranded, _) = session.clear_queue();
            let waiting = std::mem::take(&mut prompts);
            prompts = stranded
                .into_iter()
                .map(|prompt| Outgoing::from_prompt(prompt, &attachments, &session_id))
                .collect();
            prompts.extend(waiting);
            match chips {
                TakeChips::Ready(chips, snapshot) => {
                    events.publish(AgentRunEvent::QueueChanged(snapshot));
                    prompts.extend(chips.into_iter().map(Chip::outgoing));
                }
                TakeChips::HeldForPolicyWidening(mode) => {
                    let label = match mode {
                        AgentPermissionMode::ReadOnly => "Read only",
                        AgentPermissionMode::Auto => "Auto",
                        AgentPermissionMode::FullAccess => "Full access",
                    };
                    events.publish(AgentRunEvent::SetupWarning(format!(
                        "Queued messages were held because permissions widened to {label}. Review and send them again."
                    )));
                    if prompts.is_empty() {
                        break;
                    }
                }
                TakeChips::None if prompts.is_empty() => break,
                TakeChips::None => {}
            }
        }
        // No accepted message may be left in the inbox when its receiver drops.
        if let Some(run) = self.runs.state().runs.get_mut(&run_id) {
            run.accepting = false;
        }
        session.unsubscribe(listener);
        shell_status.stop().await;

        let cancelled = stopped.is_cancelled();
        if cancelled || failure.is_some() || deferred.failure.is_some() {
            // Only messages Pi has not accepted go back to the queue. In
            // particular, a prompt error after recording its input must not
            // duplicate that input on retry.
            let (stranded, _) = session.clear_queue();
            let mut unsent = unsubmitted;
            if !prompted && unsent.is_empty() {
                // No batch started. Otherwise its first message is already
                // here, and its stranded steers precede the remaining batches.
                unsent.append(&mut prompts);
            }
            unsent.extend(
                stranded
                    .into_iter()
                    .map(|prompt| Outgoing::from_prompt(prompt, &attachments, &session_id)),
            );
            unsent.append(&mut deferred.messages);
            while let Ok(message) = steers.try_recv() {
                unsent.push(message);
            }
            unsent.extend(std::mem::take(&mut prompts));
            if cancelled {
                // Hidden messages still waiting go into the history with the
                // rest; the user's chips wait for their next send.
                let waiting = self.runs.state().take_hidden_chips(&session_id);
                unsent.extend(waiting.into_iter().map(Chip::outgoing));
            }
            self.requeue(&session, &session_id, unsent, &events);
        }
        if cancelled && prompted {
            let id = format!("stopped-{}", pi_ai::now_ms());
            session.extension_context().append_entry(
                MAPLE_NOTICE_ENTRY,
                Some(super::timeline::stopped_notice_data(&id)),
            );
            events.publish(AgentRunEvent::TimelineItem(
                super::timeline::labeled_notice_item(
                    id,
                    "stopped",
                    "Agent notice",
                    STOPPED_NOTICE_TEXT,
                    pi_ai::now_ms(),
                ),
            ));
        }
        let failed = failure.is_some() || deferred.failure.is_some();
        if let Some(item) = deferred.failure {
            // This error was already shown when steering failed, including
            // when Stop raced with the failed attachment preparation.
            self.remember_failure(&session_id, item);
        } else if let Some(error) = failure {
            let item = error_item(error);
            self.remember_failure(&session_id, item.clone());
            events.publish(AgentRunEvent::Error(item));
        }
        let terminal_state = if cancelled {
            AgentRunTerminal::Cancelled
        } else if failed || last_reply_failed(&session) {
            AgentRunTerminal::Failed
        } else {
            AgentRunTerminal::Completed
        };
        if watch.retried() {
            // Failed attempts that Pi retried left error rows behind; the
            // stored history hides them.
            events.publish(AgentRunEvent::HistoryReplaced);
        }

        let facts = session.with_session(SessionFacts::of);
        match self.store.refresh_caches(&session_id, &facts) {
            Ok(Some(row)) => events.publish(AgentRunEvent::SessionUpdated(row.summary())),
            Ok(None) => {}
            Err(error) => log::warn!("Failed to update the Agent task index: {error}"),
        }
        let _ = usage.send(Some(watch.usage()));
        events.publish(AgentRunEvent::Finished(terminal_state));
        let _ = terminal.send(Some(terminal_state));
        let was_compacting = self
            .runs
            .state()
            .runs
            .remove(&run_id)
            .is_some_and(|run| run.compacting);
        if was_compacting {
            self.emit_desktop_status();
        }
        self.runs.finished.notify_waiters();
    }

    /// The chips to send next, or, when there are none (or visible chips were
    /// queued under a narrower permission mode than now applies), stop the run
    /// from taking more: a later send starts its own run.
    fn take_chips_or_close(
        &self,
        run_id: &str,
        session_id: &str,
        live_mode: Option<AgentPermissionMode>,
    ) -> TakeChips {
        let mut state = self.runs.state();
        if let Some(live) = live_mode
            && let Some(queue) = state.queues.get(session_id)
            && queue.editing.is_none()
            && queue.items.iter().any(|chip| {
                chip.hidden.is_none()
                    && chip
                        .enqueued_mode
                        .is_some_and(|enqueued| mode_widened(enqueued, live))
            })
        {
            if let Some(run) = state.runs.get_mut(run_id) {
                run.accepting = false;
            }
            return TakeChips::HeldForPolicyWidening(live);
        }
        match state.take_chips(session_id) {
            Some((chips, snapshot)) => TakeChips::Ready(chips, snapshot),
            None => {
                if let Some(run) = state.runs.get_mut(run_id) {
                    run.accepting = false;
                }
                TakeChips::None
            }
        }
    }

    /// Put messages a stopped run never sent back at the head of the queue.
    fn requeue(
        &self,
        session: &AgentSession,
        session_id: &str,
        messages: Vec<Outgoing>,
        events: &RunEvents,
    ) {
        // A hidden message is not the user's to send again: it goes into
        // the task's history, where the model reads it with the next prompt.
        let (hidden, messages): (Vec<Outgoing>, Vec<Outgoing>) = messages
            .into_iter()
            .partition(|message| message.hidden.is_some());
        let context = session.extension_context();
        for draft in hidden.iter().filter_map(Outgoing::custom_draft) {
            context.send_message(draft, Delivery::Append);
        }
        if messages.is_empty() {
            return;
        }
        let snapshot = {
            let mut state = self.runs.state();
            let queue = state.queue(session_id);
            for message in messages.into_iter().rev() {
                let mode = message.enqueued_mode;
                queue.items.push_front(Chip::new(session_id, message, mode));
            }
            queue.changed()
        };
        events.publish(AgentRunEvent::QueueChanged(snapshot));
    }
}

/// Poll the prompt and the run's steering inbox together. Only this future
/// drains the inbox, so async input handlers cannot reorder accepted steers.
async fn with_steering(
    session: &AgentSession,
    attachments: &AgentAttachmentStore,
    session_id: &str,
    steers: &mut mpsc::UnboundedReceiver<Outgoing>,
    deferred: &mut DeferredSteering,
    events: &RunEvents,
    prompt: impl std::future::Future<Output = Result<PromptOutcome, AgentSessionError>>,
) -> Result<PromptOutcome, AgentSessionError> {
    tokio::pin!(prompt);
    loop {
        tokio::select! {
            result = &mut prompt => return result,
            Some(message) = steers.recv() => {
                deferred.steer(message, session, attachments, session_id, events).await;
            }
        }
    }
}

/// Run one prompt. Stop aborts it, and keeps aborting until the prompt
/// returns: an abort that lands while Pi is still setting the run up would
/// otherwise be forgotten when the run starts.
pub(super) async fn until_stopped<T>(
    session: &AgentSession,
    stopped: &CancellationToken,
    prompt: impl std::future::Future<Output = Result<T, AgentSessionError>>,
) -> Result<T, AgentSessionError> {
    tokio::pin!(prompt);
    if let Some(result) = tokio::select! {
        biased;
        result = &mut prompt => Some(result),
        _ = stopped.cancelled() => None,
    } {
        return result;
    }
    let mut again = tokio::time::interval(STOP_REPEAT_INTERVAL);
    loop {
        session.abort();
        tokio::select! {
            biased;
            result = &mut prompt => return result,
            _ = again.tick() => {}
        }
    }
}

/// Change a chip's text in place, releasing any active edit hold on it.
fn update_chip_text(
    state: &mut RunsState,
    session_id: &str,
    queue_id: &str,
    text: &str,
    live_mode: Option<AgentPermissionMode>,
) -> Result<(AgentQueuedMessage, AgentDesktopQueueSnapshot), String> {
    if text.len() > MAX_DESKTOP_QUEUE_TEXT_BYTES {
        return Err("Queued Agent message is too large".to_string());
    }
    let Some(queue) = state.queues.get_mut(session_id) else {
        return Err("Queued Agent message is no longer available".to_string());
    };
    let Some(item) = queue
        .items
        .iter_mut()
        .find(|item| item.message.queue_id == queue_id)
    else {
        return Err("Queued Agent message has already been sent".to_string());
    };
    if text.is_empty() && item.message.attachments.is_empty() {
        return Err(EMPTY_PROMPT_ERROR.to_string());
    }
    item.message.text = text.to_string();
    if let Some(mode) = live_mode {
        item.enqueued_mode = Some(mode);
    }
    let updated = item.message.clone();
    if queue.editing.as_deref() == Some(queue_id) {
        queue.editing = None;
    }
    let snapshot = queue.changed();
    Ok((updated, snapshot))
}

/// Whether the session's last reply failed.
fn last_reply_failed(session: &AgentSession) -> bool {
    session
        .messages()
        .iter()
        .rev()
        .find_map(|message| match message {
            SessionMessage::Llm(Message::Assistant(reply)) => Some(reply.stop_reason),
            _ => None,
        })
        .is_some_and(|reason| reason == StopReason::Error)
}

struct DrivenRun {
    run_id: String,
    session_id: String,
    session: AgentSession,
    events: RunEvents,
    prompts: Vec<Outgoing>,
    stopped: CancellationToken,
    terminal: watch::Sender<Option<AgentRunTerminal>>,
    usage: watch::Sender<Option<AgentRunUsage>>,
    steers: mpsc::UnboundedReceiver<Outgoing>,
}

/// What a run's listener saw: the usage of its replies and whether Pi
/// retried.
#[derive(Clone)]
struct RunWatch {
    state: Arc<Mutex<RunWatchState>>,
    shells: Arc<ShellProgress>,
}

#[derive(Default)]
struct RunWatchState {
    usage: AgentRunUsage,
    retried: bool,
}

impl RunWatch {
    fn observe(
        &self,
        event: &AgentSessionEvent,
        live: &Mutex<LiveTimeline>,
        events: &RunEvents,
        runtime: &std::sync::Weak<AgentRuntime>,
        run_id: &str,
    ) {
        // Pi has released its session lock before forwarding these callbacks.
        // Observed identities remain useful even when the preceding SQL write failed.
        events.drain_sources();
        match event {
            AgentSessionEvent::Agent(event) => {
                if matches!(event, pi_agent_core::AgentEvent::MessageStart { message }
                    if matches!(message, SessionMessage::Llm(Message::User(_) | Message::Assistant(_)) | SessionMessage::Custom(_)))
                {
                    events.begin_message();
                }
                if let pi_agent_core::AgentEvent::MessageEnd {
                    message: SessionMessage::Llm(Message::Assistant(reply)),
                } = event
                {
                    let mut state = lock(&self.state);
                    state.usage.input_tokens += reply.usage.input;
                    state.usage.output_tokens += reply.usage.output;
                    state.usage.total_tokens += reply.usage.total_tokens;
                    state.usage.cached_read_tokens += reply.usage.cache_read;
                    state.usage.cached_write_tokens += reply.usage.cache_write;
                }
                let projected = lock(live).rows(event);
                let (rows, tool, completed) = if let pi_agent_core::AgentEvent::MessageEnd {
                    message,
                } = event
                {
                    let rows = events.end_message(message);
                    (
                        if rows.is_empty() { projected } else { rows },
                        LiveSnapshot::tool_for_message(message),
                        true,
                    )
                } else {
                    let tool = match event {
                        pi_agent_core::AgentEvent::ToolExecutionStart { tool_call_id, .. }
                        | pi_agent_core::AgentEvent::ToolExecutionUpdate { tool_call_id, .. }
                        | pi_agent_core::AgentEvent::ToolExecutionEnd { tool_call_id, .. } => {
                            Some(tool_call_id.as_str())
                        }
                        _ => None,
                    };
                    (projected, tool, false)
                };
                self.shells.publish(event, rows, tool, completed, events);
            }
            AgentSessionEvent::EntryAppended { entry } => events.note_source(entry),
            AgentSessionEvent::RetryStart { .. } => lock(&self.state).retried = true,
            AgentSessionEvent::CompactionStart { .. } => {
                if let Some(runtime) = runtime.upgrade() {
                    runtime.set_run_compacting(run_id, true);
                }
                events.publish(AgentRunEvent::Compacting);
            }
            AgentSessionEvent::CompactionEnd { result, error, .. } => {
                if let Some(runtime) = runtime.upgrade() {
                    runtime.set_run_compacting(run_id, false);
                }
                if result.is_some() {
                    events.publish(AgentRunEvent::Compacted);
                    events.publish(AgentRunEvent::HistoryReplaced);
                } else if let Some(error) = error {
                    log::warn!("Agent compaction failed: {error}");
                }
            }
            AgentSessionEvent::PersistenceError(_) => {
                // Store adapters latch the typed failure for visible retry.
                // Pi's generic error string can contain paths or values.
                log::warn!("Agent task changes are waiting for a persistence retry");
            }
            AgentSessionEvent::ExtensionError(report) => {
                log::warn!("An Agent extension failed: {report:?}");
            }
            _ => {}
        }
    }

    fn usage(&self) -> AgentRunUsage {
        lock(&self.state).usage
    }

    fn retried(&self) -> bool {
        lock(&self.state).retried
    }
}

/// The error rows of runs that failed before Pi recorded anything, by task,
/// kept so a reload still shows why the last run ended.
#[derive(Default)]
pub(super) struct Failures {
    rows: Mutex<HashMap<String, AgentTimelineItem>>,
}

impl Failures {
    pub(super) fn get(&self, session_id: &str) -> Option<AgentTimelineItem> {
        lock(&self.rows).get(session_id).cloned()
    }

    pub(super) fn set(&self, session_id: &str, item: AgentTimelineItem) {
        lock(&self.rows).insert(session_id.to_string(), item);
    }

    pub(super) fn clear(&self, session_id: &str) {
        lock(&self.rows).remove(session_id);
    }
}

impl AgentRuntime {
    fn remember_failure(&self, session_id: &str, item: AgentTimelineItem) {
        self.failures.set(session_id, item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::attachments::split_attachment_prompt;
    use crate::agent::tests::{Harness, eventually, finished};

    #[test]
    fn external_only_markers_retain_revision_after_a_turn_finishes() {
        assert!(combined_marker(None, 0).is_none());
        let running = combined_marker(None, 10).unwrap();
        let finished = combined_marker(None, 11).unwrap();
        assert!(running.run_id.is_empty());
        assert_ne!(running, finished);
        assert_eq!(Some(finished), combined_marker(None, 11));
        assert_ne!(
            combined_marker(Some(("run".into(), 3)), 10),
            combined_marker(Some(("run".into(), 3)), 11)
        );
    }

    #[tokio::test]
    async fn ordinary_pi_callbacks_reconcile_adapter_receipts_with_saved_rows() {
        let harness = Harness::new().await;
        let runtime = harness.runtime().await;
        let task = harness.create_task().await;
        let mut identities = Vec::new();
        for _ in 0..2 {
            harness.faux.push_text("Repeated answer.");
            let mut handle = harness.send(&task, "Repeated question.").await;
            assert_eq!(finished(&mut handle).await, AgentRunTerminal::Completed);
            let mut completed = HashMap::new();
            while let Ok(event) = handle.events.try_recv() {
                if let AgentRunEvent::TimelineItem(row) = event
                    && let Some(identity) = row.persisted
                {
                    assert!(row.live.is_some());
                    completed.insert(row.role, identity);
                }
            }
            let user = completed
                .remove(&Some("user".into()))
                .expect("saved user row");
            let assistant = completed
                .remove(&Some("assistant".into()))
                .expect("saved assistant row");
            assert_ne!(user.row_seq, assistant.row_seq);
            identities.extend([user, assistant]);
        }
        let history = runtime
            .store
            .store()
            .history_forward_page(
                runtime.store.account(),
                &crate::store::HistoryPageRequest {
                    task: task.clone(),
                    cursor: None,
                    limit_rows: Some(20),
                    limit_bytes: None,
                },
                crate::store::PageTransport::Local,
            )
            .unwrap();
        for identity in &identities {
            assert!(
                history
                    .rows
                    .iter()
                    .any(|row| row.rows_epoch == identity.rows_epoch
                        && row.row_seq == identity.row_seq
                        && row.update_seq == identity.update_seq)
            );
        }
        let unique: HashSet<_> = identities.iter().map(|identity| identity.row_seq).collect();
        assert_eq!(unique.len(), 4);
    }

    #[tokio::test]
    async fn background_hidden_delivery_uses_the_same_adapter_receipt_feed() {
        let harness = Harness::new().await;
        let runtime = harness.runtime().await;
        let task = harness.create_task().await;
        harness.faux.push_text("Initial answer.");
        let mut first = harness.send(&task, "Start.").await;
        assert_eq!(finished(&mut first).await, AgentRunTerminal::Completed);
        harness.faux.push_text("Background answer.");
        runtime
            .deliver_hidden(&task, "maple.test", "Background result.".into())
            .await
            .unwrap();
        eventually(|| runtime.runs.state().runs.is_empty()).await;
        let saved = harness.recorder.events().into_iter().find_map(|event| {
            if let AgentServiceEvent::Run {
                event: AgentRunEvent::TimelineItem(row),
                ..
            } = event
                && row.text.as_deref() == Some("Background answer.")
            {
                row.persisted
            } else {
                None
            }
        });
        assert!(
            saved.is_some(),
            "hidden-triggered assistant replies carry saved identities"
        );
    }

    #[tokio::test]
    async fn steering_before_session_setup_keeps_its_order_and_survives_stop() {
        for stop in [false, true] {
            let harness = Harness::new().await;
            let runtime = harness.runtime().await;
            let task = harness.create_task().await;
            let request = AgentSendMessageRequest {
                session_id: task.clone(),
                text: "First".into(),
                model: None,
                context_limit: Some(200_000),
                vision_capable: false,
                steer: false,
                queue_id: None,
                attachments: Vec::new(),
                expected_settings: None,
                action: None,
            };
            let Plan::Start(run) = runtime
                .plan_desktop_send(&request, &Outgoing::text("First"), None, None)
                .unwrap()
            else {
                panic!("the first message starts a run");
            };
            for text in ["Second", "Third"] {
                let steer = AgentSendMessageRequest {
                    text: text.into(),
                    steer: true,
                    ..request.clone()
                };
                assert!(matches!(
                    runtime
                        .plan_desktop_send(&steer, &Outgoing::text(text), None, None)
                        .unwrap(),
                    Plan::Joined(_, _)
                ));
            }
            if stop {
                runtime.stop_run(&run.run_id).unwrap();
            } else {
                harness.faux.push_text("Done.");
            }
            let mut handle = runtime.start_run(&request, run).await.unwrap();
            let terminal = finished(&mut handle).await;
            if stop {
                assert_eq!(terminal, AgentRunTerminal::Cancelled);
                assert!(harness.faux.requests().is_empty());
                let queue = runtime.runs.queue_snapshot(&task);
                let texts: Vec<_> = queue.items.iter().map(|item| item.text.as_str()).collect();
                assert_eq!(texts, ["First", "Second", "Third"]);
            } else {
                assert_eq!(terminal, AgentRunTerminal::Completed);
                let requests = harness.faux.requests();
                assert_eq!(requests.len(), 1);
                let texts: Vec<_> = requests[0]
                    .context
                    .messages
                    .iter()
                    .filter_map(|message| match message {
                        Message::User(user) => Some(pi_ai::content_text(&user.content)),
                        _ => None,
                    })
                    .collect();
                assert_eq!(texts, ["First", "Second", "Third"]);
            }
        }
    }

    #[tokio::test]
    async fn failed_batch_image_preparation_preserves_order_and_retry_does_not_duplicate() {
        const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
        for failed_index in [0, 1] {
            let harness = Harness::new().await;
            let runtime = harness.runtime().await;
            let task = harness.create_task().await;
            let image = harness
                .handle
                .import_image_attachments(
                    task.clone(),
                    vec![super::super::attachments::AgentImageUpload {
                        name: "screen.png".into(),
                        data_url: format!("data:image/png;base64,{PNG}"),
                    }],
                )
                .await
                .unwrap()
                .remove(0);
            let request = AgentSendMessageRequest {
                session_id: task.clone(),
                text: String::new(),
                model: None,
                context_limit: Some(200_000),
                vision_capable: true,
                steer: false,
                queue_id: None,
                attachments: Vec::new(),
                expected_settings: None,
                action: None,
            };
            let texts = ["First", "Second", "Third"];
            let mut prompts: Vec<_> = texts.iter().map(|text| Outgoing::text(*text)).collect();
            prompts[failed_index] = runtime
                .outgoing(&AgentSendMessageRequest {
                    text: texts[failed_index].into(),
                    attachments: vec![image.id.clone()],
                    ..request.clone()
                })
                .await
                .unwrap();
            let original = std::fs::read(&image.execution_path).unwrap();
            let mut changed = original.clone();
            *changed.last_mut().unwrap() ^= 1;
            std::fs::write(&image.execution_path, changed).unwrap();
            let run = runtime.register_run(&mut runtime.runs.state(), &task, prompts, Vec::new());
            if failed_index > 0 {
                harness.faux.push_text("First accepted.");
            }
            let mut handle = runtime.start_run(&request, run).await.unwrap();
            assert_eq!(finished(&mut handle).await, AgentRunTerminal::Failed);
            let queue = runtime.runs.queue_snapshot(&task);
            let queued: Vec<_> = queue.items.iter().map(|item| item.text.as_str()).collect();
            assert_eq!(queued, texts[failed_index..]);
            let session = runtime.loaded_session(&task).await.unwrap();
            let user_texts = || {
                pi_coding_agent::messages::convert_to_llm(&session.messages())
                    .into_iter()
                    .filter_map(|message| match message {
                        Message::User(user) => {
                            let text = pi_ai::content_text(&user.content);
                            Some(match split_attachment_prompt(&text) {
                                Some((typed, _)) => typed,
                                None => text,
                            })
                        }
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(user_texts(), texts[..failed_index]);
            let errors = harness
                .recorder
                .events()
                .into_iter()
                .filter(|event| {
                    matches!(event, AgentServiceEvent::Run {
                        event: AgentRunEvent::Error(item), ..
                    } if item.text.as_deref() == Some(IMAGE_ATTACHMENT_PREPARATION_ERROR))
                })
                .count();
            assert_eq!(errors, 1);

            std::fs::write(&image.execution_path, original).unwrap();
            harness.faux.push_text("Retry accepted.");
            let mut retry = runtime.send_desktop(request).await.unwrap();
            assert_eq!(finished(&mut retry).await, AgentRunTerminal::Completed);
            assert!(runtime.runs.queue_snapshot(&task).items.is_empty());
            assert_eq!(user_texts(), texts);
        }
    }

    #[tokio::test]
    async fn stop_after_batch_steering_preserves_order_before_later_batches() {
        let harness = Harness::new().await;
        let runtime = harness.runtime().await;
        let task = harness.create_task().await;
        let request = AgentSendMessageRequest {
            session_id: task.clone(),
            text: String::new(),
            model: None,
            context_limit: Some(200_000),
            vision_capable: false,
            steer: false,
            queue_id: None,
            attachments: Vec::new(),
            expected_settings: None,
            action: None,
        };
        let run = runtime.register_run(
            &mut runtime.runs.state(),
            &task,
            vec![
                Outgoing::text("First"),
                Outgoing::text("Second"),
                Outgoing::text("Third"),
                Outgoing::hidden("maple.test", "Hidden".into()),
                Outgoing::text("Later"),
            ],
            Vec::new(),
        );
        let session = runtime
            .prepare_run_session(&request, &run.prompts, &run.events)
            .await
            .unwrap();
        let cancelled_at_boundary = Arc::new(AtomicBool::new(false));
        let listener = session.subscribe({
            let stopped = run.stopped.clone();
            let cancelled_at_boundary = cancelled_at_boundary.clone();
            move |event| {
                if matches!(event, AgentSessionEvent::QueueUpdate { steering, .. }
                    if steering.iter().any(|text| text == "Third"))
                {
                    cancelled_at_boundary.store(true, Ordering::SeqCst);
                    stopped.cancel();
                }
            }
        });
        let mut handle = runtime.launch_run(&task, run, session.clone()).unwrap();
        assert_eq!(finished(&mut handle).await, AgentRunTerminal::Cancelled);
        session.unsubscribe(listener);
        assert!(cancelled_at_boundary.load(Ordering::SeqCst));
        assert!(harness.faux.requests().is_empty());
        let queue = runtime.runs.queue_snapshot(&task);
        let texts: Vec<_> = queue.items.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(texts, ["First", "Second", "Third", "Later"]);
        assert!(
            session
                .messages()
                .iter()
                .all(|message| !matches!(message, SessionMessage::Llm(Message::User(_))))
        );
    }

    #[tokio::test]
    async fn guarded_send_rejects_stale_settings_and_incarnation_mismatch_without_starting_run() {
        use crate::agent::{
            AgentSendDecision, AgentUpdateTaskSettingsRequest, SettingsPrecondition,
            TaskSettingsPatch,
        };

        // AgentSendDecision decodes both legacy bare run IDs and tagged objects.
        let legacy: AgentSendDecision =
            serde_json::from_value(serde_json::json!("run_legacy")).expect("legacy string decodes");
        assert_eq!(
            legacy,
            AgentSendDecision::Admitted {
                run_id: "run_legacy".into(),
                disposition: SendDisposition::Started,
                queue_id: None,
            }
        );

        let harness = Harness::new().await;
        let task = harness.create_task().await;
        let incarnation = harness.handle.store_incarnation().unwrap();

        // Advance revision from 0 -> 1 (Auto -> ReadOnly).
        harness
            .handle
            .update_task_settings(AgentUpdateTaskSettingsRequest {
                session_id: task.clone(),
                expected_incarnation: incarnation.clone(),
                base_revision: 0,
                operation_id: None,
                patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::ReadOnly),
            })
            .await
            .unwrap();

        // Stale revision 0 is rejected without calling the model.
        let stale = harness
            .handle
            .send_message_guarded(AgentSendMessageRequest {
                session_id: task.clone(),
                text: "Stale send".into(),
                model: Some("glm-5-3".into()),
                context_limit: Some(200_000),
                vision_capable: false,
                steer: false,
                queue_id: None,
                attachments: Vec::new(),
                expected_settings: Some(SettingsPrecondition {
                    incarnation: incarnation.clone(),
                    revision: 0,
                    permission_mode: AgentPermissionMode::Auto,
                }),
                action: Some(MessageAction::Send),
            })
            .await
            .unwrap();
        match stale {
            AgentSendOutcome::Rejected { reason, current } => {
                assert_eq!(reason, SendRejectionReason::SettingsMismatch);
                assert_eq!(current.revision, 1);
                assert_eq!(
                    current.settings.permission_mode,
                    AgentPermissionMode::ReadOnly
                );
            }
            AgentSendOutcome::Admitted { .. } => panic!("stale revision must be rejected"),
        }
        assert!(harness.faux.requests().is_empty());

        // Wrong incarnation is rejected with IncarnationMismatch.
        let wrong_incarnation = harness
            .handle
            .send_message_guarded(AgentSendMessageRequest {
                session_id: task.clone(),
                text: "Wrong incarnation".into(),
                model: Some("glm-5-3".into()),
                context_limit: Some(200_000),
                vision_capable: false,
                steer: false,
                queue_id: None,
                attachments: Vec::new(),
                expected_settings: Some(SettingsPrecondition {
                    incarnation: "other-incarnation".into(),
                    revision: 1,
                    permission_mode: AgentPermissionMode::ReadOnly,
                }),
                action: Some(MessageAction::Send),
            })
            .await
            .unwrap();
        assert!(matches!(
            wrong_incarnation,
            AgentSendOutcome::Rejected {
                reason: SendRejectionReason::IncarnationMismatch,
                ..
            }
        ));
        assert!(harness.faux.requests().is_empty());
    }

    #[tokio::test]
    async fn guarded_send_rechecks_settings_after_plan_wait_when_previous_run_ends() {
        use crate::agent::{
            AgentUpdateTaskSettingsRequest, SettingsPrecondition, TaskSettingsPatch,
        };

        let harness = Harness::new().await;
        let runtime = harness.runtime().await;
        let task = harness.create_task().await;
        let incarnation = harness.handle.store_incarnation().unwrap();

        // Register a closing run (`accepting = false`) so the next send hits Plan::Wait.
        let closing = {
            let mut state = runtime.runs.state();
            let run = runtime.register_run(&mut state, &task, Vec::new(), Vec::new());
            state.runs.get_mut(&run.run_id).unwrap().accepting = false;
            run.run_id
        };

        let handle = harness.handle.clone();
        let wait_task = task.clone();
        let wait_incarnation = incarnation.clone();
        let waiter = tokio::spawn(async move {
            handle
                .send_message_guarded(AgentSendMessageRequest {
                    session_id: wait_task,
                    text: "Waiting send".into(),
                    model: Some("glm-5-3".into()),
                    context_limit: Some(200_000),
                    vision_capable: false,
                    steer: false,
                    queue_id: None,
                    attachments: Vec::new(),
                    expected_settings: Some(SettingsPrecondition {
                        incarnation: wait_incarnation,
                        revision: 0,
                        permission_mode: AgentPermissionMode::Auto,
                    }),
                    action: Some(MessageAction::Send),
                })
                .await
                .unwrap()
        });

        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiter.is_finished());

        // Change permissions while the send is parked in Plan::Wait.
        harness
            .handle
            .update_task_settings(AgentUpdateTaskSettingsRequest {
                session_id: task.clone(),
                expected_incarnation: incarnation,
                base_revision: 0,
                operation_id: None,
                patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::ReadOnly),
            })
            .await
            .unwrap();

        // End the closing run; waiter must recheck TaskGate and reject.
        runtime.forget_run(&closing);
        let outcome = tokio::time::timeout(Duration::from_secs(5), waiter)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            outcome,
            AgentSendOutcome::Rejected {
                reason: SendRejectionReason::SettingsMismatch,
                current,
            } if current.revision == 1
                && current.settings.permission_mode == AgentPermissionMode::ReadOnly
        ));
        assert!(harness.faux.requests().is_empty());
    }

    #[tokio::test]
    async fn edit_queued_updates_chip_in_place_without_duplicating_or_wedging_hold() {
        let harness = Harness::new().await;
        let runtime = harness.runtime().await;
        let task = harness.create_task().await;

        // Register an active run and enqueue two chips.
        let run = runtime.register_run(
            &mut runtime.runs.state(),
            &task,
            vec![Outgoing::text("Turn 1")],
            Vec::new(),
        );
        let first_outcome = runtime
            .send_desktop_guarded(AgentSendMessageRequest {
                session_id: task.clone(),
                text: "Original chip 1".into(),
                model: Some("glm-5-3".into()),
                context_limit: Some(200_000),
                vision_capable: false,
                steer: false,
                queue_id: None,
                attachments: Vec::new(),
                expected_settings: None,
                action: Some(MessageAction::Enqueue),
            })
            .await
            .unwrap();
        let AgentSendOutcome::Admitted {
            disposition: SendDisposition::Queued,
            queue_id: Some(chip1_id),
            ..
        } = first_outcome
        else {
            panic!("expected queued chip 1");
        };
        let second_outcome = runtime
            .send_desktop_guarded(AgentSendMessageRequest {
                session_id: task.clone(),
                text: "Original chip 2".into(),
                model: Some("glm-5-3".into()),
                context_limit: Some(200_000),
                vision_capable: false,
                steer: false,
                queue_id: None,
                attachments: Vec::new(),
                expected_settings: None,
                action: Some(MessageAction::Enqueue),
            })
            .await
            .unwrap();
        let AgentSendOutcome::Admitted {
            queue_id: Some(chip2_id),
            ..
        } = second_outcome
        else {
            panic!("expected queued chip 2");
        };

        // Hold chip 1 for edit, then submit EditQueued while the run is active.
        harness
            .handle
            .begin_queued_message_edit(AgentQueueControlRequest {
                session_id: task.clone(),
                queue_id: chip1_id.clone(),
            })
            .await
            .unwrap();
        let edited = runtime
            .send_desktop_guarded(AgentSendMessageRequest {
                session_id: task.clone(),
                text: "Edited chip 1".into(),
                model: Some("glm-5-3".into()),
                context_limit: Some(200_000),
                vision_capable: false,
                steer: false,
                queue_id: Some(chip1_id.clone()),
                attachments: Vec::new(),
                expected_settings: None,
                action: Some(MessageAction::EditQueued {
                    queue_id: chip1_id.clone(),
                }),
            })
            .await
            .unwrap();
        assert!(matches!(
            edited,
            AgentSendOutcome::Admitted {
                disposition: SendDisposition::UpdatedQueued,
                queue_id: Some(ref id),
                ..
            } if id == &chip1_id
        ));

        // Exactly two chips remain in their original order, with edit hold released.
        let snapshot = runtime.runs.queue_snapshot(&task);
        let texts: Vec<_> = snapshot.items.iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, ["Edited chip 1", "Original chip 2"]);
        assert_eq!(runtime.runs.state().queues[&task].editing, None);

        // Now end the active run while editing chip 2; submitting EditQueued
        // when idle updates chip 2 in place and sends both chips ONCE without
        // duplicating chip 2.
        harness
            .handle
            .begin_queued_message_edit(AgentQueueControlRequest {
                session_id: task.clone(),
                queue_id: chip2_id.clone(),
            })
            .await
            .unwrap();
        runtime.forget_run(&run.run_id);
        harness.faux.push_text("Handled edited queue.");
        let idle_edit = runtime
            .send_desktop_guarded(AgentSendMessageRequest {
                session_id: task.clone(),
                text: "Edited chip 2".into(),
                model: Some("glm-5-3".into()),
                context_limit: Some(200_000),
                vision_capable: false,
                steer: false,
                queue_id: Some(chip2_id.clone()),
                attachments: Vec::new(),
                expected_settings: None,
                action: Some(MessageAction::EditQueued {
                    queue_id: chip2_id.clone(),
                }),
            })
            .await
            .unwrap();
        let AgentSendOutcome::Admitted {
            mut handle,
            disposition: SendDisposition::Started,
            ..
        } = idle_edit
        else {
            panic!("expected idle edit to start a run");
        };
        assert_eq!(finished(&mut handle).await, AgentRunTerminal::Completed);
        assert!(runtime.runs.queue_snapshot(&task).items.is_empty());
        let requests = harness.faux.requests();
        assert_eq!(requests.len(), 1);
        let sent_texts: Vec<_> = requests[0]
            .context
            .messages
            .iter()
            .filter_map(|message| match message {
                Message::User(user) => Some(pi_ai::content_text(&user.content)),
                _ => None,
            })
            .collect();
        assert_eq!(sent_texts, ["Edited chip 1", "Edited chip 2"]);
    }

    #[tokio::test]
    async fn queued_chips_are_held_when_permissions_widen_before_promotion() {
        use crate::agent::{AgentUpdateTaskSettingsRequest, TaskSettingsPatch};

        let harness = Harness::new().await;
        let runtime = harness.runtime().await;
        let task = harness.create_task().await;
        let incarnation = harness.handle.store_incarnation().unwrap();

        // Start in ReadOnly.
        harness
            .handle
            .update_task_settings(AgentUpdateTaskSettingsRequest {
                session_id: task.clone(),
                expected_incarnation: incarnation.clone(),
                base_revision: 0,
                operation_id: None,
                patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::ReadOnly),
            })
            .await
            .unwrap();

        // Register Turn 1 so the run is joinable, enqueue a chip while the
        // task is ReadOnly, widen permissions to FullAccess, then launch Turn 1.
        let first_request = AgentSendMessageRequest {
            session_id: task.clone(),
            text: "First turn under ReadOnly".into(),
            model: Some("glm-5-3".into()),
            context_limit: Some(200_000),
            vision_capable: false,
            steer: false,
            queue_id: None,
            attachments: Vec::new(),
            expected_settings: None,
            action: Some(MessageAction::Send),
        };
        let Plan::Start(run) = runtime
            .plan_desktop_send(
                &first_request,
                &Outgoing::text("First turn under ReadOnly"),
                Some(AgentPermissionMode::ReadOnly),
                None,
            )
            .unwrap()
        else {
            panic!("first turn must register a run");
        };

        // Enqueue a follow-up while the task is still ReadOnly.
        let queued = harness
            .handle
            .send_message_guarded(AgentSendMessageRequest {
                session_id: task.clone(),
                text: "Queued under ReadOnly".into(),
                model: Some("glm-5-3".into()),
                context_limit: Some(200_000),
                vision_capable: false,
                steer: false,
                queue_id: None,
                attachments: Vec::new(),
                expected_settings: None,
                action: Some(MessageAction::Enqueue),
            })
            .await
            .unwrap();
        assert!(matches!(
            queued,
            AgentSendOutcome::Admitted {
                disposition: SendDisposition::Queued,
                ..
            }
        ));

        // Widen permissions from ReadOnly -> FullAccess before Turn 1 settles.
        harness
            .handle
            .update_task_settings(AgentUpdateTaskSettingsRequest {
                session_id: task.clone(),
                expected_incarnation: incarnation,
                base_revision: 1,
                operation_id: None,
                patch: TaskSettingsPatch::permission_mode(AgentPermissionMode::FullAccess),
            })
            .await
            .unwrap();

        harness.faux.push_text("Turn 1 complete.");
        let mut handle = runtime.start_run(&first_request, run).await.unwrap();
        assert_eq!(finished(&mut handle).await, AgentRunTerminal::Completed);

        // Only Turn 1 ran; the queued chip stayed in the queue and warned.
        assert_eq!(harness.faux.requests().len(), 1);
        let remaining = runtime.runs.queue_snapshot(&task);
        assert_eq!(remaining.items.len(), 1);
        assert_eq!(remaining.items[0].text, "Queued under ReadOnly");
        let mut saw_warning = false;
        while let Ok(event) = handle.events.try_recv() {
            if let AgentRunEvent::SetupWarning(message) = event
                && message.contains("Queued messages were held")
            {
                saw_warning = true;
            }
        }
        assert!(saw_warning, "expected SetupWarning for held queued chips");
    }

    #[tokio::test]
    async fn manual_compaction_excludes_send_delete_unload_second_compact_and_reports_status() {
        let harness = Harness::new().await;
        let runtime = harness.runtime().await;
        let task = harness.create_task().await;
        let mut events = harness.handle.subscribe();

        // Acquire the manual compaction slot directly and verify every
        // exclusion predicate + runtime status broadcast.
        let guard = runtime.begin_manual_compaction(&task).unwrap();
        assert!(runtime.runs.is_busy(&task));
        assert!(runtime.runs.is_compacting(&task));
        assert!(
            !runtime.runs.is_running(&task),
            "manual compaction must not masquerade as an active chat run"
        );
        assert!(
            !runtime.runs.can_stage_messages(&task),
            "messages cannot stage behind manual compaction"
        );
        let status = runtime.desktop_status();
        assert!(status.active_runs.is_empty());
        assert_eq!(
            status.compacting_sessions,
            vec![AgentCompactingActivity {
                session_id: task.clone(),
                run_id: None,
            }]
        );
        let start_event = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            start_event,
            AgentServiceEvent::RuntimeStatus(ref s)
                if s.compacting_sessions == status.compacting_sessions
        ));

        // Second compaction, desktop send, delete, unload, and while_idle all fail cleanly.
        assert_eq!(
            harness.handle.compact_session(task.clone()).await,
            Err(super::super::ALREADY_COMPACTING_ERROR.to_string())
        );
        let send_err = harness
            .handle
            .send_message_guarded(AgentSendMessageRequest {
                session_id: task.clone(),
                text: "Send while compacting".into(),
                model: Some("glm-5-3".into()),
                context_limit: Some(200_000),
                vision_capable: false,
                steer: false,
                queue_id: None,
                attachments: Vec::new(),
                expected_settings: None,
                action: Some(MessageAction::Send),
            })
            .await
            .err()
            .expect("send during manual compaction must be refused");
        assert_eq!(send_err, super::super::tasks::COMPACTING_BUSY_ERROR);
        assert!(
            harness
                .handle
                .delete_session(task.clone())
                .await
                .unwrap_err()
                .contains("compaction")
        );
        assert!(
            runtime
                .unload_task(&task)
                .await
                .unwrap_err()
                .contains("compaction")
        );
        assert!(runtime.runs.while_idle(&task, || Ok(())).is_err());
        assert!(runtime.runs.while_all_idle(|| Ok(())).is_err());
        assert!(harness.faux.requests().is_empty());

        // Dropping the RAII guard releases exclusion and broadcasts cleared status.
        drop(guard);
        assert!(!runtime.runs.is_busy(&task));
        assert!(!runtime.runs.is_compacting(&task));
        assert!(runtime.desktop_status().compacting_sessions.is_empty());
        let end_event = tokio::time::timeout(Duration::from_secs(2), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            end_event,
            AgentServiceEvent::RuntimeStatus(ref s) if s.compacting_sessions.is_empty()
        ));
    }

    #[tokio::test]
    async fn stop_task_run_cancels_active_manual_compaction_and_auto_compaction_updates_status() {
        let harness = Harness::new().await;
        let runtime = harness.runtime().await;
        let task = harness.create_task().await;

        let guard = runtime.begin_manual_compaction(&task).unwrap();
        let stopped = guard.stopped().clone();
        let stop_runtime = Arc::clone(&runtime);
        let stop_task = task.clone();
        let stopper = tokio::spawn(async move {
            stop_runtime
                .stop_task_run(&stop_task, Duration::from_secs(2))
                .await;
        });
        eventually(|| stopped.is_cancelled()).await;
        drop(guard);
        stopper.await.unwrap();
        assert!(!runtime.runs.is_busy(&task));

        // Mid-run auto-compaction updates RuntimeStatus.compacting_sessions on
        // CompactionStart and clears it on failed CompactionEnd without
        // requiring a new AgentRunEvent variant.
        let run = runtime.register_run(
            &mut runtime.runs.state(),
            &task,
            vec![Outgoing::text("Auto compact test")],
            Vec::new(),
        );
        let run_id = run.run_id.clone();
        runtime.set_run_compacting(&run_id, true);
        assert!(runtime.runs.is_compacting(&task));
        assert_eq!(
            runtime.desktop_status().compacting_sessions,
            vec![AgentCompactingActivity {
                session_id: task.clone(),
                run_id: Some(run_id.clone()),
            }]
        );
        runtime.set_run_compacting(&run_id, false);
        assert!(!runtime.runs.is_compacting(&task));
        assert!(runtime.desktop_status().compacting_sessions.is_empty());
        runtime.forget_run(&run_id);
    }
}
