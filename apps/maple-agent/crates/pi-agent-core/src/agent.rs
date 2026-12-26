use std::any::Any;
use std::collections::{BTreeSet, VecDeque};
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use futures_util::FutureExt;
use pi_ai::transcript::{current_system_message, current_system_prompt, initial_system_message};
use pi_ai::{
    AssistantContent, AssistantMessage, AssistantMessageAccumulator, Content, ImageContent,
    Message, Model, StopReason, StreamFn, StreamOptions, ThinkingLevel, UserMessage, now_ms,
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::agent_loop::{
    AgentEventSink, AgentLoopConfig, MessageQueues, run_agent_loop, run_agent_loop_continue,
};
use crate::hooks::{AgentHooks, NoHooks};
use crate::types::{
    AgentContext, AgentError, AgentEvent, AgentMessage, AgentTool, QueueMode, ToolExecutionMode,
    as_assistant,
};

/// Receives the agent's events. Listeners are awaited in subscription order, and a run
/// is not idle until they have handled its `AgentEnd`.
#[async_trait]
pub trait AgentListener<M: AgentMessage>: Send + Sync {
    async fn on_event(&self, event: &AgentEvent<M>, cancel: &CancellationToken);
}

struct FnListener<F>(F);

#[async_trait]
impl<M, F> AgentListener<M> for FnListener<F>
where
    M: AgentMessage,
    F: Fn(&AgentEvent<M>) + Send + Sync,
{
    async fn on_event(&self, event: &AgentEvent<M>, _cancel: &CancellationToken) {
        (self.0)(event)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ListenerId(u64);

type Listeners<M> = Vec<(ListenerId, Arc<dyn AgentListener<M>>)>;

/// How to build an [`Agent`].
pub struct AgentOptions<M: AgentMessage> {
    pub model: Model,
    pub thinking_level: ThinkingLevel,
    /// With `tools`, becomes the leading system message unless `messages` has one.
    pub system_prompt: String,
    pub tools: Vec<Arc<dyn AgentTool>>,
    pub messages: Vec<M>,
    pub stream_fn: Arc<dyn StreamFn>,
    pub hooks: Arc<dyn AgentHooks<M>>,
    pub tool_execution: ToolExecutionMode,
    pub steering_mode: QueueMode,
    pub follow_up_mode: QueueMode,
    pub stream_options: StreamOptions,
}

impl<M: AgentMessage> AgentOptions<M> {
    pub fn new(model: Model, stream_fn: Arc<dyn StreamFn>) -> Self {
        Self {
            model,
            thinking_level: ThinkingLevel::Off,
            system_prompt: String::new(),
            tools: Vec::new(),
            messages: Vec::new(),
            stream_fn,
            hooks: Arc::new(NoHooks),
            tool_execution: ToolExecutionMode::Parallel,
            steering_mode: QueueMode::OneAtATime,
            follow_up_mode: QueueMode::OneAtATime,
            stream_options: StreamOptions::default(),
        }
    }
}

struct PendingQueue<M> {
    messages: VecDeque<M>,
    mode: QueueMode,
}

impl<M: Clone> PendingQueue<M> {
    fn new(mode: QueueMode) -> Self {
        Self {
            messages: VecDeque::new(),
            mode,
        }
    }

    fn peek(&self) -> Vec<M> {
        match self.mode {
            QueueMode::All => self.messages.iter().cloned().collect(),
            QueueMode::OneAtATime => self.messages.front().cloned().into_iter().collect(),
        }
    }

    fn drain(&mut self) -> Vec<M> {
        match self.mode {
            QueueMode::All => self.messages.drain(..).collect(),
            QueueMode::OneAtATime => self.messages.pop_front().into_iter().collect(),
        }
    }
}

struct State<M: AgentMessage> {
    model: Model,
    thinking_level: ThinkingLevel,
    messages: Vec<M>,
    tools: Vec<Arc<dyn AgentTool>>,
    streaming_message: Option<AssistantMessageAccumulator>,
    pending_tool_calls: BTreeSet<String>,
    error_message: Option<String>,
    stream_fn: Arc<dyn StreamFn>,
    hooks: Arc<dyn AgentHooks<M>>,
    tool_execution: ToolExecutionMode,
    stream_options: StreamOptions,
}

struct Inner<M: AgentMessage> {
    state: Mutex<State<M>>,
    steering: Mutex<PendingQueue<M>>,
    follow_up: Mutex<PendingQueue<M>>,
    listeners: Mutex<Listeners<M>>,
    next_listener: AtomicU64,
    /// The active run's cancellation token.
    run: Mutex<Option<CancellationToken>>,
    /// True while a run is active.
    running: watch::Sender<bool>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A stateful agent. Clones share the same agent.
pub struct Agent<M: AgentMessage> {
    inner: Arc<Inner<M>>,
}

impl<M: AgentMessage> Clone for Agent<M> {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
        }
    }
}

enum RunKind<M> {
    Prompt(Vec<M>),
    Continue,
}

impl<M: AgentMessage> Agent<M> {
    pub fn new(options: AgentOptions<M>) -> Self {
        let mut messages = options.messages;
        if !messages.first().is_some_and(crate::types::is_system) {
            let declarations = options
                .tools
                .iter()
                .map(|tool| tool.declaration().clone())
                .collect();
            if let Some(system) = initial_system_message(&options.system_prompt, declarations) {
                messages.insert(0, M::from_message(Message::System(system)));
            }
        }
        let state = State {
            model: options.model,
            thinking_level: options.thinking_level,
            messages,
            tools: options.tools,
            streaming_message: None,
            pending_tool_calls: BTreeSet::new(),
            error_message: None,
            stream_fn: options.stream_fn,
            hooks: options.hooks,
            tool_execution: options.tool_execution,
            stream_options: options.stream_options,
        };
        Self {
            inner: Arc::new(Inner {
                state: Mutex::new(state),
                steering: Mutex::new(PendingQueue::new(options.steering_mode)),
                follow_up: Mutex::new(PendingQueue::new(options.follow_up_mode)),
                listeners: Mutex::new(Vec::new()),
                next_listener: AtomicU64::new(1),
                run: Mutex::new(None),
                running: watch::Sender::new(false),
            }),
        }
    }

    pub fn subscribe(&self, listener: Arc<dyn AgentListener<M>>) -> ListenerId {
        let id = ListenerId(self.inner.next_listener.fetch_add(1, Ordering::Relaxed));
        lock(&self.inner.listeners).push((id, listener));
        id
    }

    /// Subscribe a synchronous callback.
    pub fn subscribe_fn(
        &self,
        listener: impl Fn(&AgentEvent<M>) + Send + Sync + 'static,
    ) -> ListenerId {
        self.subscribe(Arc::new(FnListener(listener)))
    }

    pub fn unsubscribe(&self, id: ListenerId) {
        lock(&self.inner.listeners).retain(|(existing, _)| *existing != id);
    }

    // State

    pub fn model(&self) -> Model {
        lock(&self.inner.state).model.clone()
    }

    pub fn set_model(&self, model: Model) {
        lock(&self.inner.state).model = model;
    }

    pub fn thinking_level(&self) -> ThinkingLevel {
        lock(&self.inner.state).thinking_level
    }

    pub fn set_thinking_level(&self, level: ThinkingLevel) {
        lock(&self.inner.state).thinking_level = level;
    }

    pub fn messages(&self) -> Vec<M> {
        lock(&self.inner.state).messages.clone()
    }

    /// Replace the transcript, for example after compaction or switching branches.
    pub fn replace_messages(&self, messages: Vec<M>) {
        lock(&self.inner.state).messages = messages;
    }

    /// Append a message outside a run.
    pub fn append_message(&self, message: M) {
        lock(&self.inner.state).messages.push(message);
    }

    /// Run `read` against the transcript without copying it.
    pub fn with_messages<T>(&self, read: impl FnOnce(&[M]) -> T) -> T {
        read(&lock(&self.inner.state).messages)
    }

    pub fn tools(&self) -> Vec<Arc<dyn AgentTool>> {
        lock(&self.inner.state).tools.clone()
    }

    /// Set the executable tools. The next request declares the change to the model.
    pub fn set_tools(&self, tools: Vec<Arc<dyn AgentTool>>) {
        lock(&self.inner.state).tools = tools;
    }

    pub fn set_hooks(&self, hooks: Arc<dyn AgentHooks<M>>) {
        lock(&self.inner.state).hooks = hooks;
    }

    pub fn set_stream_fn(&self, stream_fn: Arc<dyn StreamFn>) {
        lock(&self.inner.state).stream_fn = stream_fn;
    }

    pub fn set_tool_execution(&self, mode: ToolExecutionMode) {
        lock(&self.inner.state).tool_execution = mode;
    }

    pub fn set_stream_options(&self, options: StreamOptions) {
        lock(&self.inner.state).stream_options = options;
    }

    /// The system prompt the transcript currently declares.
    pub fn system_prompt(&self) -> String {
        let state = lock(&self.inner.state);
        current_system_prompt(state.messages.iter().filter_map(AgentMessage::as_message))
    }

    /// The response being streamed, if any.
    pub fn streaming_message(&self) -> Option<AssistantMessage> {
        lock(&self.inner.state)
            .streaming_message
            .as_ref()
            .map(|accumulator| accumulator.message().clone())
    }

    pub fn pending_tool_calls(&self) -> BTreeSet<String> {
        lock(&self.inner.state).pending_tool_calls.clone()
    }

    /// The error of the last failed turn of the latest run.
    pub fn error_message(&self) -> Option<String> {
        lock(&self.inner.state).error_message.clone()
    }

    pub fn is_streaming(&self) -> bool {
        *self.inner.running.borrow()
    }

    // Queues

    /// Deliver `message` after the current turn's tool calls, before the next response.
    pub fn steer(&self, message: M) {
        lock(&self.inner.steering).messages.push_back(message);
    }

    /// Deliver `message` only once the agent would otherwise stop.
    pub fn follow_up(&self, message: M) {
        lock(&self.inner.follow_up).messages.push_back(message);
    }

    pub fn set_steering_mode(&self, mode: QueueMode) {
        lock(&self.inner.steering).mode = mode;
    }

    pub fn set_follow_up_mode(&self, mode: QueueMode) {
        lock(&self.inner.follow_up).mode = mode;
    }

    pub fn has_queued_messages(&self) -> bool {
        !lock(&self.inner.steering).messages.is_empty()
            || !lock(&self.inner.follow_up).messages.is_empty()
    }

    /// The messages the next turn would take, without taking them.
    pub fn peek_queued_messages(&self) -> Vec<M> {
        let steering = lock(&self.inner.steering).peek();
        if steering.is_empty() {
            lock(&self.inner.follow_up).peek()
        } else {
            steering
        }
    }

    /// Remove the queued steering messages and return them.
    pub fn clear_steering_queue(&self) -> Vec<M> {
        lock(&self.inner.steering).messages.drain(..).collect()
    }

    /// Remove the queued follow-ups and return them.
    pub fn clear_follow_up_queue(&self) -> Vec<M> {
        lock(&self.inner.follow_up).messages.drain(..).collect()
    }

    /// Remove every queued message and return the steering and follow-up queues.
    pub fn clear_queues(&self) -> (Vec<M>, Vec<M>) {
        (self.clear_steering_queue(), self.clear_follow_up_queue())
    }

    // Runs

    /// Start a run with a text prompt.
    pub async fn prompt_text(&self, text: impl Into<String>) -> Result<(), AgentError> {
        self.prompt_with_images(text, Vec::new()).await
    }

    /// Start a run with a text prompt and images, which follow the text in one user
    /// message.
    pub async fn prompt_with_images(
        &self,
        text: impl Into<String>,
        images: Vec<ImageContent>,
    ) -> Result<(), AgentError> {
        let mut content = vec![Content::text(text)];
        content.extend(images.into_iter().map(Content::Image));
        let message = UserMessage {
            content,
            timestamp: now_ms(),
        };
        self.prompt(vec![M::from_message(Message::User(message))])
            .await
    }

    /// Start a run with `messages`.
    pub async fn prompt(&self, messages: Vec<M>) -> Result<(), AgentError> {
        self.run(RunKind::Prompt(messages), false).await
    }

    /// Continue from the transcript. After an assistant message, queued steering or
    /// follow-ups start the run; otherwise the last message must be one the model answers.
    pub async fn continue_run(&self) -> Result<(), AgentError> {
        let (empty, last_is_assistant) = {
            let state = lock(&self.inner.state);
            let empty = state.messages.iter().all(crate::types::is_system);
            (
                empty,
                state
                    .messages
                    .last()
                    .is_some_and(|message| as_assistant(message).is_some()),
            )
        };
        if empty {
            return Err(AgentError::NoMessages);
        }
        if !last_is_assistant {
            return self.run(RunKind::Continue, false).await;
        }
        // Take the run before draining, so a refused continue leaves the queues alone.
        let (cancel, guard) = self.begin_run()?;
        let steering = lock(&self.inner.steering).drain();
        if !steering.is_empty() {
            return self
                .run_started(cancel, guard, RunKind::Prompt(steering), true)
                .await;
        }
        let follow_ups = lock(&self.inner.follow_up).drain();
        if !follow_ups.is_empty() {
            return self
                .run_started(cancel, guard, RunKind::Prompt(follow_ups), false)
                .await;
        }
        Err(AgentError::CannotContinueFromAssistant)
    }

    /// The active run's cancellation token, as Pi's `signal` is its abort signal; `None`
    /// while no run is active.
    pub fn signal(&self) -> Option<CancellationToken> {
        lock(&self.inner.run).clone()
    }

    /// Cancel the active run, if any.
    pub fn abort(&self) {
        if let Some(cancel) = lock(&self.inner.run).as_ref() {
            cancel.cancel();
        }
    }

    /// Wait until no run is active and its listeners have finished.
    pub async fn wait_for_idle(&self) {
        let mut running = self.inner.running.subscribe();
        let _ = running.wait_for(|running| !running).await;
    }

    /// Clear the transcript and queues, keeping the replayed system prompt and tools.
    pub fn reset(&self) -> Result<(), AgentError> {
        if lock(&self.inner.run).is_some() {
            return Err(AgentError::AlreadyRunning);
        }
        let mut state = lock(&self.inner.state);
        let baseline =
            current_system_message(state.messages.iter().filter_map(AgentMessage::as_message));
        state.messages = baseline
            .map(|system| M::from_message(Message::System(system)))
            .into_iter()
            .collect();
        state.error_message = None;
        state.streaming_message = None;
        state.pending_tool_calls.clear();
        drop(state);
        self.clear_queues();
        Ok(())
    }

    async fn run(&self, kind: RunKind<M>, skip_initial_steering: bool) -> Result<(), AgentError> {
        let (cancel, guard) = self.begin_run()?;
        self.run_started(cancel, guard, kind, skip_initial_steering)
            .await
    }

    /// Take the run slot, or fail when a run is active.
    fn begin_run(&self) -> Result<(CancellationToken, RunGuard<'_, M>), AgentError> {
        let mut run = lock(&self.inner.run);
        if run.is_some() {
            return Err(AgentError::AlreadyRunning);
        }
        let cancel = CancellationToken::new();
        *run = Some(cancel.clone());
        // Under the run lock, so a run that is ending cannot mark this one idle.
        self.inner.running.send_replace(true);
        Ok((
            cancel,
            RunGuard {
                inner: &self.inner,
                finished: false,
            },
        ))
    }

    async fn run_started(
        &self,
        cancel: CancellationToken,
        mut guard: RunGuard<'_, M>,
        kind: RunKind<M>,
        skip_initial_steering: bool,
    ) -> Result<(), AgentError> {
        let (context, config) = {
            let mut state = lock(&self.inner.state);
            state.streaming_message = None;
            state.error_message = None;
            let context = AgentContext::new(state.messages.clone(), state.tools.clone());
            let config = AgentLoopConfig {
                model: state.model.clone(),
                thinking_level: state.thinking_level,
                stream_fn: state.stream_fn.clone(),
                hooks: state.hooks.clone(),
                queues: Arc::new(AgentQueues {
                    inner: self.inner.clone(),
                    skip_initial_steering: AtomicBool::new(skip_initial_steering),
                }) as Arc<dyn MessageQueues<M>>,
                tool_execution: state.tool_execution,
                stream_options: state.stream_options.clone(),
            };
            (context, config)
        };
        let sink = AgentSink {
            inner: self.inner.clone(),
            cancel: cancel.clone(),
        };
        let run = async {
            match kind {
                RunKind::Prompt(messages) => {
                    run_agent_loop(messages, context, config, &sink, &cancel).await;
                    Ok(())
                }
                RunKind::Continue => run_agent_loop_continue(context, config, &sink, &cancel)
                    .await
                    .map(drop),
            }
        };
        match AssertUnwindSafe(run).catch_unwind().await {
            Ok(result) => {
                guard.finished = true;
                result
            }
            // The guard then cancels what the run left behind.
            Err(panic) => {
                self.end_failed_run(&sink, &cancel, panic_message(panic.as_ref()))
                    .await;
                Ok(())
            }
        }
    }

    /// End a run whose loop panicked as Pi ends one whose loop threw: with an empty
    /// reply carrying the error, and the events that close a turn and the run.
    async fn end_failed_run(&self, sink: &AgentSink<M>, cancel: &CancellationToken, error: String) {
        let stop_reason = if cancel.is_cancelled() {
            StopReason::Aborted
        } else {
            StopReason::Error
        };
        let mut reply = AssistantMessage::failed(&self.model(), stop_reason, error);
        reply.content = vec![AssistantContent::text("")];
        let message = M::from_message(Message::Assistant(reply));
        sink.emit(AgentEvent::MessageStart {
            message: message.clone(),
        })
        .await;
        sink.emit(AgentEvent::MessageEnd {
            message: message.clone(),
        })
        .await;
        sink.emit(AgentEvent::TurnEnd {
            message: message.clone(),
            tool_results: Vec::new(),
        })
        .await;
        sink.emit(AgentEvent::AgentEnd {
            messages: vec![message],
        })
        .await;
    }
}

/// A panic's message, as Pi reports a thrown error's.
fn panic_message(panic: &(dyn Any + Send)) -> String {
    if let Some(text) = panic.downcast_ref::<&str>() {
        text.to_string()
    } else if let Some(text) = panic.downcast_ref::<String>() {
        text.clone()
    } else {
        "The agent run panicked".to_string()
    }
}

/// Ends the run when it finishes, panics or its future is dropped.
struct RunGuard<'a, M: AgentMessage> {
    inner: &'a Inner<M>,
    finished: bool,
}

impl<M: AgentMessage> Drop for RunGuard<'_, M> {
    fn drop(&mut self) {
        {
            let mut state = lock(&self.inner.state);
            state.streaming_message = None;
            state.pending_tool_calls.clear();
        }
        let mut run = lock(&self.inner.run);
        if let Some(cancel) = run.take()
            && !self.finished
        {
            // A run that did not finish stops the provider and tool work it started.
            cancel.cancel();
        }
        // Under the run lock, so the next run's start is not overwritten.
        self.inner.running.send_replace(false);
    }
}

