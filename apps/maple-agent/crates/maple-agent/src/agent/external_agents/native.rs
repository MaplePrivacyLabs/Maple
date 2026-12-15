//! Maple subagents: a Maple model session in the task's own process, with the
//! same tools, transcript row, result and records as a delegated CLI agent.
//!
//! Each subagent has one owner task that holds its session and takes turns
//! and Stops one at a time, so a second turn never overlaps the first and
//! the conversation carries from one turn to the next. The session's events
//! feed the activity that callers, the row and `agent_status` read without
//! waiting on the owner. Its session is saved as a hidden child of its task.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use pi_agent_core::{AgentEvent, AgentToolResult};
use pi_ai::{AssistantMessageEvent, Content, Message, Model, ThinkingLevel};
use pi_coding_agent::extensions::{CustomMessageDraft, ToolCall};
use pi_coding_agent::messages::SessionMessage;
use pi_coding_agent::{
    AgentSession, AgentSessionError, AgentSessionEvent, Delivery, PromptOptions, PromptOutcome,
};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::task::{JoinHandle, JoinSet};
use tokio_util::sync::CancellationToken;

use super::driver::TurnOutcome;
use super::machine::{SHUT_DOWN, busy_message};
use super::owner::{AgentInfo, Working, leave_turn_end};
use super::records::{AGENT_RECORD_ENTRY, AgentRecord};
use super::{
    ACTIVITY_KEY, AGENT_START_TOOL, AgentSendParams, AgentStartParams, BACKGROUND_RESULT_MESSAGE,
    CatalogEntry, ExternalAgentActivity, ExternalAgentCall, ExternalAgentRegistry, FileChangeEntry,
    LIVE_ROW_INTERVAL, MAX_ACTIVITY_METADATA_CHARS, MAX_ACTIVITY_TEXT_BYTES, MAX_ACTIVITY_TODOS,
    NOTICE_RESULT_KEY, NOTICE_ROW_KEY, OTHER_PROVIDER, SubagentContext, TURN_END_ENTRY, TodoEntry,
    activity_result_with_text, activity_row_item, background_guidance, bounded_activity_text,
    completion_guidance, external_run_id, first_line_label, latest_activity_label, lock,
    max_depth_reached, render_activity, tail_bounded, too_many_agents, unix_ms, unknown_agent,
};
use crate::agent::permissions::{Refusal, card_action};
use crate::agent::runs::{next_timeline_revision, until_stopped};
use crate::agent::runtime::{AgentRuntime, SubagentParent, SubagentSession, flush_session};
use crate::agent::store::TaskStore;
use crate::agent::timeline::{
    MAX_AGENT_SESSION_TITLE_CHARS, bounded_timeline_text, descriptive_tool_title,
    friendly_tool_label,
};
use crate::agent::tool_settings::ToolSwitch;
use crate::agent::tools::{ActiveToolsLock, set_tools_active};
use crate::agent::{
    AgentLiveRowIdentity, AgentSubagent, AgentSubagentPermission, AgentTimelineItem,
    ExternalAgentRef,
};

const START_CANCELLED: &str = "Maple subagent start cancelled.";

/// What `agent_send` hears when it gives a Maple subagent `answers`: it asks
/// its questions in its reply, so the next prompt answers them.
const NO_OPEN_QUESTION: &str =
    "This agent has no open question. Send instructions in prompt instead of answers.";

impl ExternalAgentRegistry {
    /// Resolve the parent session and root task resources (`TaskMcp` + unload
    /// token) for a depth-0 desktop task or depth-1+ Maple subagent caller.
    async fn resolve_subagent_parent(
        &self,
        runtime: &AgentRuntime,
        call: &ExternalAgentCall,
    ) -> Result<SubagentParent, String> {
        let root = runtime
            .subagent_parent(call.root_task_id())
            .await
            .ok_or("Parent task is closed")?;
        if call.subagent.depth == 0 {
            return Ok(root);
        }
        let native_parent = self
            .find_native_by_child_id(&call.session_id)
            .await
            .ok_or("Parent subagent is closed")?;
        if native_parent.is_stopping() || native_parent.info().cancel.is_cancelled() {
            return Err(START_CANCELLED.into());
        }
        Ok(SubagentParent {
            session: native_parent.session(),
            mcp: root.mcp,
            load: root.load,
        })
    }

    /// Start a Maple subagent and run its first turn. An active concurrency
    /// slot is reserved before the child session is built, so a refused start
    /// costs nothing and parallel starts cannot race past the cap.
    pub(super) async fn start_native(
        &self,
        call: ExternalAgentCall,
        params: AgentStartParams,
        entry: &'static CatalogEntry,
        prompt: String,
        cwd: PathBuf,
    ) -> Result<AgentToolResult, String> {
        if call.subagent.depth >= call.subagent.max_depth {
            return Err(max_depth_reached(call.subagent.max_depth));
        }
        let runtime = self.host.runtime.upgrade().ok_or("Agent runtime stopped")?;
        let limit = self.max_concurrent_agents();
        let working = self
            .admission
            .try_enter(call.root_task_id(), limit)
            .ok_or_else(|| too_many_agents(limit))?;
        // Reserve the agent ID in call order before `prepare` hits blocking
        // storage and session setup, so parallel starts stay numbered as the
        // model issued them.
        let agent_id = format!(
            "{}-{}",
            entry.id,
            self.next_agent.fetch_add(1, Ordering::Relaxed)
        );
        let parent = self.resolve_subagent_parent(&runtime, &call).await?;
        let permissions = SubagentApprovalTarget::for_depth(call.subagent.root_approval.clone());
        let child_context = call.subagent.child(agent_id.clone(), permissions.clone());
        let child_depth = child_context.depth;
        let child_lineage = child_context.lineage.clone();
        let (child, pending) = tokio::select! {
            biased;
            () = call.cancel_token.cancelled() => return Err(START_CANCELLED.into()),
            () = self.host.lifetime.cancelled() => return Err("Agent runtime stopped".into()),
            result = prepare(
                &runtime,
                &call,
                &params,
                &cwd,
                &parent,
                permissions.clone(),
                child_context,
            ) => result?,
        };
        let agent = {
            let _parent = runtime
                .lock_subagent_parent(call.root_task_id(), &parent.load)
                .await
                .ok_or("Parent task is closed")?;
            let mut sessions = self.sessions.lock().await;
            if call.cancel_token.is_cancelled() || self.host.lifetime.is_cancelled() {
                return Err(START_CANCELLED.into());
            }
            let parent_shared = parent_shared_if_running(&sessions, &call)?;
            let session = sessions.entry(call.session_id.clone()).or_default();
            let info = AgentInfo {
                entry,
                agent_id: agent_id.clone(),
                provider: entry.id.clone(),
                session_id: call.session_id.clone(),
                root_task_id: call.root_task_id().to_owned(),
                depth: child_depth,
                lineage: child_lineage,
                task: first_line_label(&prompt),
                cwd,
                started: Instant::now(),
                cancel: self.host.lifetime.child_token(),
                host: self.host.clone(),
            };
            let activity = ExternalAgentActivity {
                provider: info.provider.clone(),
                agent_id: info.agent_id.clone(),
                status: "idle".into(),
                ..Default::default()
            };
            let child_id = pending.id().to_owned();
            let shared = Shared::new(info, activity, child_id, parent_shared);
            let agent = Arc::new(NativeAgent::spawn(
                shared,
                child,
                Some(pending),
                permissions,
                false,
            ));
            session.native.insert(agent_id, Arc::clone(&agent));
            agent
        };
        let turn = NativeTurn {
            prompt,
            background: params.background,
            options: TurnOptions::default(),
        };
        agent.run_turn(&call, turn, working).await
    }

    /// Give a Maple subagent its next turn in the same session.
    pub(super) async fn send_native(
        &self,
        call: ExternalAgentCall,
        params: AgentSendParams,
        prompt: String,
    ) -> Result<AgentToolResult, String> {
        if !params.answers.is_empty() {
            return Err(NO_OPEN_QUESTION.to_string());
        }
        let agent = self
            .native_of(&call, &params.provider, &params.agent_id)
            .await?;
        // Refused before the catalog is asked, so instructions sent while it
        // works never run once it is done; the owner checks again for sends
        // that race each other.
        if agent.is_working() {
            return Err(busy_message(&agent.info().agent_id));
        }
        let limit = self.max_concurrent_agents();
        let working = self
            .admission
            .try_enter(call.root_task_id(), limit)
            .ok_or_else(|| too_many_agents(limit))?;
        let runtime = self.host.runtime.upgrade().ok_or("Agent runtime stopped")?;
        let model = params.model.as_deref();
        let effort = params.effort.as_deref();
        let options = tokio::select! {
            options = TurnOptions::resolve(&runtime, model, effort) => options?,
            () = call.cancel_token.cancelled() => return Err(START_CANCELLED.into()),
            () = self.host.lifetime.cancelled() => return Err("Agent runtime stopped".into()),
        };
        let turn = NativeTurn {
            prompt,
            background: params.background,
            options,
        };
        agent.run_turn(&call, turn, working).await
    }

    /// Reopen a child whose last owner ended with the task or runtime.
    pub(super) async fn native_of(
        &self,
        call: &ExternalAgentCall,
        provider: &str,
        agent_id: &str,
    ) -> Result<Arc<NativeAgent>, String> {
        let agent_id = agent_id.trim();
        let live = self
            .sessions
            .lock()
            .await
            .get(&call.session_id)
            .and_then(|session| session.native.get(agent_id))
            .cloned();
        match live {
            Some(agent) => Ok(agent),
            None => self.restore_native(call, provider, agent_id).await,
        }
    }

