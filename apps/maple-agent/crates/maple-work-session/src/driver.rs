//! Every Work session uses the same Pi session lifecycle. Account and platform
//! code supply the manager, catalog, tool registrations and presentation.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::switch_compaction::{OfferedModel, switch_compaction_extension};
use crate::{AgentRunTerminal, AgentRunUsage};
use pi_agent_core::{AgentEvent, QueueMode};
use pi_ai::{ImageContent, Message, Model, StopReason, ThinkingLevel};
use pi_coding_agent::extensions::{CustomMessageDraft, Extension};
use pi_coding_agent::session::SessionManager;
use pi_coding_agent::settings::{RetrySettings, Settings};
use pi_coding_agent::{
    AgentSession, AgentSessionError, AgentSessionEvent, AgentSessionOptions, ModelRegistry,
    PromptOptions, PromptOutcome, SessionMessage,
};
use tokio_util::sync::CancellationToken;

/// The product name Pi's default system prompt names.
const APP_NAME: &str = "Maple";
/// Retries of a failed request: today's budget of about five minutes.
const RETRY: RetrySettings = RetrySettings {
    enabled: true,
    max_retries: 10,
    base_delay_ms: 1_000,
    max_agent_delay_ms: 30_000,
    // The provider sends nothing again itself; the session's retries do.
    provider: pi_coding_agent::settings::ProviderRetrySettings {
        timeout_ms: None,
        max_retries: None,
        max_retry_delay_ms: 60_000,
    },
};
/// How often Stop repeats its abort until the run's prompt returns.
const STOP_REPEAT_INTERVAL: Duration = Duration::from_millis(100);

/// Reopening the same model must preserve the stored thinking level.
/// A switch must be recorded as such, even when the task was unloaded.
pub enum Start {
    New,
    Restore,
    SwitchFrom(String),
}

/// The desktop index can answer whether a task started. A host without an
/// index recovers that fact and the previous model from the same projection.
pub fn start(manager: &SessionManager, started: Option<bool>, target: &Model) -> Start {
    if started == Some(false) {
        return Start::New;
    }
    let projection = manager.projection();
    if started.is_none() && projection.messages.is_empty() {
        return Start::New;
    }
    match projection.model {
        Some((_, id)) if id != target.id => Start::SwitchFrom(id),
        _ => Start::Restore,
    }
}

/// Initial policy for every task, including subagents. The caller installs
/// only the resources and tool capabilities its host can provide.
pub fn options(
    cwd: impl Into<PathBuf>,
    manager: SessionManager,
    models: ModelRegistry,
    initial: Model,
) -> AgentSessionOptions {
    models.register_models([initial.clone()]);
    let mut options = AgentSessionOptions::new(cwd, APP_NAME, manager, models);
    options.model = Some(initial);
    options.settings = Settings {
        retry: RETRY,
        // The transport times out a response that does not start or
        // stalls, with Maple's messages, so Pi's own timeout is off.
        http_idle_timeout_ms: Some(0),
        steering_mode: QueueMode::All,
        follow_up_mode: QueueMode::All,
        ..Settings::default()
    };
    options
}

/// The bound on a host's tool output must run after any tool rewrites.
pub async fn open(
    mut options: AgentSessionOptions,
    offered: Option<OfferedModel>,
    output_bound: Arc<dyn Extension>,
) -> Result<AgentSession, AgentSessionError> {
    if let Some(offered) = offered {
        options
            .extensions
            .push(switch_compaction_extension(offered));
    }
    options.extensions.push(output_bound);
    AgentSession::new(options).await
}

/// Preserve a recorded effort when refreshing metadata for the same model.
pub async fn select_model(
    session: &AgentSession,
    registry: &ModelRegistry,
    model: Model,
    level: Option<ThinkingLevel>,
) {
    registry.register_models([model.clone()]);
    session.set_model(model).await;
    if let Some(level) = level {
        session.set_thinking_level(level).await;
    }
}

pub enum Prompt<'a> {
    User {
        text: &'a str,
        images: Vec<ImageContent>,
    },
    Custom(CustomMessageDraft),
}

impl Prompt<'_> {
    async fn submit(self, session: &AgentSession) -> Result<PromptOutcome, AgentSessionError> {
        match self {
            Self::User { text, images } => {
                session
                    .prompt(
                        text,
                        PromptOptions {
                            images,
                            expand: false,
                            ..PromptOptions::default()
                        },
                    )
                    .await
            }
            Self::Custom(draft) => session.send_custom_message(draft).await,
        }
    }
}