struct AgentQueues<M: AgentMessage> {
    inner: Arc<Inner<M>>,
    skip_initial_steering: AtomicBool,
}

#[async_trait]
impl<M: AgentMessage> MessageQueues<M> for AgentQueues<M> {
    async fn steering(&self) -> Vec<M> {
        if self.skip_initial_steering.swap(false, Ordering::Relaxed) {
            return Vec::new();
        }
        lock(&self.inner.steering).drain()
    }

    async fn follow_ups(&self) -> Vec<M> {
        lock(&self.inner.follow_up).drain()
    }
}

struct AgentSink<M: AgentMessage> {
    inner: Arc<Inner<M>>,
    cancel: CancellationToken,
}

#[async_trait]
impl<M: AgentMessage> AgentEventSink<M> for AgentSink<M> {
    async fn emit(&self, event: AgentEvent<M>) {
        {
            let mut state = lock(&self.inner.state);
            match &event {
                AgentEvent::MessageStart { message } => {
                    state.streaming_message = as_assistant(message)
                        .cloned()
                        .map(AssistantMessageAccumulator::new);
                }
                AgentEvent::MessageUpdate { event } => {
                    if let Some(accumulator) = state.streaming_message.as_mut() {
                        accumulator.apply(event);
                    }
                }
                AgentEvent::MessageEnd { message } => {
                    state.streaming_message = None;
                    state.messages.push(message.clone());
                }
                AgentEvent::ToolExecutionStart { tool_call_id, .. } => {
                    state.pending_tool_calls.insert(tool_call_id.clone());
                }
                AgentEvent::ToolExecutionEnd { tool_call_id, .. } => {
                    state.pending_tool_calls.remove(tool_call_id);
                }
                AgentEvent::TurnEnd { message, .. } => {
                    if let Some(error) =
                        as_assistant(message).and_then(|message| message.error_message.clone())
                    {
                        state.error_message = Some(error);
                    }
                }
                AgentEvent::AgentEnd { .. } => state.streaming_message = None,
                _ => {}
            }
        }
        let listeners: Vec<_> = lock(&self.inner.listeners)
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener.on_event(&event, &self.cancel).await;
        }
    }
}