    async fn restore_native(
        &self,
        call: &ExternalAgentCall,
        provider: &str,
        agent_id: &str,
    ) -> Result<Arc<NativeAgent>, String> {
        let runtime = self.host.runtime.upgrade().ok_or("Agent runtime stopped")?;
        let parent = self.resolve_subagent_parent(&runtime, call).await?;
        let record = parent
            .session
            .with_session(super::records::latest)
            .into_iter()
            .find(|record| record.activity.agent_id == agent_id)
            .ok_or_else(|| unknown_agent(agent_id))?;
        if record.activity.provider != provider.trim() {
            return Err(OTHER_PROVIDER.into());
        }
        let entry = Self::require_provider(provider)?;
        let mut activity = super::records::after_restart(record.activity);
        let unavailable = || {
            format!(
                "Maple subagent {agent_id} has no available saved session. Start a new agent with {AGENT_START_TOOL} if the work is still needed."
            )
        };
        let child_id = activity.thread_id.take().ok_or_else(unavailable)?;
        let cwd = record
            .cwd
            .to_str()
            .ok_or("Invalid Maple subagent working folder")?;
        let cwd = Self::resolve_cwd(call, Some(cwd))?;
        let permissions = SubagentApprovalTarget::for_depth(call.subagent.root_approval.clone());
        let child_context = call
            .subagent
            .child(agent_id.to_owned(), permissions.clone());
        let child_depth = child_context.depth;
        let child_lineage = child_context.lineage.clone();
        let child = tokio::select! {
            result = runtime.subagent_session(
                call,
                &parent,
                &child_id,
                &cwd,
                None,
                permissions.clone(),
                child_context,
            ) => {
                result.map_err(|error| format!("{} ({error})", unavailable()))?
            },
            () = call.cancel_token.cancelled() => return Err(START_CANCELLED.into()),
            () = self.host.lifetime.cancelled() => return Err(SHUT_DOWN.into()),
        };
        let _parent = runtime
            .lock_subagent_parent(call.root_task_id(), &parent.load)
            .await
            .ok_or("Parent task is closed")?;
        let mut sessions = self.sessions.lock().await;
        if call.cancel_token.is_cancelled() || self.host.lifetime.is_cancelled() {
            return Err(START_CANCELLED.into());
        }
        let parent_shared = parent_shared_if_running(&sessions, call)?;
        let agents = &mut sessions.entry(call.session_id.clone()).or_default().native;
        let agent = agents.entry(agent_id.to_owned()).or_insert_with(|| {
            let info = AgentInfo {
                entry,
                agent_id: agent_id.to_owned(),
                provider: entry.id.clone(),
                session_id: call.session_id.clone(),
                root_task_id: call.root_task_id().to_owned(),
                depth: child_depth,
                lineage: child_lineage,
                task: record.task,
                cwd,
                started: Instant::now(),
                cancel: self.host.lifetime.child_token(),
                host: self.host.clone(),
            };
            let shared = Shared::new(info, activity, child_id, parent_shared);
            Arc::new(NativeAgent::spawn(shared, child, None, permissions, true))
        });
        Ok(Arc::clone(agent))
    }

    /// Bring a switch of Settings → Tools to every Maple subagent's session,
    /// from its next model request, as the loaded tasks get it. A tool the
    /// subagent was never given stays off.
    pub(crate) async fn set_subagent_tools(&self, switch: ToolSwitch, enabled: bool) {
        let sessions = self.sessions.lock().await;
        for agent in sessions
            .values()
            .flat_map(|session| session.native.values())
        {
            let _active_tools = agent.active_tools.hold();
            set_tools_active(&agent.child, &switch.tool_names(agent.shell), enabled);
        }
    }
}

/// A child created for a start that has yet to write its first parent record.
/// It can be dropped while the blocking create is returning or while the
/// session is being prepared, so cleanup belongs to its temporary owner.
struct PendingChild {
    store: Arc<TaskStore>,
    parent: String,
    id: Option<String>,
}

impl PendingChild {
    fn id(&self) -> &str {
        self.id
            .as_deref()
            .expect("the pending child still owns its task")
    }

    fn keep(mut self) {
        self.id.take();
    }

    fn cleanup(&mut self) -> Option<JoinHandle<()>> {
        let id = self.id.take()?;
        let store = Arc::clone(&self.store);
        let parent = self.parent.clone();
        Some(tokio::task::spawn_blocking(move || {
            let result = store.ensure_current().and_then(|()| {
                store
                    .store()
                    .discard_child_task(store.account(), &parent, &id)
            });
            if let Err(error) = result {
                log::warn!("Failed to retire a Maple subagent that did not start: {error}");
            }
        }))
    }
}

impl Drop for PendingChild {
    fn drop(&mut self) {
        self.cleanup();
    }
}

/// Build a new child on the parent's model and level unless the call names others.
#[allow(clippy::too_many_arguments)]
async fn prepare(
    runtime: &AgentRuntime,
    call: &ExternalAgentCall,
    params: &AgentStartParams,
    cwd: &Path,
    parent: &SubagentParent,
    permissions: SubagentApprovalTarget,
    child_context: SubagentContext,
) -> Result<(SubagentSession, PendingChild), String> {
    let options =
        TurnOptions::resolve(runtime, params.model.as_deref(), params.effort.as_deref()).await?;
    let current = parent.session.model().ok_or("Parent task has no model")?;
    let (model, level) = options.over(current, parent.session.thinking_level());
    let store = Arc::clone(&runtime.store);
    let parent_id = call.session_id.clone();
    let model_id = model.id.clone();
    let max_depth = call.subagent.max_depth;
    let pending = tokio::task::spawn_blocking(move || {
        store.ensure_current().map_err(|error| error.to_string())?;
        let id = uuid::Uuid::new_v4().to_string();
        store
            .store()
            .create_child_task_with_max_depth(
                store.account(),
                &parent_id,
                &id,
                &model_id,
                max_depth,
                pi_ai::now_ms(),
            )
            .map_err(|error| format!("Failed to create Maple subagent task: {error}"))?;
        Ok::<_, String>(PendingChild {
            store,
            parent: parent_id,
            id: Some(id),
        })
    })
    .await
    .map_err(|error| format!("Maple subagent task worker did not complete: {error}"))??;
    let child = runtime
        .subagent_session(
            call,
            parent,
            pending.id(),
            cwd,
            Some((model, level)),
            permissions,
            child_context,
        )
        .await?;
    Ok((child, pending))
}