/// Additional inputs received while the prompt is running. Only receipt
/// is cancellation safe. Delivery can load attachments and must finish.
pub trait Steering {
    type Message: Send;
    fn recv(&mut self) -> impl Future<Output = Option<Self::Message>> + Send;
    fn deliver(&mut self, message: Self::Message) -> impl Future<Output = ()> + Send;
}

/// A foreground prompt with no parallel input.
pub struct NoSteering;
impl Steering for NoSteering {
    type Message = std::convert::Infallible;
    async fn recv(&mut self) -> Option<Self::Message> {
        None
    }
    async fn deliver(&mut self, message: Self::Message) {
        match message {}
    }
}

/// One host-owned run. A run can contain several prompts, including
/// hidden inputs or queued desktop chips. All share one listener.
pub struct Run<'a> {
    session: &'a AgentSession,
    listener: u64,
    facts: Arc<Mutex<RunFacts>>,
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        self.session.unsubscribe(self.listener);
    }
}

impl<'a> Run<'a> {
    pub fn begin(
        session: &'a AgentSession,
        on_event: impl Fn(&AgentSessionEvent) + Send + Sync + 'static,
    ) -> Self {
        let facts = Arc::new(Mutex::new(RunFacts::default()));
        let observer = facts.clone();
        let listener = session.subscribe(move |event| {
            // Do not lock per token or hold the lock over host callbacks.
            if matches!(
                event,
                AgentSessionEvent::Agent(AgentEvent::MessageEnd { .. })
                    | AgentSessionEvent::RetryStart { .. }
            ) {
                observer
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .observe(event);
            }
            on_event(event);
        });
        Self {
            session,
            listener,
            facts,
        }
    }
    /// End the observation period after the last drive has settled.
    pub fn finish(self) -> RunFacts {
        *self.facts.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drive a user turn or a custom turn to quiescence, including retries and
    /// compaction. Only this future drains the inbox. A steer already being
    /// prepared finishes before the prompt can settle.
    pub async fn drive(
        &mut self,
        stopped: &CancellationToken,
        input: Prompt<'_>,
        mut inbox: impl Steering,
    ) -> Result<PromptOutcome, AgentSessionError> {
        let session = self.session;
        until_stopped(session, stopped, async {
            let prompt = input.submit(session);
            tokio::pin!(prompt);
            loop {
                tokio::select! {
                    result = &mut prompt => return result,
                    Some(message) = inbox.recv() => inbox.deliver(message).await,
                }
            }
        })
        .await
    }
}

/// Run one prompt. Stop aborts it, and keeps aborting until the prompt
/// returns: an abort that lands while Pi is still setting the run up would
/// otherwise be forgotten when the run starts.
pub async fn until_stopped<T>(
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

/// Facts belong to this run, independent of which entries Pi keeps in the
/// next model context. They never retain the transcript or error payload.
#[derive(Clone, Copy, Default)]
pub struct RunFacts {
    pub usage: AgentRunUsage,
    pub retried: bool,
    last_reply: Option<StopReason>,
}
impl RunFacts {
    /// A successful call to prompt can still end with a failed reply.
    /// Pi may remove such a reply before trying to compact. When there is
    /// nothing to compact, the previous turn's success must not win. A real
    /// retry or recovery supersedes the error on its next MessageEnd.
    pub fn terminal(&self, cancelled: bool, failed: bool) -> AgentRunTerminal {
        if cancelled {
            AgentRunTerminal::Cancelled
        } else if failed || self.last_reply == Some(StopReason::Error) {
            AgentRunTerminal::Failed
        } else {
            AgentRunTerminal::Completed
        }
    }

    fn observe(&mut self, event: &AgentSessionEvent) {
        match event {
            AgentSessionEvent::Agent(AgentEvent::MessageEnd {
                message: SessionMessage::Llm(Message::Assistant(reply)),
            }) => {
                self.last_reply = Some(reply.stop_reason);
                self.usage.input_tokens += reply.usage.input;
                self.usage.output_tokens += reply.usage.output;
                self.usage.total_tokens += reply.usage.total_tokens;
                self.usage.cached_read_tokens += reply.usage.cache_read;
                self.usage.cached_write_tokens += reply.usage.cache_write;
            }
            AgentSessionEvent::RetryStart { .. } => self.retried = true,
            _ => {}
        }
    }
}

/// Storage runs off the async executor; the session mutex serializes the retry
/// against any final external append.
pub async fn flush_session(session: &AgentSession) -> Result<(), String> {
    let session = session.clone();
    tokio::task::spawn_blocking(move || {
        session
            .flush()
            .map_err(|error| format!("Failed to save Agent history: {error}"))?;
        if session.has_unpersisted() {
            return Err("Agent history is still waiting to be saved".into());
        }
        Ok(())
    })
    .await
    .map_err(|error| format!("Failed to flush Agent history: {error}"))?
}