/// A non-blank optional argument, as `cwd` takes one.
fn given(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn parse_effort(effort: &str) -> Result<ThinkingLevel, String> {
    ThinkingLevel::parse(effort).ok_or_else(|| {
        let levels = ThinkingLevel::ALL.map(ThinkingLevel::as_str).join(", ");
        format!("Unknown Maple thinking level '{effort}'. Use one of: {levels}.")
    })
}

/// The model and thinking level a call asks for, checked before any turn
/// starts.
#[derive(Default)]
struct TurnOptions {
    /// A Maple catalog model, with the level its catalog entry recommends.
    model: Option<(Model, ThinkingLevel)>,
    effort: Option<ThinkingLevel>,
}

impl TurnOptions {
    async fn resolve(
        runtime: &AgentRuntime,
        model: Option<&str>,
        effort: Option<&str>,
    ) -> Result<Self, String> {
        let effort = given(effort).map(parse_effort).transpose()?;
        let model = match given(model) {
            Some(id) => Some(runtime.subagent_model(id).await?),
            None => None,
        };
        Ok(Self { model, effort })
    }

    /// What these options choose over `model` at `level`: a named model
    /// starts at its recommended level, and `effort` overrides either,
    /// clamped to what the chosen model supports.
    fn over(self, model: Model, level: ThinkingLevel) -> (Model, ThinkingLevel) {
        let (model, level) = self.model.unwrap_or((model, level));
        let level = model.clamp_thinking_level(self.effort.unwrap_or(level));
        (model, level)
    }

    /// Move the child to what these options choose, from this turn on.
    async fn apply(self, child: &AgentSession) {
        let Some(current) = child.model() else {
            return;
        };
        let named = self.model.is_some();
        let (model, level) = self.over(current, child.thinking_level());
        if named {
            child.set_model(model).await;
        }
        child.set_thinking_level(level).await;
    }
}

/// One turn a caller gives the subagent.
struct NativeTurn {
    prompt: String,
    background: bool,
    options: TurnOptions,
}

/// Activity preview paired with the turn's original, un-truncated response
/// text so model-facing tool results and background notices spill from the
/// full response even when the persisted transcript preview is capped.
pub(super) type TurnSnapshot = (ExternalAgentActivity, Arc<String>);

/// What a caller asks of the subagent's owner.
enum Command {
    Turn {
        turn: Box<NativeTurn>,
        row_id: Option<String>,
        /// The calling tool's cancellation: a turn a stopped caller asked
        /// for never starts.
        caller: CancellationToken,
        working: Working,
        reply: oneshot::Sender<Result<Started, String>>,
    },
    /// Stop the turn in progress, or only turn `turn`, and answer with the
    /// activity it ended with, or the activity as it stands without one.
    Stop {
        turn: Option<u32>,
        reply: oneshot::Sender<TurnSnapshot>,
    },
    /// Deliver a finished nested background subagent's result to this parent
    /// subagent (queued if mid-turn, or starting a background follow-up turn
    /// immediately if idle).
    DeliverBackgroundResult {
        custom_type: &'static str,
        text: String,
        working: Working,
    },
}

/// A turn that started: its number, its activity as it started, and for a
/// blocking caller, the activity it ends with. Each caller hears its own
/// turn's activity, never a later turn's.
struct Started {
    number: u32,
    activity: ExternalAgentActivity,
    ended: Option<oneshot::Receiver<TurnSnapshot>>,
}

/// A handle on a Maple subagent and its owner task.
pub(super) struct NativeAgent {
    shared: Arc<Shared>,
    inbox: mpsc::UnboundedSender<Command>,
    owner: Mutex<Option<JoinHandle<()>>>,
    /// Set once the owner task is gone, with its turn and its hold on the
    /// session, so nothing more reaches the history.
    drained: Arc<AtomicBool>,
    /// The session, for Settings → Tools to reach between turns.
    child: AgentSession,
    /// Its shell tool's name.
    shell: &'static str,
    active_tools: ActiveToolsLock,
}

impl NativeAgent {
    fn spawn(
        shared: Shared,
        child: SubagentSession,
        pending: Option<PendingChild>,
        permissions: SubagentApprovalTarget,
        reconcile_on_start: bool,
    ) -> Self {
        let shared = Arc::new(shared);
        // Each child session gets a fresh target, bound only when its owner starts.
        permissions
            .owner
            .set(Arc::downgrade(&shared))
            .expect("a child has one owner");
        let (inbox, commands) = mpsc::unbounded_channel();
        let SubagentSession {
            session: child,
            shell,
            active_tools,
        } = child;
        let owner = Owner {
            shared: Arc::clone(&shared),
            child: child.clone(),
            shell,
            active_tools: active_tools.clone(),
            inbox: commands,
            pending,
            reconcile_on_start,
            turn: None,
            pending_results: VecDeque::new(),
            reports: JoinSet::new(),
        };
        let drained = Arc::new(AtomicBool::new(false));
        let owner = OwnerTask {
            run: Box::pin(owner.run()),
            _drained: MarkDrained(Arc::clone(&drained)),
        };
        Self {
            shared,
            inbox,
            owner: Mutex::new(Some(tokio::spawn(owner))),
            drained,
            child,
            shell,
            active_tools,
        }
    }

    pub(super) fn info(&self) -> &AgentInfo {
        &self.shared.info
    }

    pub(super) fn child_id(&self) -> &str {
        &self.shared.child_id
    }

    pub(super) fn session(&self) -> AgentSession {
        self.child.clone()
    }

    pub(super) fn deliver_background_result(
        &self,
        custom_type: &'static str,
        text: String,
        working: Working,
    ) -> Result<(), String> {
        self.inbox
            .send(Command::DeliverBackgroundResult {
                custom_type,
                text,
                working,
            })
            .map_err(|_| SHUT_DOWN.to_string())
    }

    /// The tools its session declares now.
    #[cfg(all(test, unix))]
    pub(super) fn active_tools(&self) -> Vec<String> {
        self.child.active_tools()
    }

    /// Its session, and the lock taken around changes to its tools.
    #[cfg(all(test, unix))]
    pub(super) fn session_tools(&self) -> (AgentSession, ActiveToolsLock) {
        (self.child.clone(), self.active_tools.clone())
    }

    pub(super) fn activity_with_full_text(&self) -> TurnSnapshot {
        self.shared.activity_with_full_text()
    }

    fn is_working(&self) -> bool {
        lock(&self.shared.view).running.is_some()
    }

    pub(super) fn is_stopping(&self) -> bool {
        self.shared.is_stopping()
    }

    /// Hold a stop fence on this subagent and immediately cancel any active
    /// turn token so it cannot resume LLM/tool/spawn work or wake on late
    /// child reports while its subtree stops.
    pub(super) fn begin_stop(&self) -> StopGuard {
        self.shared.begin_stop()
    }

    /// The subagent's line above the composer, while a turn runs.
    pub(super) fn subagent_row(&self) -> Option<AgentSubagent> {
        let (local_background, activity, model) = {
            let view = lock(&self.shared.view);
            let background = view.running?;
            (
                background,
                view.activity_label(),
                view.activity.model.clone(),
            )
        };
        let background = self.shared.is_detached_from_root(local_background);
        Some(AgentSubagent {
            id: self.info().subagent_card_id(),
            task: self.info().task.clone(),
            background,
            elapsed_ms: self.shared.elapsed_ms(),
            activity,
            external: Some(ExternalAgentRef {
                provider: self.info().provider.clone(),
                agent_id: self.info().subagent_card_agent_id(),
                model,
            }),
        })
    }

    /// The row of the turn in progress, as it stands.
    pub(super) fn live_row(&self) -> Option<AgentTimelineItem> {
        let mut item = {
            let mut view = lock(&self.shared.view);
            view.running?;
            view.sync_activity_text();
            self.shared.row(&view, None)
        };
        self.info().decorate_live_item(&mut item);
        Some(item)
    }

    pub(super) fn last_row_revision(&self) -> u64 {
        lock(&self.shared.view).revision
    }

    /// Run one turn in the subagent's session: wait for its end, or, in the
    /// background, return at once and let the model hear of it when it
    /// ends.
    async fn run_turn(
        &self,
        call: &ExternalAgentCall,
        turn: NativeTurn,
        working: Working,
    ) -> Result<AgentToolResult, String> {
        if let Some(runtime) = self.info().host.runtime.upgrade() {
            runtime.host.cancel_integrity_check();
        }
        let (reply, started) = oneshot::channel();
        self.inbox
            .send(Command::Turn {
                turn: Box::new(turn),
                row_id: call.row_id.clone(),
                caller: call.cancel_token.clone(),
                working,
                reply,
            })
            .map_err(|_| SHUT_DOWN.to_string())?;
        let started = started
            .await
            .unwrap_or_else(|_| Err(SHUT_DOWN.to_string()))?;
        // A background turn has nobody waiting on its end.
        let Some(mut ended) = started.ended else {
            return Ok(AgentToolResult::text(render_activity(
                &started.activity,
                &background_guidance(),
            )));
        };
        // A cancelled call stops its turn. It still waits on `ended`, so the
        // turn's end comes back here rather than to the model as a notice.
        let snapshot = tokio::select! {
            biased;
            () = call.cancel_token.cancelled() => {
                self.stop(Some(started.number)).await;
                ended.await
            }
            snapshot = &mut ended => snapshot,
        };
        let (activity, full_text) = snapshot.unwrap_or_else(|_| self.activity_with_full_text());
        Ok(activity_result_with_text(
            &activity,
            &full_text,
            &completion_guidance(&activity),
        ))
    }

    /// Stop the turn in progress, or only turn `turn`, and wait until it
    /// ended. The session stays for the next turn. Returns the activity and
    /// full response text the turn ended with, or the state as it stands
    /// without one.
    pub(super) async fn stop_with_full_text(&self, turn: Option<u32>) -> TurnSnapshot {
        let (reply, stopped) = oneshot::channel();
        if self.inbox.send(Command::Stop { turn, reply }).is_err() {
            return self.activity_with_full_text();
        }
        stopped
            .await
            .unwrap_or_else(|_| self.activity_with_full_text())
    }

    /// Stop the turn in progress, or only turn `turn`, and wait until it
    /// ended. The session stays for the next turn. Returns the activity the
    /// turn ended with, or the activity as it stands without one.
    pub(super) async fn stop(&self, turn: Option<u32>) -> ExternalAgentActivity {
        self.stop_with_full_text(turn).await.0
    }

    pub(super) async fn flush(&self) -> Result<(), String> {
        flush_session(&self.child).await
    }

    /// Whether its owner is gone, after its task or the runtime ended it,
    /// so it takes no more turns and adds nothing more to its history.
    pub(super) fn has_drained(&self) -> bool {
        self.drained.load(Ordering::Acquire)
    }

    /// The owner task, for a caller that bounds how long it waits for it.
    pub(super) fn take_owner(&self) -> Option<JoinHandle<()>> {
        lock(&self.owner).take()
    }
}

/// The permission hook is installed before the child has an owner. Once the
/// owner is attached, the hook reads the current turn's row from it. For
/// depth >= 2 children, `root_row` points at the depth-1 ancestor so approval
/// cards still anchor to a visible row in the desktop transcript.
#[derive(Clone, Default)]
pub(in crate::agent) struct SubagentApprovalTarget {
    owner: Arc<OnceLock<Weak<Shared>>>,
    root_row: Option<Arc<OnceLock<Weak<Shared>>>>,
}

/// Clears a subagent's pending-permission indicator (and its visible depth-1
/// anchor row for depth >= 2) once the approval card is answered or cancelled.
pub(in crate::agent) struct PendingSubagentApproval {
    entries: Vec<(Weak<Shared>, u64)>,
}

impl Drop for PendingSubagentApproval {
    fn drop(&mut self) {
        for (weak, entry_id) in &self.entries {
            let Some(shared) = weak.upgrade() else {
                continue;
            };
            let changed = {
                let mut view = lock(&shared.view);
                let before = view.pending_permissions.len();
                view.pending_permissions.retain(|(id, _)| *id != *entry_id);
                if view.pending_permissions.len() == before {
                    false
                } else {
                    view.activity.pending_permission = view
                        .pending_permissions
                        .last()
                        .map(|(_, label)| label.clone());
                    view.running.is_some()
                }
            };
            if changed {
                shared.publish(None, false);
            }
        }
    }
}

impl SubagentApprovalTarget {
    fn for_depth(root_approval: Option<SubagentApprovalTarget>) -> Self {
        Self {
            owner: Arc::new(OnceLock::new()),
            root_row: root_approval.map(|root| root.root_row.unwrap_or(root.owner)),
        }
    }

    pub(in crate::agent) fn target(&self) -> Option<AgentSubagentPermission> {
        let shared = self.owner.get()?.upgrade()?;
        let model = {
            let view = lock(&shared.view);
            view.running?;
            view.activity.model.clone()
        };
        let anchor = match &self.root_row {
            Some(root) => root.get()?.upgrade()?,
            None => Arc::clone(&shared),
        };
        let (row, row_id) = {
            let view = lock(&anchor.view);
            if self.root_row.is_none() {
                view.running?;
            } else if view.row_id.is_empty() || view.activity.turns == 0 {
                return None;
            }
            (
                anchor.live_identity(view.activity.turns),
                view.row_id.clone(),
            )
        };
        let label = model.as_deref().unwrap_or(&shared.info.entry.name);
        Some(AgentSubagentPermission {
            row,
            persisted: anchor.info.persisted_row(&row_id),
            name: format!("{label} ({})", shared.info.lineage_path()),
        })
    }

    /// Show on the subagent's live row and composer card (and the depth-1
    /// anchor row for depth >= 2) that it is waiting for the user to approve
    /// `action`, until the returned guard drops.
    pub(in crate::agent) fn wait_for_approval(
        &self,
        action: &str,
    ) -> Option<PendingSubagentApproval> {
        let shared = self.owner.get()?.upgrade()?;
        let label = format!("approve {action}");
        let mut entries = Vec::with_capacity(2);
        let push_pending = |target: &Arc<Shared>, label: &str| -> Option<(Weak<Shared>, u64)> {
            let id = {
                let mut view = lock(&target.view);
                view.running?;
                view.next_permission_id = view.next_permission_id.wrapping_add(1);
                let id = view.next_permission_id;
                view.pending_permissions.push((id, label.to_string()));
                view.activity.pending_permission = Some(label.to_string());
                id
            };
            target.publish(None, false);
            Some((Arc::downgrade(target), id))
        };
        entries.push(push_pending(&shared, &label)?);
        if let Some(root) = self
            .root_row
            .as_ref()
            .and_then(|root| root.get())
            .and_then(Weak::upgrade)
            && let Some(entry) = push_pending(&root, &label)
        {
            entries.push(entry);
        }
        Some(PendingSubagentApproval { entries })
    }

    pub(in crate::agent) fn record_refusal(&self, call: &ToolCall, refusal: &Refusal) {
        let Some(shared) = self.owner.get().and_then(Weak::upgrade) else {
            return;
        };
        let action = card_action(&call.tool_name, &call.input);
        let Some(refusal) = refusal.for_activity(action) else {
            return;
        };
        {
            let mut view = lock(&shared.view);
            view.activity.record_refusal(refusal);
            // Pi announced the call before checking permission. A blocked
            // command belongs only in the list of actions that did not run.
            view.activity
                .commands
                .retain(|command| command.id != call.tool_call_id);
            view.active_tools
                .retain(|tool| tool.id != call.tool_call_id);
            view.tool_args.remove(&call.tool_call_id);
        }
        shared.publish(None, false);
    }
}

/// Keeps a parent subagent from spawning new children or waking on late
/// background reports while a stop traverses its subtree.
pub(super) struct StopGuard {
    shared: Arc<Shared>,
}

impl Drop for StopGuard {
    fn drop(&mut self) {
        self.shared.stop_depth.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Verify the calling parent subagent (`depth >= 1`) is still open and not
/// stopping/cancelled, and return a weak handle to its `Shared` state for
/// tracking whether nested children are detached from the root desktop run.
fn parent_shared_if_running(
    sessions: &HashMap<String, super::SessionAgents>,
    call: &ExternalAgentCall,
) -> Result<Option<Weak<Shared>>, String> {
    if call.subagent.depth == 0 {
        return Ok(None);
    }
    let Some(parent) = sessions
        .values()
        .flat_map(|session| session.native.values())
        .find(|agent| agent.child_id() == call.session_id)
    else {
        return Err(START_CANCELLED.into());
    };
    if parent.is_stopping() || parent.info().cancel.is_cancelled() {
        return Err(START_CANCELLED.into());
    }
    Ok(Some(Arc::downgrade(&parent.shared)))
}

/// What the owner, the session's events and callers share: who the subagent
/// is, and what it is doing.
struct Shared {
    info: Arc<AgentInfo>,
    child_id: String,
    parent: Option<Weak<Shared>>,
    stop_depth: AtomicUsize,
    active_turn_stop: Mutex<Option<CancellationToken>>,
    view: Mutex<NativeView>,
}

struct RunningTool {
    id: String,
    running: String,
    finished: String,
}

struct NativeView {
    activity: ExternalAgentActivity,
    /// Full, un-truncated text of the latest turn's response. `activity.text`
    /// keeps a 512 KiB preview for transcript persistence; tool results and
    /// background notices spill from `full_text`.
    full_text: String,
    /// True while streamed deltas past `MAX_ACTIVITY_TEXT_BYTES` have not yet
    /// been re-bounded into `activity.text` (deferred until repaint/read to
    /// avoid O(N^2) middle-truncation on every token).
    activity_text_dirty: bool,
    /// The row of the latest turn: the tool call that started it.
    row_id: String,
    /// Whether a turn runs, and whether in the background.
    running: Option<bool>,
    /// True once the current turn has received model or tool activity.
    turn_active: bool,
    revision: u64,
    last_update: Option<Instant>,
    last_emitted_activity: Option<String>,
    streaming_text: bool,
    reply_error: Option<String>,
    tool_args: HashMap<String, Value>,
    active_tools: Vec<RunningTool>,
    last_tool_label: Option<String>,
    pending_permissions: Vec<(u64, String)>,
    next_permission_id: u64,
}

impl Shared {
    fn new(
        info: AgentInfo,
        activity: ExternalAgentActivity,
        child_id: String,
        parent: Option<Weak<Shared>>,
    ) -> Self {
        let full_text = activity.text.clone();
        Self {
            info: Arc::new(info),
            child_id,
            parent,
            stop_depth: AtomicUsize::new(0),
            active_turn_stop: Mutex::new(None),
            view: Mutex::new(NativeView {
                activity,
                full_text,
                activity_text_dirty: false,
                row_id: String::new(),
                running: None,
                turn_active: false,
                revision: 0,
                last_update: None,
                last_emitted_activity: None,
                streaming_text: false,
                reply_error: None,
                tool_args: HashMap::new(),
                active_tools: Vec::new(),
                last_tool_label: None,
                pending_permissions: Vec::new(),
                next_permission_id: 0,
            }),
        }
    }

    /// Whether this subagent's turn is detached from the top-level desktop run
    /// (either started with `background: true`, or running under a background
    /// ancestor) so depth-0 finishing does not evict it from the `Subagents`
    /// card.
    fn is_detached_from_root(&self, local_background: bool) -> bool {
        if local_background {
            return true;
        }
        let Some(parent) = self.parent.as_ref().and_then(Weak::upgrade) else {
            return false;
        };
        let parent_bg = lock(&parent.view).running.unwrap_or(true);
        parent.is_detached_from_root(parent_bg)
    }

    fn is_stopping(&self) -> bool {
        self.stop_depth.load(Ordering::Acquire) > 0
    }

    fn begin_stop(self: &Arc<Self>) -> StopGuard {
        let active = lock(&self.active_turn_stop);
        self.stop_depth.fetch_add(1, Ordering::AcqRel);
        if let Some(stop) = active.as_ref() {
            stop.cancel();
        }
        drop(active);
        StopGuard {
            shared: Arc::clone(self),
        }
    }

    fn current_row_id(&self) -> Option<String> {
        let row_id = lock(&self.view).row_id.clone();
        (!row_id.is_empty()).then_some(row_id)
    }

    fn activity(&self) -> ExternalAgentActivity {
        let mut view = lock(&self.view);
        view.sync_activity_text();
        view.activity.clone()
    }

    fn activity_with_full_text(&self) -> TurnSnapshot {
        let mut view = lock(&self.view);
        view.sync_activity_text();
        (view.activity.clone(), Arc::new(view.full_text.clone()))
    }

    fn elapsed_ms(&self) -> u64 {
        self.info
            .started
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    /// The activity a new turn starts with, before anything of it shows.
    fn next_activity(&self) -> ExternalAgentActivity {
        let mut activity = self.activity();
        activity.begin_turn();
        activity.elapsed_ms = self.elapsed_ms();
        activity
    }

    /// Start a new turn on `row_id` with `activity`, from
    /// [`Self::next_activity`]. Returns its number.
    fn begin(
        &self,
        row_id: Option<String>,
        background: bool,
        activity: ExternalAgentActivity,
    ) -> u32 {
        let mut view = lock(&self.view);
        view.activity = activity;
        view.full_text.clear();
        view.activity_text_dirty = false;
        let number = view.activity.turns;
        view.row_id =
            row_id.unwrap_or_else(|| format!("external-{}-turn-{number}", self.info.agent_id));
        view.running = Some(background);
        view.turn_active = false;
        view.last_emitted_activity = None;
        view.streaming_text = false;
        view.reply_error = None;
        view.tool_args.clear();
        view.active_tools.clear();
        view.last_tool_label = None;
        view.pending_permissions.clear();
        view.activity.pending_permission = None;
        number
    }

    /// End the activity of the turn in progress: how it ended, the
    /// activity, the full response text, and the row it belongs to.
    fn finish(&self, ended: Ended) -> (TurnOutcome, ExternalAgentActivity, Arc<String>, String) {
        let mut view = lock(&self.view);
        view.sync_activity_text();
        view.running = None;
        view.turn_active = false;
        view.active_tools.clear();
        view.pending_permissions.clear();
        view.activity.pending_permission = None;
        let reply_error = view.reply_error.take();
        let (outcome, error) = match ended {
            Ended::Stopped => (TurnOutcome::Cancelled, None),
            Ended::SaveFailed(error) => (TurnOutcome::Failed, Some(error)),
            Ended::Ran(result) => {
                let error = result.err().map(|error| error.to_string()).or(reply_error);
                let outcome = if error.is_some() {
                    TurnOutcome::Failed
                } else {
                    TurnOutcome::Completed
                };
                (outcome, error)
            }
        };
        let activity = &mut view.activity;
        activity.status = outcome.status().into();
        activity.error = error.map(|error| tail_bounded(&error, MAX_ACTIVITY_METADATA_CHARS));
        for command in &mut activity.commands {
            if command.status == "running" {
                command.status = "failed".into();
            }
        }
        activity.elapsed_ms = self.elapsed_ms();
        (
            outcome,
            activity.clone(),
            Arc::new(view.full_text.clone()),
            view.row_id.clone(),
        )
    }

    fn on_event(&self, event: &AgentSessionEvent) {
        let AgentSessionEvent::Agent(event) = event else {
            return;
        };
        let change = lock(&self.view).apply(event);
        match change {
            RowChange::Unchanged => {}
            RowChange::ActivityOnly => self.publish_activity(),
            RowChange::Changed => self.publish(None, false),
            RowChange::Streamed => self.publish(None, true),
        }
    }

    fn publish_activity(&self) {
        let label = lock(&self.view).take_activity_update();
        if let Some(label) = label {
            self.info.emit_subagent_activity(label);
        }
    }

    fn live_identity(&self, turn: u32) -> AgentLiveRowIdentity {
        AgentLiveRowIdentity {
            run_id: external_run_id(&self.info.agent_id),
            occurrence: u64::from(turn),
        }
    }

    fn row(&self, view: &NativeView, result_text: Option<&str>) -> AgentTimelineItem {
        let mut item = activity_row_item(&view.row_id, &view.activity, unix_ms());
        item.revision = view.revision;
        item.live = Some(self.live_identity(view.activity.turns));
        if let Some(text) = result_text {
            item.output = Some(json!({
                "text": text,
                "structuredContent": { ACTIVITY_KEY: view.activity },
                "content": [],
            }));
        }
        item
    }

    /// Repaint the turn's row. Streamed text is throttled; other changes
    /// are not.
    fn publish(&self, result_text: Option<&str>, streamed: bool) {
        let (item, label) = {
            let mut view = lock(&self.view);
            let now = Instant::now();
            if streamed
                && view
                    .last_update
                    .is_some_and(|last| now - last < LIVE_ROW_INTERVAL)
            {
                return;
            }
            view.last_update = Some(now);
            view.revision = next_timeline_revision();
            view.sync_activity_text();
            view.activity.elapsed_ms = self.elapsed_ms();
            let item = self.row(&view, result_text);
            let label = (!streamed).then(|| view.take_activity_update()).flatten();
            (item, label)
        };
        self.info.emit_item(item);
        if let Some(label) = label {
            self.info.emit_subagent_activity(label);
        }
    }
}

/// How a turn's prompt ended.
pub(super) enum Ended {
    SaveFailed(String),
    Ran(Result<PromptOutcome, AgentSessionError>),
    /// Stop, or the end of the subagent, aborted it or kept it from starting.
    Stopped,
}

/// Run a turn's prompt to its end, aborting it from when `stop` fires until
/// it settles, as the task's own runs are stopped: an abort that lands while
/// Pi still prepares the run would otherwise be forgotten when it starts. A
/// blocking turn's `caller` stopping fires `stop` too. A turn stopped before
/// its prompt began never starts it.
pub(super) async fn run_prompt(
    child: AgentSession,
    prompt: String,
    stop: CancellationToken,
    caller: Option<CancellationToken>,
) -> Ended {
    // A background turn has no caller to stop it: one that never fires.
    let caller = caller.unwrap_or_default();
    if caller.is_cancelled() {
        stop.cancel();
    }
    if stop.is_cancelled() {
        return Ended::Stopped;
    }
    let options = PromptOptions {
        expand: false,
        ..Default::default()
    };
    let prompting = until_stopped(&child, &stop, child.prompt(&prompt, options));
    tokio::pin!(prompting);
    tokio::select! {
        biased;
        result = &mut prompting => Ended::Ran(result),
        () = caller.cancelled() => {
            stop.cancel();
            Ended::Ran(prompting.await)
        }
    }
}

type Prompting = Pin<Box<dyn Future<Output = Ended> + Send>>;

/// The owner's task. Its fields drop in order, so the subagent is marked
/// drained only once the owner, its turn and its session are gone, whether
/// the owner returned or was aborted.
struct OwnerTask {
    run: Pin<Box<dyn Future<Output = ()> + Send>>,
    _drained: MarkDrained,
}

impl Future for OwnerTask {
    type Output = ();

    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        self.run.as_mut().poll(cx)
    }
}

struct MarkDrained(Arc<AtomicBool>);

impl Drop for MarkDrained {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// The task that owns one subagent's session and runs its turns.
struct Owner {
    shared: Arc<Shared>,
    child: AgentSession,
    shell: &'static str,
    active_tools: ActiveToolsLock,
    inbox: mpsc::UnboundedReceiver<Command>,
    pending: Option<PendingChild>,
    reconcile_on_start: bool,
    turn: Option<Turn>,
    /// Background results from nested children that arrived while this parent
    /// subagent was mid-turn; drained as a background follow-up turn once the
    /// active turn finishes.
    pending_results: VecDeque<(&'static str, String)>,
    /// Reports of turns nobody waited on, on their way to the model. Each
    /// keeps its turn counted as working until it is delivered, and goes
    /// with the subagent.
    reports: JoinSet<()>,
}

/// The turn in progress.
struct Turn {
    number: u32,
    prompting: Prompting,
    /// Stops the prompt; the subagent's end fires it too.
    stop: CancellationToken,
    /// The blocking caller, told when the turn ends. With none, or once it
    /// went away, the model hears of the end through a notice instead.
    caller: Option<oneshot::Sender<TurnSnapshot>>,
    /// Who waits for Stop to end the turn.
    stops: Vec<oneshot::Sender<TurnSnapshot>>,
    /// Counts the subagent as working for maintenance until the turn's end
    /// is recorded and, when nobody waited on it, delivered.
    working: Working,
}

impl Owner {
    async fn run(mut self) {
        let shared = Arc::clone(&self.shared);
        let listener = self.child.subscribe(move |event| shared.on_event(event));
        let cancel = self.shared.info.cancel.clone();
        if self.reconcile_on_start
            && !cancel.is_cancelled()
            && let Some(runtime) = self.shared.info.host.runtime.upgrade()
        {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                () = runtime
                    .external_agents
                    .reconcile_hidden(&self.child, &self.shared.child_id) => {}
            }
        }
        loop {
            // Commands before the prompt: a Stop that came while the turn was
            // being set up fires its token before the prompt is first
            // polled, so the prompt never starts.
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                command = self.inbox.recv() => match command {
                    Some(command) => self.command(command).await,
                    None => break,
                },
                ended = prompting(&mut self.turn) => self.end_turn(ended).await,
                Some(_) = self.reports.join_next(), if !self.reports.is_empty() => {}
            }
        }
        // The subagent ends with its task or the runtime. Its end stops the
        // turn in progress, which only a blocking caller hears of, and the
        // reports on their way, which write nothing more.
        if let Some(turn) = self.turn.as_mut() {
            let _ = turn.prompting.as_mut().await;
            self.end_turn(Ended::Stopped).await;
        }
        self.flush_pending_results_as_hidden().await;
        while self.reports.join_next().await.is_some() {}
        self.child.unsubscribe(listener);
        self.child.shutdown().await;
        self.discard_pending_child().await;
    }

    async fn discard_pending_child(&mut self) {
        let Some(mut pending) = self.pending.take() else {
            return;
        };
        if let Some(cleanup) = pending.cleanup() {
            let _ = cleanup.await;
        }
        let info = &self.shared.info;
        if let Some(runtime) = info.host.runtime.upgrade()
            && let Some(session) = runtime
                .external_agents
                .sessions
                .lock()
                .await
                .get_mut(&info.session_id)
        {
            session.native.remove(&info.agent_id);
        }
    }

    async fn command(&mut self, command: Command) {
        match command {
            Command::Turn {
                turn,
                row_id,
                caller,
                working,
                reply,
            } => {
                let started = self.begin_turn(*turn, row_id, &caller, working).await;
                if started.is_err() && self.pending.is_some() {
                    // The owner retires an unaccepted child even when the
                    // tool future that started it has already gone away.
                    self.shared.info.cancel.cancel();
                    self.discard_pending_child().await;
                }
                let _ = reply.send(started);
            }
            Command::Stop { turn, reply } => match self.turn.as_mut() {
                Some(current) if turn.is_none_or(|number| number == current.number) => {
                    current.stop.cancel();
                    current.stops.push(reply);
                }
                _ => {
                    // Only drain report tasks for nested subagents (their
                    // `report()` is a non-blocking channel send to the parent
                    // subagent). Top-level reports call `deliver_hidden`, which
                    // can wait on the caller's own desktop run and deadlock.
                    if !self.shared.info.is_top_level_child() {
                        while self.reports.join_next().await.is_some() {}
                    }
                    let _ = reply.send(self.shared.activity_with_full_text());
                }
            },
            Command::DeliverBackgroundResult {
                custom_type,
                text,
                working,
            } => {
                if self.shared.info.cancel.is_cancelled() || self.shared.is_stopping() {
                    self.pending_results.push_back((custom_type, text));
                    self.flush_pending_results_as_hidden().await;
                } else if self.turn.is_some() {
                    self.pending_results.push_back((custom_type, text));
                } else {
                    let _ = self
                        .start_background_followup(vec![(custom_type, text)], working)
                        .await;
                }
            }
        }
    }

    /// Leave any queued nested-child results in this subagent's session without
    /// waking it (used when stopping or shutting down), and flush them to the
    /// hidden store so they survive restarts.
    async fn flush_pending_results_as_hidden(&mut self) {
        if self.pending_results.is_empty() {
            return;
        }
        let context = self.child.extension_context();
        while let Some((custom_type, text)) = self.pending_results.pop_front() {
            context.send_message(
                CustomMessageDraft {
                    custom_type: custom_type.to_string(),
                    content: vec![Content::text(text)],
                    display: false,
                    details: None,
                },
                Delivery::Append,
            );
        }
        let _ = flush_session(&self.child).await;
    }

    /// Wake an idle parent subagent in a background turn to process one or more
    /// completed nested background subagent results, reusing its existing row ID
    /// so follow-ups do not emit titleless orphan rows in the desktop timeline.
    /// Returns `true` if the follow-up turn started.
    async fn start_background_followup(
        &mut self,
        results: Vec<(&'static str, String)>,
        working: Working,
    ) -> bool {
        if results.is_empty() {
            return false;
        }
        if self.shared.info.cancel.is_cancelled() || self.shared.is_stopping() {
            self.pending_results.extend(results);
            self.flush_pending_results_as_hidden().await;
            return false;
        }
        let combined = results
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        let caller = self.shared.info.cancel.child_token();
        let row_id = self.shared.current_row_id();
        let turn = NativeTurn {
            prompt: combined,
            background: true,
            options: TurnOptions::default(),
        };
        if self
            .begin_turn(turn, row_id, &caller, working)
            .await
            .is_err()
        {
            self.pending_results.extend(results);
            self.flush_pending_results_as_hidden().await;
            return false;
        }
        true
    }

    async fn begin_turn(
        &mut self,
        turn: NativeTurn,
        row_id: Option<String>,
        caller: &CancellationToken,
        working: Working,
    ) -> Result<Started, String> {
        let info = Arc::clone(&self.shared.info);
        // As a CLI agent does: one turn at a time, and a send during one is
        // refused rather than queued.
        if self.turn.is_some() {
            return Err(busy_message(&info.agent_id));
        }
        if caller.is_cancelled() || self.shared.is_stopping() {
            return Err(START_CANCELLED.to_string());
        }
        // Settings → Tools as it is now, in case it changed while the
        // session was being built.
        if let Some(runtime) = info.host.runtime.upgrade() {
            runtime
                .apply_tool_switches(&self.child, self.shell, &self.active_tools)
                .await;
        }
        turn.options.apply(&self.child).await;
        let model_label = match (self.child.model(), info.host.runtime.upgrade()) {
            (Some(model), Some(runtime)) => tokio::select! {
                biased;
                () = caller.cancelled() => return Err(START_CANCELLED.to_string()),
                () = info.cancel.cancelled() => return Err(START_CANCELLED.to_string()),
                label = runtime.cached_model_label(&model.id) => Some(label),
            },
            (Some(model), None) => Some(model.id),
            (None, _) => None,
        };
        // Recorded before the turn shows or its caller hears it started, so a
        // restart from here on finds it working. Setting the turn up can wait
        // on the task's lock: a turn whose caller stopped meanwhile, or whose
        // subagent ended, is neither recorded nor started, and nothing of it
        // shows.
        let mut activity = self.shared.next_activity();
        activity.model = model_label.clone();
        activity.effort = self
            .child
            .model()
            .filter(|model| model.thinking_levels().len() > 1)
            .map(|_| self.child.thinking_level().as_str().to_string());
        if !record_start(&self.shared, &activity, caller).await {
            return Err(START_CANCELLED.into());
        }
        if let Some(pending) = self.pending.take() {
            pending.keep();
        }
        let number = self.shared.begin(row_id, turn.background, activity.clone());
        let card_background = self.shared.is_detached_from_root(turn.background);
        log::info!("Maple subagent {} turn starts", info.agent_id);
        info.emit_subagent_started(card_background, model_label);
        self.shared.publish(None, false);
        let stop = info.cancel.child_token();
        {
            let mut active = lock(&self.shared.active_turn_stop);
            if caller.is_cancelled() || self.shared.is_stopping() {
                stop.cancel();
            }
            *active = Some(stop.clone());
        }
        // A blocking turn stops with its caller; a background turn, once
        // accepted, works on without it.
        let blocking_caller = (!turn.background).then(|| caller.clone());
        let prompting = Box::pin(run_prompt(
            self.child.clone(),
            turn.prompt,
            stop.clone(),
            blocking_caller,
        ));
        let (caller, ended) = if turn.background {
            (None, None)
        } else {
            let (caller, ended) = oneshot::channel();
            (Some(caller), Some(ended))
        };
        self.turn = Some(Turn {
            number,
            prompting,
            stop,
            caller,
            stops: Vec::new(),
            working,
        });
        Ok(Started {
            number,
            activity,
            ended,
        })
    }

    /// End the turn: its record, its last row, and the word to whoever
    /// stopped it and to its caller or, with none left waiting, to the
    /// model, as a CLI agent's turn does. A subagent ending with its task or
    /// the runtime writes and reports nothing more: its last record reads as
    /// cut short.
    async fn end_turn(&mut self, ended: Ended) {
        let Some(turn) = self.turn.take() else {
            return;
        };
        lock(&self.shared.active_turn_stop).take();
        let Turn {
            stop,
            caller,
            stops,
            working,
            ..
        } = turn;
        let info = Arc::clone(&self.shared.info);
        // Stop, or the subagent's end, fired the token: however the prompt
        // returned, the turn was stopped.
        let stopped_by_token = stop.is_cancelled();
        let ended = if stopped_by_token {
            Ended::Stopped
        } else {
            ended
        };
        let ended = match flush_session(&self.child).await {
            Ok(()) => ended,
            Err(error) => Ended::SaveFailed(error),
        };
        let (outcome, activity, full_text, row_id) = self.shared.finish(ended);
        log::info!(
            "Maple subagent {} turn ended: {}",
            info.agent_id,
            outcome.status()
        );
        let result_text = render_activity(&activity, &completion_guidance(&activity));
        let caller = caller.filter(|caller| !caller.is_closed());
        let waited_on = caller.is_some();
        let will_followup = !info.cancel.is_cancelled()
            && !self.shared.is_stopping()
            && !stopped_by_token
            && stops.is_empty()
            && outcome == TurnOutcome::Completed
            && !self.pending_results.is_empty();
        let writes = async {
            record(&self.shared, &activity).await;
            if waited_on || will_followup {
                keep_row(&info, &activity, &row_id, &result_text).await;
            }
        };
        tokio::select! {
            biased;
            () = info.cancel.cancelled() => {}
            () = writes => {}
        }
        self.shared.publish(Some(&result_text), false);
        info.emit_subagent_finished();
        let heard = caller.is_some_and(|caller| {
            caller
                .send((activity.clone(), Arc::clone(&full_text)))
                .is_ok()
        });
        let stopping = self.shared.is_stopping() || stopped_by_token || !stops.is_empty();
        let drain_nested_reports = !info.is_top_level_child() && !stops.is_empty();
        if info.cancel.is_cancelled() || stopping {
            self.flush_pending_results_as_hidden().await;
            if !heard && !info.cancel.is_cancelled() {
                if drain_nested_reports {
                    tokio::select! {
                        biased;
                        () = info.cancel.cancelled() => {}
                        () = report_inner(&info, activity.clone(), Arc::clone(&full_text), row_id, outcome, working, true) => {}
                    }
                } else {
                    let report_info = Arc::clone(&info);
                    let report_activity = activity.clone();
                    let report_text = Arc::clone(&full_text);
                    self.reports.spawn(async move {
                        tokio::select! {
                            biased;
                            () = report_info.cancel.cancelled() => {}
                            () = report_inner(&report_info, report_activity, report_text, row_id, outcome, working, true) => {}
                        }
                    });
                }
            }
            if drain_nested_reports {
                while self.reports.join_next().await.is_some() {}
            }
            for stop in stops {
                let _ = stop.send((activity.clone(), Arc::clone(&full_text)));
            }
            return;
        }
        let mut fallback_working = Some(working);
        if will_followup {
            let queued = self.pending_results.drain(..).collect::<Vec<_>>();
            if let Some(working) = fallback_working.take()
                && self.start_background_followup(queued, working).await
            {
                return;
            }
            if !heard && !info.cancel.is_cancelled() {
                fallback_working = info
                    .host
                    .runtime
                    .upgrade()
                    .map(|runtime| runtime.external_agents.admission.enter(&info.root_task_id));
            }
        } else if outcome != TurnOutcome::Completed {
            self.flush_pending_results_as_hidden().await;
        }
        if heard {
            return;
        }
        if let Some(working) = fallback_working {
            let suppress_wakeup = self.shared.is_stopping();
            let report_info = Arc::clone(&info);
            let report_activity = activity.clone();
            let report_text = Arc::clone(&full_text);
            self.reports.spawn(async move {
                tokio::select! {
                    biased;
                    () = report_info.cancel.cancelled() => {}
                    () = report_inner(&report_info, report_activity, report_text, row_id, outcome, working, suppress_wakeup) => {}
                }
            });
        }
    }
}

/// The turn in progress's prompt, or never without one.
async fn prompting(turn: &mut Option<Turn>) -> Ended {
    match turn {
        Some(turn) => turn.prompting.as_mut().await,
        None => std::future::pending().await,
    }
}

/// Write into the subagent's parent task (or parent subagent session) while the
/// subagent lives and the root task is loaded, under the lock an unload takes
/// to mark the task: a write lands before the task starts closing or not at
/// all, and a subagent never opens its task again.
async fn write_parent<T>(info: &AgentInfo, write: impl FnOnce(&AgentSession) -> T) -> Option<T> {
    let runtime = info.host.runtime.upgrade()?;
    runtime
        .write_subagent_parent(&info.root_task_id, &info.session_id, |parent| {
            (!info.cancel.is_cancelled()).then(|| write(parent))
        })
        .await
}

/// Leave the subagent's record in its task, as a CLI agent's: a restart
/// reads it.
async fn record(shared: &Shared, activity: &ExternalAgentActivity) {
    let Some(data) = record_entry(shared, activity) else {
        return;
    };
    write_parent(&shared.info, |parent| {
        parent
            .extension_context()
            .append_entry(AGENT_RECORD_ENTRY, Some(data));
    })
    .await;
}

/// Admit the turn only if its record could be added to the loaded parent.
async fn record_start(
    shared: &Shared,
    activity: &ExternalAgentActivity,
    caller: &CancellationToken,
) -> bool {
    let Some(data) = record_entry(shared, activity) else {
        return false;
    };
    write_parent(&shared.info, |parent| {
        if caller.is_cancelled() {
            return false;
        }
        parent
            .extension_context()
            .append_entry(AGENT_RECORD_ENTRY, Some(data));
        true
    })
    .await
    .unwrap_or(false)
}

fn record_entry(shared: &Shared, activity: &ExternalAgentActivity) -> Option<Value> {
    // The thread field in a saved record identifies the child. Visible
    // activity carries only the agent ID the caller uses.
    let mut activity = activity.clone();
    activity.thread_id = Some(shared.child_id.clone());
    let record = AgentRecord {
        task: shared.info.task.clone(),
        cwd: shared.info.cwd.clone(),
        activity,
    };
    serde_json::to_value(&record).ok()
}

/// Keep a blocking turn's last row in the task's session: the task may have
/// been stopped while the caller waited, and its tool result then never
/// comes.
async fn keep_row(
    info: &AgentInfo,
    activity: &ExternalAgentActivity,
    row_id: &str,
    result_text: &str,
) {
    let data = json!({
        ACTIVITY_KEY: activity,
        NOTICE_ROW_KEY: row_id,
        NOTICE_RESULT_KEY: result_text,
    });
    write_parent(info, |parent| {
        parent
            .extension_context()
            .append_entry(TURN_END_ENTRY, Some(data));
    })
    .await;
}

/// Tell the model that a turn nobody waited on ended, with the result entry,
/// notice and hidden message a CLI agent's report leaves. A stopped turn
/// leaves its result for the next user prompt instead of waking an idle task.
#[cfg(all(test, unix))]
pub(super) async fn report(
    info: &AgentInfo,
    activity: ExternalAgentActivity,
    full_text: Arc<String>,
    row_id: String,
    outcome: TurnOutcome,
    working: Working,
) {
    report_inner(info, activity, full_text, row_id, outcome, working, false).await;
}

async fn report_inner(
    info: &AgentInfo,
    activity: ExternalAgentActivity,
    full_text: Arc<String>,
    row_id: String,
    outcome: TurnOutcome,
    working: Working,
    suppress_wakeup: bool,
) {
    let Some(runtime) = info.host.runtime.upgrade() else {
        return;
    };
    let output_dir = runtime.spill_output_dir(&info.session_id);
    let quiet = outcome == TurnOutcome::Cancelled || suppress_wakeup;
    let left = write_parent(info, |parent| {
        let context = parent.extension_context();
        let for_model = leave_turn_end(
            info,
            &context,
            activity,
            &full_text,
            row_id,
            outcome,
            output_dir.as_deref().map_err(String::as_str),
        );
        if quiet {
            info.append_hidden_message(&context, BACKGROUND_RESULT_MESSAGE, for_model);
            None
        } else {
            Some(for_model)
        }
    })
    .await
    .flatten();
    let Some(for_model) = left else {
        return;
    };
    if !info.is_top_level_child() {
        let delivered = match runtime
            .external_agents
            .find_native_by_child_id(&info.session_id)
            .await
        {
            Some(parent) => parent.deliver_background_result(
                BACKGROUND_RESULT_MESSAGE,
                for_model.clone(),
                working,
            ),
            None => Err("Parent subagent is not open".to_string()),
        };
        if let Err(error) = delivered {
            log::warn!(
                "Nested Maple subagent {} could not reach its parent subagent: {error}",
                info.agent_id
            );
            write_parent(info, |parent| {
                info.append_hidden_message(
                    &parent.extension_context(),
                    BACKGROUND_RESULT_MESSAGE,
                    for_model,
                );
            })
            .await;
        }
        return;
    }
    let _working = working;
    let delivered = runtime
        .deliver_hidden(
            &info.session_id,
            BACKGROUND_RESULT_MESSAGE,
            for_model.clone(),
        )
        .await;
    let Err(error) = delivered else {
        return;
    };
    log::warn!(
        "Maple subagent {} could not reach its task: {error}",
        info.agent_id
    );
    // A task that cannot take a run now reads the result with its next
    // prompt, unless it is closing.
    write_parent(info, |parent| {
        info.leave_for_next_prompt(
            &parent.extension_context(),
            BACKGROUND_RESULT_MESSAGE,
            for_model,
        );
    })
    .await;
}

/// How an event of the subagent's session changes its row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowChange {
    Unchanged,
    /// Only the subagent card's activity label changed, not the transcript row.
    ActivityOnly,
    /// Repaint the row now.
    Changed,
    /// Streamed text: repaint at most every [`LIVE_ROW_INTERVAL`].
    Streamed,
}

impl NativeView {
    fn sync_activity_text(&mut self) {
        if self.activity_text_dirty {
            self.activity.text = bounded_activity_text(&self.full_text);
            self.activity_text_dirty = false;
        }
    }

    fn activity_label(&self) -> Option<String> {
        if let Some(pending) = &self.activity.pending_permission {
            return Some(format!("Waiting for you to {pending}"));
        }
        if self.activity.status == "waiting" {
            return Some("Asked a question".to_string());
        }
        if let Some(command) = self
            .activity
            .commands
            .iter()
            .rev()
            .find(|command| command.status == "running")
        {
            return Some(format!("Running: {}", command.command));
        }
        if let Some(tool) = self.active_tools.last() {
            return Some(tool.running.clone());
        }
        if let Some(label) = &self.last_tool_label {
            return Some(label.clone());
        }
        latest_activity_label(&self.activity)
            .or_else(|| self.turn_active.then(|| "Working".to_string()))
    }

    fn take_activity_update(&mut self) -> Option<String> {
        self.running?;
        let label = self.activity_label().or_else(|| {
            self.last_emitted_activity
                .as_ref()
                .map(|_| "Working".to_string())
        })?;
        if self.last_emitted_activity.as_deref() == Some(label.as_str()) {
            return None;
        }
        self.last_emitted_activity = Some(label.clone());
        Some(label)
    }

    fn mark_turn_active(&mut self) -> RowChange {
        if self.turn_active {
            RowChange::Unchanged
        } else {
            self.turn_active = true;
            RowChange::ActivityOnly
        }
    }

    fn apply(&mut self, event: &AgentEvent<SessionMessage>) -> RowChange {
        if self.running.is_none() {
            return RowChange::Unchanged;
        }
        match event {
            AgentEvent::MessageStart {
                message: SessionMessage::Llm(Message::Assistant(_)),
            } => {
                self.streaming_text = false;
                self.mark_turn_active()
            }
            AgentEvent::MessageUpdate {
                event:
                    AssistantMessageEvent::ThinkingStart { .. }
                    | AssistantMessageEvent::ToolCallStart { .. },
            } => self.mark_turn_active(),
            AgentEvent::MessageUpdate {
                event: AssistantMessageEvent::TextDelta { delta, .. },
            } => {
                self.turn_active = true;
                let first_delta = !self.streaming_text;
                if first_delta {
                    self.full_text.clear();
                    self.activity.text.clear();
                    self.activity_text_dirty = false;
                    self.streaming_text = true;
                }
                self.full_text.push_str(delta);
                if self.full_text.len() <= MAX_ACTIVITY_TEXT_BYTES {
                    self.activity.text.push_str(delta);
                } else {
                    self.activity_text_dirty = true;
                }
                if first_delta {
                    RowChange::Changed
                } else {
                    RowChange::Streamed
                }
            }
            AgentEvent::MessageEnd {
                message: SessionMessage::Llm(Message::Assistant(reply)),
            } => {
                self.turn_active = true;
                self.reply_error = reply.is_failure().then(|| {
                    reply
                        .error_message
                        .clone()
                        .unwrap_or_else(|| "No reply from the Maple model".into())
                });
                let text = reply.text();
                // A reply that only calls tools keeps what the subagent last
                // said on the row.
                if text.is_empty() {
                    return RowChange::Unchanged;
                }
                self.activity.text = bounded_activity_text(&text);
                self.activity_text_dirty = false;
                self.full_text = text;
                RowChange::Changed
            }
            AgentEvent::ToolExecutionStart {
                tool_call_id,
                tool_name,
                args,
            } => self.tool_started(tool_call_id, tool_name, args),
            AgentEvent::ToolExecutionEnd {
                tool_call_id,
                tool_name,
                result,
                is_error,
            } => self.tool_finished(tool_call_id, tool_name, result, *is_error),
            _ => RowChange::Unchanged,
        }
    }

    fn tool_started(&mut self, id: &str, name: &str, args: &Value) -> RowChange {
        self.turn_active = true;
        if matches!(name, "bash" | "powershell") {
            let Some(command) = args["command"].as_str() else {
                return RowChange::ActivityOnly;
            };
            self.activity
                .record_command_started(id.into(), command.into());
            return RowChange::Changed;
        }
        if matches!(name, "edit" | "write" | "todo_write") {
            self.tool_args.insert(id.into(), args.clone());
        }
        let (running, finished) = native_tool_labels(name, args);
        self.active_tools.retain(|tool| tool.id != id);
        self.active_tools.push(RunningTool {
            id: id.into(),
            running,
            finished,
        });
        RowChange::ActivityOnly
    }

    fn tool_finished(
        &mut self,
        id: &str,
        name: &str,
        result: &AgentToolResult,
        is_error: bool,
    ) -> RowChange {
        self.turn_active = true;
        if matches!(name, "bash" | "powershell") {
            let Some(command) = self
                .activity
                .commands
                .iter_mut()
                .find(|command| command.id == id)
            else {
                return RowChange::Unchanged;
            };
            command.status = if is_error { "failed" } else { "completed" }.into();
            command.exit_code = if is_error {
                shell_error_code(result)
            } else {
                Some(0)
            };
            self.last_tool_label = Some(format!("Ran: {}", command.command));
            return RowChange::Changed;
        }
        let finished_tool = self
            .active_tools
            .iter()
            .position(|tool| tool.id == id)
            .map(|index| self.active_tools.remove(index));
        let had_active_tool = finished_tool.is_some();
        if !is_error && let Some(tool) = finished_tool {
            self.last_tool_label = Some(tool.finished);
        }
        if !is_error {
            match name {
                "read" => {
                    self.activity.record_other_tool("read");
                    return RowChange::Changed;
                }
                "grep" | "find" | "ls" => {
                    self.activity.record_other_tool("search");
                    return RowChange::Changed;
                }
                "web_search" | "open_url" => {
                    self.activity.record_other_tool("fetch");
                    return RowChange::Changed;
                }
                _ => {}
            }
        }
        let Some(args) = self.tool_args.remove(id).filter(|_| !is_error) else {
            return if had_active_tool {
                RowChange::ActivityOnly
            } else {
                RowChange::Unchanged
            };
        };
        match name {
            "edit" | "write" => {
                let Some(path) = args["path"].as_str() else {
                    return if had_active_tool {
                        RowChange::ActivityOnly
                    } else {
                        RowChange::Unchanged
                    };
                };
                self.activity.record_file_changes(vec![FileChangeEntry {
                    path: tail_bounded(path, MAX_ACTIVITY_METADATA_CHARS),
                    kind: "update".into(),
                }]);
            }
            "todo_write" => {
                let Some(todos) = args["todos"].as_array() else {
                    return if had_active_tool {
                        RowChange::ActivityOnly
                    } else {
                        RowChange::Unchanged
                    };
                };
                self.activity.record_todos(
                    todos
                        .iter()
                        .filter_map(|todo| {
                            Some(TodoEntry {
                                text: tail_bounded(
                                    todo["content"].as_str()?,
                                    MAX_ACTIVITY_METADATA_CHARS,
                                ),
                                completed: todo["status"] == "completed",
                            })
                        })
                        .take(MAX_ACTIVITY_TODOS)
                        .collect(),
                );
            }
            _ => {
                return if had_active_tool {
                    RowChange::ActivityOnly
                } else {
                    RowChange::Unchanged
                };
            }
        }
        RowChange::Changed
    }
}

fn tool_detail(args: &Value, keys: &[&str]) -> Option<String> {
    let raw = keys
        .iter()
        .find_map(|key| args.get(*key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let first_line = raw.lines().next().unwrap_or(raw).trim();
    if first_line.is_empty() {
        return None;
    }
    Some(bounded_timeline_text(
        first_line,
        MAX_AGENT_SESSION_TITLE_CHARS,
    ))
}

fn native_tool_labels(name: &str, args: &Value) -> (String, String) {
    let format_pair = |running: &str,
                       finished: &str,
                       detail: Option<String>,
                       fallback: (&str, &str)| {
        match detail {
            Some(detail) => (
                format!("{running}: {detail}"),
                format!("{finished}: {detail}"),
            ),
            None => (fallback.0.to_string(), fallback.1.to_string()),
        }
    };
    match name {
        "edit" | "write" => format_pair(
            "Editing",
            "Edited",
            tool_detail(args, &["path", "file_path"]),
            ("Editing file", "Edited file"),
        ),
        "web_search" => format_pair(
            "Searching web",
            "Searched web",
            tool_detail(args, &["query"]),
            ("Searching web", "Searched web"),
        ),
        "open_url" => format_pair(
            "Fetching",
            "Fetched",
            tool_detail(args, &["url", "uri"]),
            ("Fetching page", "Fetched page"),
        ),
        "read" | "read_image" => format_pair(
            "Reading",
            "Read",
            tool_detail(args, &["path", "file_path"]),
            ("Reading file", "Read file"),
        ),
        "grep" => format_pair(
            "Searching",
            "Searched",
            tool_detail(args, &["pattern", "query", "path"]),
            ("Searching files", "Searched files"),
        ),
        "find" => format_pair(
            "Finding",
            "Found",
            tool_detail(args, &["pattern", "path"]),
            ("Finding files", "Found files"),
        ),
        "ls" => format_pair(
            "Listing",
            "Listed",
            tool_detail(args, &["path"]),
            ("Listing files", "Listed files"),
        ),
        "todo_write" => ("Updating plan".to_string(), "Updated plan".to_string()),
        _ => {
            let label =
                descriptive_tool_title(name, args).unwrap_or_else(|| friendly_tool_label(name));
            (label.clone(), label)
        }
    }
}

/// Pi reports a nonzero shell exit as the final line of the tool result.
/// Other errors (including permission refusals) can have no exit code.
fn shell_error_code(result: &AgentToolResult) -> Option<i64> {
    let [Content::Text(output)] = result.content.as_slice() else {
        return None;
    };
    output
        .text
        .lines()
        .last()?
        .strip_prefix("Command exited with code ")?
        .parse()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blank_options_are_omitted_and_unknown_effort_lists_the_levels() {
        assert_eq!(given(Some("  ")), None);
        assert_eq!(given(Some(" high ")), Some("high"));
        assert_eq!(given(None), None);
        assert_eq!(parse_effort("high"), Ok(ThinkingLevel::High));
        assert_eq!(
            parse_effort("max_effort").unwrap_err(),
            "Unknown Maple thinking level 'max_effort'. Use one of: off, minimal, low, medium, high, xhigh, max."
        );
    }

    fn test_native_view() -> NativeView {
        NativeView {
            activity: ExternalAgentActivity::default(),
            full_text: String::new(),
            activity_text_dirty: false,
            row_id: "row-1".into(),
            running: Some(false),
            turn_active: false,
            revision: 0,
            last_update: None,
            last_emitted_activity: None,
            streaming_text: false,
            reply_error: None,
            tool_args: HashMap::new(),
            active_tools: Vec::new(),
            last_tool_label: None,
            pending_permissions: Vec::new(),
            next_permission_id: 0,
        }
    }

    #[test]
    fn native_view_preserves_full_text_above_512k_while_bounding_activity_preview() {
        let mut view = test_native_view();
        let pad = "n".repeat(300 * 1024);
        for chunk in [
            "START_NATIVE_MARKER\n",
            pad.as_str(),
            "\nMIDDLE_NATIVE_MARKER_42\n",
            pad.as_str(),
            "\nEND_NATIVE_MARKER",
        ] {
            view.apply(&AgentEvent::MessageUpdate {
                event: AssistantMessageEvent::TextDelta {
                    index: 0,
                    delta: chunk.into(),
                },
            });
        }
        assert!(view.activity_text_dirty);
        view.sync_activity_text();
        assert!(!view.activity_text_dirty);
        assert!(view.full_text.len() > MAX_ACTIVITY_TEXT_BYTES);
        assert!(view.full_text.contains("MIDDLE_NATIVE_MARKER_42"));
        assert!(view.activity.text.len() <= MAX_ACTIVITY_TEXT_BYTES + 256);
        assert!(view.activity.text.contains("START_NATIVE_MARKER"));
        assert!(view.activity.text.contains("END_NATIVE_MARKER"));
        assert!(!view.activity.text.contains("MIDDLE_NATIVE_MARKER_42"));
    }

    #[test]
    fn native_view_tracks_non_shell_tools_and_thinking_activity() {
        let mut view = test_native_view();
        let ok_result = AgentToolResult::text("ok");

        assert_eq!(view.activity_label(), None);

        let change = view.apply(&AgentEvent::MessageUpdate {
            event: AssistantMessageEvent::ThinkingStart { index: 0 },
        });
        assert_eq!(change, RowChange::ActivityOnly);
        assert_eq!(view.take_activity_update().as_deref(), Some("Working"));
        assert_eq!(view.take_activity_update(), None);

        let change = view.apply(&AgentEvent::ToolExecutionStart {
            tool_call_id: "ws-1".into(),
            tool_name: "web_search".into(),
            args: json!({"query": "nuclear capacity factor"}),
        });
        assert_eq!(change, RowChange::ActivityOnly);
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Searching web: nuclear capacity factor")
        );

        let change = view.apply(&AgentEvent::ToolExecutionEnd {
            tool_call_id: "ws-1".into(),
            tool_name: "web_search".into(),
            result: ok_result.clone(),
            is_error: false,
        });
        assert_eq!(change, RowChange::Changed);
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Searched web: nuclear capacity factor")
        );
        assert_eq!(view.activity.tool_counts.get("fetch"), Some(&1));

        let change = view.apply(&AgentEvent::ToolExecutionStart {
            tool_call_id: "url-1".into(),
            tool_name: "open_url".into(),
            args: json!({"url": "https://example.com/nuclear"}),
        });
        assert_eq!(change, RowChange::ActivityOnly);
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Fetching: https://example.com/nuclear")
        );

        let change = view.apply(&AgentEvent::ToolExecutionEnd {
            tool_call_id: "url-1".into(),
            tool_name: "open_url".into(),
            result: ok_result.clone(),
            is_error: false,
        });
        assert_eq!(change, RowChange::Changed);
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Fetched: https://example.com/nuclear")
        );

        let change = view.apply(&AgentEvent::ToolExecutionStart {
            tool_call_id: "todo-1".into(),
            tool_name: "todo_write".into(),
            args: json!({"todos": [{"content": "Draft site", "status": "in_progress"}]}),
        });
        assert_eq!(change, RowChange::ActivityOnly);
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Updating plan")
        );

        let change = view.apply(&AgentEvent::ToolExecutionEnd {
            tool_call_id: "todo-1".into(),
            tool_name: "todo_write".into(),
            result: ok_result.clone(),
            is_error: false,
        });
        assert_eq!(change, RowChange::Changed);
        assert_eq!(view.take_activity_update().as_deref(), Some("Updated plan"));

        // A failed tool call pops active state without replacing the last completed label.
        let change = view.apply(&AgentEvent::ToolExecutionStart {
            tool_call_id: "err-1".into(),
            tool_name: "read".into(),
            args: json!({"path": "missing.txt"}),
        });
        assert_eq!(change, RowChange::ActivityOnly);
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Reading: missing.txt")
        );
        let change = view.apply(&AgentEvent::ToolExecutionEnd {
            tool_call_id: "err-1".into(),
            tool_name: "read".into(),
            result: ok_result.clone(),
            is_error: true,
        });
        assert_eq!(change, RowChange::ActivityOnly);
        assert_eq!(view.take_activity_update().as_deref(), Some("Updated plan"));

        // Running bash after edit updates to Ran instead of falling back to the older edit.
        view.apply(&AgentEvent::ToolExecutionStart {
            tool_call_id: "edit-1".into(),
            tool_name: "edit".into(),
            args: json!({"path": "src/lib.rs"}),
        });
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Editing: src/lib.rs")
        );
        view.apply(&AgentEvent::ToolExecutionEnd {
            tool_call_id: "edit-1".into(),
            tool_name: "edit".into(),
            result: ok_result.clone(),
            is_error: false,
        });
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Edited: src/lib.rs")
        );
        view.apply(&AgentEvent::ToolExecutionStart {
            tool_call_id: "cmd-1".into(),
            tool_name: "bash".into(),
            args: json!({"command": "cargo test"}),
        });
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Running: cargo test")
        );
        view.apply(&AgentEvent::ToolExecutionEnd {
            tool_call_id: "cmd-1".into(),
            tool_name: "bash".into(),
            result: ok_result,
            is_error: false,
        });
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Ran: cargo test")
        );
    }

    #[test]
    fn native_view_permission_clear_reverts_to_working_without_commands_or_edits() {
        let mut view = test_native_view();
        view.turn_active = true;
        view.activity.pending_permission = Some("approve https://example.com".into());
        assert_eq!(
            view.take_activity_update().as_deref(),
            Some("Waiting for you to approve https://example.com")
        );

        view.activity.pending_permission = None;
        assert_eq!(view.take_activity_update().as_deref(), Some("Working"));
    }
}
