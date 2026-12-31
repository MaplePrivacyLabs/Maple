//! One account's running runtime: its model registry, its tasks' loaded
//! sessions and active runs, and the one factory every Pi session of the
//! account comes from.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use pi_agent_core::QueueMode;
use pi_ai::{Model, ThinkingLevel};
use pi_coding_agent::resources::Resources;
use pi_coding_agent::session::EntryKind;
use pi_coding_agent::settings::{RetrySettings, Settings};
use pi_coding_agent::{AgentSession, AgentSessionOptions, ModelRegistry};
use tokio_util::sync::CancellationToken;

use super::config::path_string;
use super::cua::{self, TaskCua};
use super::external_agents::{
    ExternalAgentHost, ExternalAgentRegistry, ExternalAgentToolsFor, SubagentContext,
    TaskProviders, external_agent_tools, sync_external_agent_tools, task_providers,
};
use super::integrations::{CUA_NAME, external_agents_on};
use super::mcp::{
    MAX_IDLE_TASKS_WITH_SERVERS, STARTUP_WAIT, TaskMcp, read_saved_servers, task_servers,
};
use super::permissions::{PermissionGate, SubagentCalls, TaskGate, permission_extension};
use super::provider::{
    CatalogEntry, catalog_entry, maple_model, maple_model_registry, recommended_thinking_level,
};
use super::questions::QuestionBroker;
use super::runs::{Failures, Runs};
use super::store::{TaskKind, TaskRow, TaskStore};
use super::surface::{
    AgentSurfaceAccess, AgentSurfaceCapabilities, SurfaceTask, with_surface_servers,
};
use super::switch_compaction::{OfferedModel, switch_compaction_extension};
use super::timeline::{MAPLE_NOTICE_ENTRY, notice_item};
use super::tool_settings::{ToolSwitch, ToolSwitches, tool_switches};
use super::{
    AgentRuntimeStatus, AgentServiceEvent, AgentTimelineItem, AgentTimelineLabel,
    MapleAgentHostResources, emit_agent_event, login_path, tools,
};
use crate::maple_api::MapleApiSession;

/// The product name Pi's default system prompt names.
const APP_NAME: &str = "Maple";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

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

/// The developer's override of every model's context window.
const CONTEXT_LIMIT_OVERRIDE_ENV: &str = "MAPLE_CONTEXT_LIMIT";

pub(super) struct RuntimeParts {
    pub(super) account_scope: String,
    pub(super) user_id: String,
    pub(super) api: Arc<MapleApiSession>,
    pub(super) store: Arc<TaskStore>,
    pub(super) host: MapleAgentHostResources,
    /// The service's broker, which the interface answers through.
    pub(super) questions: QuestionBroker,
    pub(super) project_root: PathBuf,
    pub(super) model: String,
    pub(super) explicit_model: Option<String>,
}

/// How long a stopping runtime gives its external agents to end.
const EXTERNAL_AGENTS_SHUTDOWN: Duration = Duration::from_secs(10);

/// A task's loaded session, the MCP servers and built-in CUA that live with
/// it, and the external agents its tools may use.
struct LoadedTask {
    session: AgentSession,
    mcp: Arc<TaskMcp>,
    cua: Arc<TaskCua>,
    agents: TaskProviders,
    /// Keeps the task's live gate handle referenced alongside its loaded
    /// session; writes go directly through `TaskStore::gates` without
    /// acquiring `AgentRuntime::sessions`.
    #[cfg_attr(not(all(test, unix)), allow(dead_code))]
    permissions: TaskGate,
    /// The session's shell tool, which the shell's switch turns on.
    shell: &'static str,
    /// Which UI-backed tools the driving interface can render.
    surface_tools: AgentSurfaceCapabilities,
    last_used: Instant,
    unloading: Arc<AtomicBool>,
}

/// What a Maple subagent's session is built from: one load of its task.
pub(super) struct SubagentParent {
    pub(super) session: AgentSession,
    /// The servers the task runs, which its subagents share.
    pub(super) mcp: Arc<TaskMcp>,
    /// Marks this load as unloading; a reload has another.
    pub(super) load: Arc<AtomicBool>,
}

/// A Maple subagent's session, as the runtime builds it.
pub(super) struct SubagentSession {
    pub(super) session: AgentSession,
    /// Its shell tool's name.
    pub(super) shell: &'static str,
    /// Taken around every change to its active tools.
    pub(super) active_tools: tools::ActiveToolsLock,
}

/// Clear the marker even if an RPC is cancelled during extension shutdown.
struct UnloadingTask(Arc<AtomicBool>);
impl Drop for UnloadingTask {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) struct AgentRuntime {
    pub(super) account_scope: String,
    pub(super) user_id: String,
    pub(super) api: Arc<MapleApiSession>,
    pub(super) store: Arc<TaskStore>,
    pub(super) host: MapleAgentHostResources,
    questions: QuestionBroker,
    models: ModelRegistry,
    /// The root new tasks start in.
    project_root: Mutex<PathBuf>,
    /// The model new tasks start on.
    pub(super) model: String,
    /// A model explicitly passed at runtime start (for example `MAPLE_MODEL`),
    /// kept apart from `agent.defaults` so ACP never falls back to a desktop
    /// model pick when the catalog is unavailable.
    pub(super) explicit_model: Option<String>,
    /// Cancelled when the runtime stops; detached work ends with it.
    pub(super) lifetime: CancellationToken,
    /// The tasks whose sessions are loaded.
    sessions: tokio::sync::Mutex<HashMap<String, LoadedTask>>,
    /// The tasks a calling surface holds, by task id. Changed, and read for
    /// a session's build, under the sessions' lock, so a session is built
    /// with what the task has.
    surfaces: Mutex<HashMap<String, HashMap<u64, SurfaceTask>>>,
    /// One lock per task, held while its chosen MCP servers are read and
    /// applied for a run, or changed, so a run never applies a choice that
    /// changed after it read it. Taken before the sessions' lock, never while
    /// holding it.
    mcp_choices: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    pub(super) runs: Runs,
    pub(super) failures: Failures,
    /// The external agents of the account's tasks.
    pub(super) external_agents: Arc<ExternalAgentRegistry>,
    /// The bundled CPython behind the tasks' `python` scratchpads, when this
    /// build has one.
    python: Option<Arc<tools::PythonWorkers>>,
    /// A level picked for a task's next model, by task id: the model and
    /// the level its switch takes. Held in memory, as the composer holds
    /// the pick of that model until the task's next message.
    next_thinking: Mutex<HashMap<String, (String, ThinkingLevel)>>,
}

impl AgentRuntime {
    pub(super) fn new(parts: RuntimeParts) -> Arc<Self> {
        let models = maple_model_registry(parts.api.clone(), []);
        // Ask the login shell for its PATH now, so the first task does not
        // wait for it.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(login_path::login_search_path());
        }
        let lifetime = CancellationToken::new();
        let python = tools::PythonWorkers::bundled(parts.store.store().paths());
        Arc::new_cyclic(|runtime| Self {
            external_agents: Arc::new(ExternalAgentRegistry::new(ExternalAgentHost {
                events: parts.host.events.clone(),
                runtime: runtime.clone(),
                lifetime: lifetime.clone(),
            })),
            account_scope: parts.account_scope,
            user_id: parts.user_id,
            api: parts.api,
            store: parts.store,
            host: parts.host,
            questions: parts.questions,
            models,
            project_root: Mutex::new(parts.project_root),
            model: parts.model,
            explicit_model: parts.explicit_model,
            lifetime,
            sessions: tokio::sync::Mutex::new(HashMap::new()),
            surfaces: Mutex::new(HashMap::new()),
            mcp_choices: Mutex::new(HashMap::new()),
            runs: Runs::default(),
            failures: Failures::default(),
            python,
            next_thinking: Mutex::new(HashMap::new()),
        })
    }

    pub(super) fn ensure_account(&self, account_scope: &str) -> Result<(), String> {
        if self.account_scope == account_scope {
            Ok(())
        } else {
            Err("Agent runtime belongs to a different signed-in account".to_string())
        }
    }

    pub(super) fn project_root(&self) -> PathBuf {
        self.project_root
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub(super) fn desktop_status(&self) -> AgentRuntimeStatus {
        AgentRuntimeStatus {
            running: true,
            project_root: Some(path_string(&self.project_root())),
            model: Some(self.model.clone()),
            active_runs: self.runs.desktop_runs(),
            compacting_sessions: self.runs.compacting_sessions(),
        }
    }

    pub(super) fn emit_desktop_status(&self) {
        emit_agent_event(
            &self.host.events,
            AgentServiceEvent::RuntimeStatus(self.desktop_status()),
        );
    }

    pub(super) async fn store_activity(&self) -> (usize, usize) {
        let running = self.runs.running_task_ids().len();
        // A task with active external agents cannot be unloaded. Snapshot its
        // ids without holding the sessions mutex across registry awaits.
        let tasks = self
            .sessions
            .lock()
            .await
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        let mut background = 0;
        for task in tasks {
            background += self.external_agents.snapshot(&task).await.len();
        }
        (running, background)
    }

    pub(super) fn running_task_ids(&self) -> HashSet<String> {
        self.runs.running_task_ids()
    }

    /// Serialize the final maintenance check/write with normal run admission and
    /// autonomous external-agent launches. No async snapshots grant permission.
    pub(super) fn maintenance_while_idle<T>(
        &self,
        session_id: &str,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.runs.while_idle(session_id, || {
            self.external_agents.while_session_idle(session_id, action)
        })
    }

    pub(super) fn maintenance_while_all_idle<T>(
        &self,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.runs
            .while_all_idle(|| self.external_agents.while_all_idle(action))
    }

    /// Follow the removal of the project new tasks start in.
    pub(super) fn project_root_removed(&self, removed: &str, fallback: Option<&str>) {
        let mut project_root = self
            .project_root
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        super::config::update_runtime_project_root_after_removal(
            &mut project_root,
            removed,
            fallback,
        );
    }

    /// Forget idle project sessions only after pending source writes commit.
    pub(super) async fn unload_project_tasks(&self, project_root: &str) -> Result<(), String> {
        let running = self.running_task_ids();
        let ids = self
            .sessions
            .lock()
            .await
            .iter()
            .filter(|(id, task)| {
                !running.contains(*id)
                    && self
                        .external_agents
                        .while_session_idle(id, || Ok(()))
                        .is_ok()
                    && task
                        .session
                        .with_session(|manager| manager.cwd() == project_root)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            self.unload_task(&id).await?;
        }
        Ok(())
    }

    /// Retain the session throughout shutdown/flush. A failed persistence retry
    /// never drops the only in-memory copy, and a concurrent loader cannot revive
    /// a session whose extensions are being stopped.
    pub(super) async fn unload_task(&self, session_id: &str) -> Result<(), String> {
        let (session, _unloading) = {
            let mut sessions = self.sessions.lock().await;
            if self.runs.is_busy(session_id) {
                return Err(if self.runs.is_running(session_id) {
                    "Stop the running agent before unloading this task".into()
                } else {
                    "Wait for compaction to finish before unloading this task".into()
                });
            }
            let Some(task) = sessions.get_mut(session_id) else {
                return Ok(());
            };
            if task.unloading.swap(true, Ordering::AcqRel) {
                return Err("Agent task is being unloaded".into());
            }
            (
                task.session.clone(),
                UnloadingTask(Arc::clone(&task.unloading)),
            )
        };
        // Child owners use this load's permission gate. Drain them before
        // releasing the parent so a reload can reopen their saved sessions.
        self.external_agents.end_subagents(session_id).await?;
        session.shutdown().await;
        flush_session(&session).await?;
        self.sessions.lock().await.remove(session_id);
        Ok(())
    }

    /// Mark a loaded task as unloading, as `unload_task` does first, until the
    /// result is dropped: for tests of what may reach a task that is closing.
    #[cfg(all(test, unix))]
    pub(super) async fn mark_unloading(&self, session_id: &str) -> impl Sized + use<> {
        let sessions = self.sessions.lock().await;
        let task = sessions.get(session_id).expect("the task is loaded");
        task.unloading.store(true, Ordering::Release);
        UnloadingTask(Arc::clone(&task.unloading))
    }

    /// A loaded task's permission gate, as its tools hold it, for tests that
    /// call the external agents' registry directly.
    #[cfg(all(test, unix))]
    pub(super) async fn task_gate(&self, session_id: &str) -> Option<PermissionGate> {
        let sessions = self.sessions.lock().await;
        let task = sessions.get(session_id)?;
        Some(PermissionGate {
            session_id: session_id.to_string(),
            mode: task.permissions.clone(),
            models: self.models.clone(),
            questions: self.questions.clone(),
        })
    }

    /// Keep at most eight idle contexts. Active runs, detached external work and
    /// failed persistence retries retain their context until safe to unload.
    async fn evict_idle_tasks(&self, current: &str) {
        let mut candidates = self
            .sessions
            .lock()
            .await
            .iter()
            .filter(|(id, task)| id.as_str() != current && !task.unloading.load(Ordering::Acquire))
            .map(|(id, task)| (task.last_used, id.clone()))
            .collect::<Vec<_>>();
        candidates.sort_by_key(|(used, _)| *used);
        for (_, id) in candidates {
            if self.sessions.lock().await.len() <= 8 {
                break;
            }
            // An agent still working, or delivering what it finished, keeps
            // its task loaded.
            let agents_working = !self.external_agents.snapshot(&id).await.is_empty()
                || self
                    .external_agents
                    .while_session_idle(&id, || Ok(()))
                    .is_err();
            if self.runs.is_busy(&id) || agents_working {
                continue;
            }
            if let Err(error) = self.unload_task(&id).await {
                log::warn!("Retained an Agent context whose unload failed: {error}");
            }
        }
    }

    /// A loaded session, if it is available and not being evicted.
    pub(super) async fn loaded_session(&self, session_id: &str) -> Option<AgentSession> {
        let mut sessions = self.sessions.lock().await;
        let task = sessions.get_mut(session_id)?;
        if task.unloading.load(Ordering::Acquire) {
            return None;
        }
        task.last_used = Instant::now();
        Some(task.session.clone())
    }

    pub(super) async fn subagent_parent(&self, session_id: &str) -> Option<SubagentParent> {
        let sessions = self.sessions.lock().await;
        let task = sessions.get(session_id)?;
        if task.unloading.load(Ordering::Acquire) {
            return None;
        }
        Some(SubagentParent {
            session: task.session.clone(),
            mcp: Arc::clone(&task.mcp),
            load: Arc::clone(&task.unloading),
        })
    }

    /// Keep the parent loaded while registering a prepared child. A reload
    /// has a different permission gate even when its task ID is the same.
    pub(super) async fn lock_subagent_parent<'a>(
        &'a self,
        session_id: &str,
        load: &Arc<AtomicBool>,
    ) -> Option<impl Sized + use<'a>> {
        let sessions = self.sessions.lock().await;
        let task = sessions.get(session_id)?;
        if !Arc::ptr_eq(&task.unloading, load) || load.load(Ordering::Acquire) {
            return None;
        }
        Some(sessions)
    }

    /// Write into a loaded desktop task's or nested Maple subagent's session
    /// under `sessions` so the write lands before the root task starts
    /// unloading or not at all.
    pub(super) async fn write_subagent_parent<T>(
        &self,
        root_task_id: &str,
        parent_session_id: &str,
        write: impl FnOnce(&AgentSession) -> Option<T>,
    ) -> Option<T> {
        let sessions = self.sessions.lock().await;
        let root = sessions.get(root_task_id)?;
        if root.unloading.load(Ordering::Acquire) {
            return None;
        }
        if root_task_id == parent_session_id {
            return write(&root.session);
        }
        let parent = self
            .external_agents
            .native_session(parent_session_id)
            .await?;
        write(&parent)
    }

    /// Read only while run/external admission is held. A failed source append
    /// can leave the SQL draft caches empty while its only conversation copy
    /// is still in this loaded Pi session.
    pub(super) fn has_unpersisted_session(&self, session_id: &str) -> Result<bool, String> {
        let sessions = self
            .sessions
            .try_lock()
            .map_err(|_| "Agent contexts are busy".to_string())?;
        let Some(task) = sessions.get(session_id) else {
            return Ok(false);
        };
        if task.unloading.load(Ordering::Acquire) {
            return Err("Agent task is being unloaded".into());
        }
        Ok(task.session.has_unpersisted())
    }

    /// A loaded task's MCP servers.
    pub(super) async fn loaded_mcp(&self, session_id: &str) -> Option<Arc<TaskMcp>> {
        self.sessions
            .lock()
            .await
            .get(session_id)
            .map(|task| Arc::clone(&task.mcp))
    }

    /// A loaded task's built-in CUA.
    pub(super) async fn loaded_cua(&self, session_id: &str) -> Option<Arc<TaskCua>> {
        self.sessions
            .lock()
            .await
            .get(session_id)
            .map(|task| Arc::clone(&task.cua))
    }

    /// Hold the lock on a task's chosen MCP servers; see `mcp_choices`.
    pub(super) async fn hold_mcp_choice(
        &self,
        session_id: &str,
    ) -> tokio::sync::OwnedMutexGuard<()> {
        let choice = {
            let mut choices = lock(&self.mcp_choices);
            // A lock nobody holds or waits for is only this map's.
            choices.retain(|_, choice| Arc::strong_count(choice) > 1);
            Arc::clone(choices.entry(session_id.to_string()).or_default())
        };
        choice.lock_owned().await
    }

    /// How many hold the lock on a task's chosen MCP servers or wait for it.
    #[cfg(all(test, unix))]
    pub(super) fn mcp_choice_users(&self, session_id: &str) -> usize {
        lock(&self.mcp_choices)
            .get(session_id)
            .map_or(0, |choice| Arc::strong_count(choice) - 1)
    }

    /// Run the task's MCP servers as it has them now and the account saves
    /// them, and bind its built-in CUA anew for a model with or without
    /// `vision`, waiting a little for servers connecting, unless the run
    /// stops. Returns the notice of what failed or is still connecting.
    pub(super) async fn start_task_integrations(
        &self,
        session_id: &str,
        vision: bool,
        stopped: &CancellationToken,
    ) -> Option<String> {
        let mcp = self.loaded_mcp(session_id).await?;
        // The task's choice is read under its lock, which a change to the
        // choice holds until it has been saved and applied.
        let choice = self.hold_mcp_choice(session_id).await;
        let row = self.store.get(session_id).ok().flatten()?;
        let (paths, user_id) = (self.host.paths.clone(), self.user_id.clone());
        let saved = tokio::task::spawn_blocking(move || read_saved_servers(&paths, &user_id))
            .await
            .map_err(|error| error.to_string())
            .and_then(|saved| saved);
        // Synchronize under the attachment lock. Detach revokes under this
        // same lock before disabling its servers, so a stale snapshot cannot
        // resurrect client credentials after disconnection.
        {
            let surfaces = lock(&self.surfaces);
            let surface_servers = surfaces
                .get(session_id)
                .into_iter()
                .flat_map(|tasks| tasks.values())
                .filter(|task| !task.revoked.is_cancelled())
                .flat_map(|task| task.mcp_servers.clone())
                .collect();
            match saved {
                Ok(saved) => {
                    match with_surface_servers(task_servers(&saved, &row), surface_servers) {
                        Ok(servers) => mcp.sync(servers),
                        Err(error) => {
                            mcp.sync(Vec::new());
                            return Some(error);
                        }
                    }
                }
                Err(error) => {
                    log::warn!("Failed to read the account's MCP servers: {error}");
                    mcp.sync(surface_servers);
                }
            }
        }
        drop(choice);
        self.stop_idle_task_servers(session_id).await;
        let started =
            futures_util::future::join(mcp.wait(STARTUP_WAIT), self.start_task_cua(&row, vision));
        let cua_failure = tokio::select! {
            (_, failure) = started => failure,
            _ = stopped.cancelled() => return None,
        };
        mcp.take_notice(cua_failure.map(|error| (CUA_NAME.to_string(), error)))
    }

    /// Bind a desktop task that has built-in CUA on, which renews its
    /// authorization, or take CUA from one that has it off. Returns why the
    /// binding failed, if it did.
    async fn start_task_cua(&self, row: &TaskRow, vision: bool) -> Option<String> {
        let task_cua = self.loaded_cua(&row.id).await?;
        if cua::task_choice(row) == Some(true) {
            task_cua.bind(vision).await.err()
        } else {
            if task_cua.is_bound() {
                task_cua.unbind().await;
            }
            None
        }
    }

    pub(super) fn surface_holds(&self, access: &AgentSurfaceAccess) -> bool {
        self.surface_capabilities(access).is_some()
    }

    pub(super) fn surface_capabilities(
        &self,
        access: &AgentSurfaceAccess,
    ) -> Option<AgentSurfaceCapabilities> {
        lock(&self.surfaces)
            .get(access.session_id())
            .and_then(|tasks| tasks.get(&access.installation()))
            .filter(|task| !task.revoked.is_cancelled())
            .map(|task| task.capabilities)
    }

    pub(super) async fn install_surface(
        &self,
        session_id: &str,
        task: SurfaceTask,
    ) -> Result<(), String> {
        if self.lifetime.is_cancelled() {
            return Err(super::RUNTIME_NOT_RUNNING_ERROR.into());
        }
        // Host and client servers must never silently replace each other.
        let saved = super::mcp::load_saved_mcp_servers(&self.host.paths, &self.user_id)?;
        let mut surfaces = lock(&self.surfaces);
        let attached = surfaces.entry(session_id.to_string()).or_default();
        for server in &task.mcp_servers {
            let key = super::mcp::name_to_key(&server.name);
            if saved
                .iter()
                .any(|other| super::mcp::name_to_key(&other.name) == key)
                || attached
                    .values()
                    .flat_map(|other| &other.mcp_servers)
                    .any(|other| super::mcp::name_to_key(&other.name) == key)
            {
                return Err(format!(
                    "MCP server {} is already configured on this task",
                    server.name
                ));
            }
        }
        attached.insert(task.installation, task);
        Ok(())
    }

    /// Detach only this interface. Shared runs and the host-owned task survive.
    /// Client MCP bindings disappear from the next server synchronization.
    pub(super) async fn release_surface(&self, session_id: &str, installation: u64) {
        let names: Vec<String> = {
            let surfaces = lock(&self.surfaces);
            match surfaces
                .get(session_id)
                .and_then(|tasks| tasks.get(&installation))
            {
                Some(task) => {
                    task.revoked.cancel();
                    task.mcp_servers
                        .iter()
                        .map(|server| super::mcp::name_to_key(&server.name))
                        .collect()
                }
                None => Vec::new(),
            }
        };
        if let Some(mcp) = self.loaded_mcp(session_id).await {
            for name in names {
                mcp.disable(&name).await;
            }
        }
        let mut surfaces = lock(&self.surfaces);
        if let Some(tasks) = surfaces.get_mut(session_id) {
            tasks.remove(&installation);
            if tasks.is_empty() {
                surfaces.remove(session_id);
            }
        }
    }

    /// Stop the MCP servers of the tasks idle longest, beyond the few
    /// most recently used. They start again when the task runs. They are
    /// taken under the sessions' lock, which a run takes before it starts
    /// its servers, so a task that starts running keeps its own.
    async fn stop_idle_task_servers(&self, current: &str) {
        let sessions = self.sessions.lock().await;
        let running = self.running_task_ids();
        // A subagent's turn may be calling its task's servers while the
        // task itself is idle.
        let subagents_working = |id: &str| {
            self.external_agents
                .while_session_idle(id, || Ok(()))
                .is_err()
        };
        let mut idle: Vec<(std::time::Instant, &Arc<TaskMcp>)> = sessions
            .iter()
            .filter(|(id, _)| {
                id.as_str() != current && !running.contains(*id) && !subagents_working(id)
            })
            .filter_map(|(_, task)| Some((task.mcp.last_used()?, &task.mcp)))
            .collect();
        idle.sort_by_key(|(used, _)| std::cmp::Reverse(*used));
        let stopped: Vec<_> = idle
            .into_iter()
            .skip(MAX_IDLE_TASKS_WITH_SERVERS)
            .flat_map(|(_, mcp)| mcp.take_all())
            .collect();
        drop(sessions);
        for server in stopped {
            tokio::spawn(async move { server.shutdown().await });
        }
    }

    /// The models the runtime serves, side models included.
    pub(super) fn models(&self) -> &ModelRegistry {
        &self.models
    }

    /// Every request containing task history, including side questions, uses
    /// the same task-scoped attachment boundary.
    pub(super) fn attachment_models(&self, session_id: &str) -> ModelRegistry {
        super::provider::attachment_model_registry(
            &self.models,
            super::attachments::AgentAttachmentStore::new(
                Arc::clone(self.store.store()),
                self.store.account(),
            ),
            session_id.to_string(),
        )
    }

    /// A task's session for a side question: the loaded one as it is, or
    /// the task loaded on the model it last ran on.
    pub(super) async fn side_question_session(
        &self,
        session_id: &str,
    ) -> Result<AgentSession, String> {
        if let Some(session) = self.loaded_session(session_id).await {
            return Ok(session);
        }
        let row = self
            .store
            .get(session_id)?
            .ok_or_else(|| format!("Failed to find Agent task {session_id}"))?;
        let model_id = row.model.clone().unwrap_or_else(|| self.model.clone());
        self.task_session(&row, self.pi_model(&model_id, None, None).await)
            .await
    }

    /// Give a task named from its first prompt a generated title, unless
    /// its title changes first. Runs beside the task until the runtime
    /// stops.
    pub(super) fn generate_title(&self, session_id: &str, first_prompt: &str, fallback: String) {
        let models = self.models.clone();
        let store = Arc::clone(&self.store);
        let events = self.host.events.clone();
        let cancel = self.lifetime.child_token();
        let (session_id, first_prompt) = (session_id.to_string(), first_prompt.to_string());
        tokio::spawn(async move {
            let title = match super::side_models::generate_title(
                &models,
                &session_id,
                &first_prompt,
                cancel.clone(),
            )
            .await
            {
                Ok(Some(title)) if !cancel.is_cancelled() => title,
                Ok(_) => return,
                Err(error) => {
                    log::debug!("{error}");
                    return;
                }
            };
            let updated = store.update_transactional(&session_id, |row| {
                if !row.title_user_set && row.title == fallback {
                    row.title = title;
                    true
                } else {
                    false
                }
            });
            match updated {
                Ok(Some((row, true))) => emit_agent_event(
                    &events,
                    AgentServiceEvent::SessionUpdated {
                        session_id: session_id.clone(),
                        run_id: None,
                        session: row.summary(),
                    },
                ),
                Ok(_) => {}
                Err(error) => log::warn!("Failed to save the generated Agent task title: {error}"),
            }
        });
    }

    /// Resolve the full catalog metadata for a task. Hosts may supply a
    /// newer window or vision flag; the developer's context override wins.
    pub(super) async fn pi_model(
        &self,
        model_id: &str,
        context_window: Option<u64>,
        vision: Option<bool>,
    ) -> Model {
        self.pi_model_entry(model_id, context_window, vision)
            .await
            .0
    }

    /// The catalog a thinking control is read from: the account's cached
    /// one, which the composer's model list refreshes on launch, return, and
    /// picker open. A model's levels rarely change, and every selected task
    /// and model asks for them, so none of those reads waits on the network
    /// once a cache exists. `None` when there is no cache and the fetch fails.
    pub(super) async fn thinking_catalog(&self) -> Option<maple_sdk::ModelCatalogResponse> {
        super::catalog::cached_catalog_no_wait(&self.host.paths, &self.user_id, &self.api).await
    }

    /// `model_id`'s levels as [`Self::pi_model`] resolves them, and the
    /// level the catalog recommends for it.
    pub(super) async fn thinking_model(&self, model_id: &str) -> (Model, ThinkingLevel) {
        let Some(catalog) = self.thinking_catalog().await else {
            // No catalog at all: a model a task already runs on keeps its
            // levels, as in [`Self::pi_model_entry`].
            let (model, entry) = self.pi_model_entry(model_id, None, None).await;
            let recommended = recommended_thinking_level(&model, Some(&entry));
            return (model, recommended);
        };
        let entry = catalog_entry(&catalog, model_id).unwrap_or_default();
        let model = maple_model(model_id, Some(&entry), context_limit_override());
        let recommended = recommended_thinking_level(&model, Some(&entry));
        (model, recommended)
    }

    /// The level the catalog recommends for `model`
    /// ([`recommended_thinking_level`]).
    pub(super) async fn recommended_level(&self, model: &Model) -> ThinkingLevel {
        let entry = self
            .thinking_catalog()
            .await
            .and_then(|catalog| catalog_entry(&catalog, &model.id));
        recommended_thinking_level(model, entry.as_ref())
    }

    /// The level a new task on `model` starts at: the one picked with it
    /// on New Task while it is the model picked there, else `recommended`.
    pub(super) fn new_task_level(
        &self,
        model: &Model,
        recommended: ThinkingLevel,
    ) -> ThinkingLevel {
        match super::catalog::new_task_pick(&self.host.paths, &self.user_id, &model.id) {
            Ok(Some(level)) => model.clamp_thinking_level(level),
            Ok(None) => recommended,
            Err(error) => {
                log::warn!("Failed to read the New Task thinking pick: {error}");
                recommended
            }
        }
    }

    /// The level picked for `task`'s next model, when that is `model_id` (or
    /// its base/fast catalog pair).
    pub(super) fn next_level(
        &self,
        task: &str,
        model_id: &str,
        catalog: Option<&maple_sdk::ModelCatalogResponse>,
    ) -> Option<ThinkingLevel> {
        lock(&self.next_thinking)
            .get(task)
            .filter(|(model, _)| {
                model == model_id
                    || catalog.is_some_and(|catalog| {
                        super::catalog_is_fast_pair(catalog, model, model_id)
                    })
            })
            .map(|(_, level)| *level)
    }

    /// Keep `level` for `task`'s switch to `model_id`, replacing a pick
    /// for another model.
    pub(super) fn set_next_level(&self, task: &str, model_id: &str, level: ThinkingLevel) {
        lock(&self.next_thinking).insert(task.to_string(), (model_id.to_string(), level));
    }

    /// [`Self::pi_model`], with the catalog's entry for the model: empty
    /// when the catalog cannot be read.
    async fn pi_model_entry(
        &self,
        model_id: &str,
        context_window: Option<u64>,
        vision: Option<bool>,
    ) -> (Model, CatalogEntry) {
        let mut entry = match self.api.model_catalog().await {
            Ok(catalog) => catalog_entry(&catalog, model_id).unwrap_or_default(),
            Err(error) => {
                log::warn!("Failed to fetch the task's model catalog: {error}");
                // A transient catalog failure must not clamp a loaded task's
                // saved thinking level to Off.
                if let Some(mut model) = self.models.find(super::provider::MAPLE_PROVIDER, model_id)
                {
                    model.context_window = context_limit_override()
                        .or(context_window)
                        .unwrap_or(model.context_window);
                    if let Some(vision) = vision {
                        model
                            .input
                            .retain(|input| *input != pi_ai::InputModality::Image);
                        if vision {
                            model.input.push(pi_ai::InputModality::Image);
                        }
                    }
                    return (model, CatalogEntry::default());
                }
                CatalogEntry::default()
            }
        };
        entry.context_window = context_window.or(entry.context_window);
        entry.vision = vision.or(entry.vision);
        let model = maple_model(model_id, Some(&entry), context_limit_override());
        (model, entry)
    }

    /// The task's Pi session, built on first use, on `model`. Its skills
    /// and instruction files are read again each time, so a change shows
    /// from the next run.
    pub(super) fn spill_output_dir(&self, session_id: &str) -> Result<PathBuf, String> {
        crate::store::spill::SpillRoot::new(self.store.store().paths())
            .and_then(|spills| spills.output_dir(session_id))
            .map_err(|error| error.to_string())
    }

    pub(super) async fn task_session(
        &self,
        row: &TaskRow,
        model: Model,
    ) -> Result<AgentSession, String> {
        Ok(self.switch_task_session(row, model, None).await?.0)
    }

    /// [`Self::task_session`], with the transcript's notice, and the entry
    /// that holds it, when a started task switched to another model.
    ///
    /// When `requested_tools` is `Some`, UI-backed tools (`todo_write` and
    /// `request_user_input`) are synced to what the driving interface can
    /// render for that run (steered or queued follow-ups within the same run
    /// keep the active run's capabilities). `None` preserves an already-loaded
    /// session's current mask, or defaults by task kind when loading fresh.
    pub(super) async fn switch_task_session(
        &self,
        row: &TaskRow,
        model: Model,
        requested_tools: Option<AgentSurfaceCapabilities>,
    ) -> Result<(AgentSession, Option<(String, AgentTimelineItem)>), String> {
        // Read before the sessions are locked: the first read asks a shell,
        // and the resources come from disk. Seed the task's live gate here too
        // so `runtime.sessions` is never held across a settings write lock.
        let search_path = login_path::login_search_path().await;
        let resources = self.resources(&row.project_root).await;
        let agents_on = external_agents_on(&self.host.paths, &self.user_id);
        let permissions = self.store.seed_gate(row).await;
        let mut sessions = self.sessions.lock().await;
        // Shutdown closes the loaded sessions; none is built after it.
        if self.lifetime.is_cancelled() {
            return Err(super::RUNTIME_NOT_RUNNING_ERROR.to_string());
        }
        // Every interface drives the same host-owned tools, gated by what
        // the driving surface can render.
        let providers = task_providers(&agents_on, row);
        if let Some(LoadedTask {
            session,
            agents,
            shell,
            surface_tools,
            last_used,
            unloading,
            ..
        }) = sessions.get_mut(&row.id)
        {
            if unloading.load(Ordering::Acquire) {
                return Err("Agent task is being unloaded".into());
            }
            *last_used = Instant::now();
            // Another model, or a new context window or vision flag for the
            // same one.
            let switched = if session.model().as_ref() != Some(&model) {
                self.switch_model(session, row, model).await
            } else {
                None
            };
            if let Some(capabilities) = requested_tools
                && *surface_tools != capabilities
            {
                *surface_tools = capabilities;
                let switches = tool_switches(&self.host.paths, &self.user_id);
                for switch in AgentSurfaceCapabilities::GATED_SWITCHES {
                    let active = switches.enabled(switch) && capabilities.allows_switch(switch);
                    tools::set_tools_active(session, &switch.tool_names(shell), active);
                }
            }
            // The external agents may have changed since the last run; the
            // switches of Settings → Tools reach the session as they change.
            sync_external_agent_tools(session, agents, providers);
            if let Some(resources) = resources {
                session.set_resources(resources);
            }
            return Ok((session.clone(), switched));
        }
        let surface_tools = requested_tools.unwrap_or(match row.kind {
            TaskKind::Desktop => AgentSurfaceCapabilities::DESKTOP,
            TaskKind::Acp => AgentSurfaceCapabilities::default(),
        });
        let store = Arc::clone(&self.store);
        let (id, cwd) = (row.id.clone(), row.project_root.clone());
        let manager = tokio::task::spawn_blocking(move || store.open_session(&id, &cwd))
            .await
            .map_err(|error| format!("Failed to read the Agent task: {error}"))??;
        // A started task opens on the model it last used and then switches,
        // as a loaded one does, so the switch is recorded and announced.
        let stored = manager
            .projection()
            .model
            .map(|(_, id)| id)
            .filter(|id| row.message_count > 0 && *id != model.id);
        let initial = match &stored {
            Some(id) => self.pi_model(id, None, None).await,
            None => model.clone(),
        };
        let agents = TaskProviders::default();
        // One gate judges the task's own calls and what its agents ask to do.
        let gate = PermissionGate {
            session_id: row.id.clone(),
            mode: permissions.clone(),
            models: self.models.clone(),
            questions: self.questions.clone(),
        };
        // Register before building the task's model registry, so Pi can
        // resolve the saved model of a resumed task.
        self.models.register_models([initial.clone()]);
        let mut options = AgentSessionOptions::new(
            &row.project_root,
            APP_NAME,
            manager,
            self.attachment_models(&row.id),
        );
        options.model = Some(initial);
        options.resources = resources.unwrap_or_default();
        // Read under the sessions' lock, under which a changed switch reaches
        // the loaded sessions, so a session built during a change has it.
        let mut switches = tool_switches(&self.host.paths, &self.user_id);
        let python_on = switches.enabled(ToolSwitch::Python);
        for switch in AgentSurfaceCapabilities::GATED_SWITCHES {
            if !surface_tools.allows_switch(switch) {
                switches.set(switch, false);
            }
        }
        let web_search_v2 = self.web_search_v2_enabled().await;
        let shell = self.configure_core_session(
            &mut options,
            permission_extension(gate.clone(), None),
            CoreSessionIds {
                task: &row.id,
                history: &row.id,
            },
            search_path.clone(),
            switches,
            Some(self.questions.clone()),
            web_search_v2,
        )?;
        let output_dir = options
            .tool_options
            .output_dir
            .clone()
            .expect("core session configures output_dir");
        options
            .tools
            .extend(external_agent_tools(ExternalAgentToolsFor {
                registry: Arc::clone(&self.external_agents),
                session_id: row.id.clone(),
                working_dir: PathBuf::from(&row.project_root),
                login_path: search_path.clone(),
                providers: agents.clone(),
                permissions: gate.clone(),
                subagent: SubagentContext::root(&row.id, self.external_agents.max_subagent_depth()),
            }));
        if let Some(workers) = &self.python {
            let python = workers.task(
                &row.id,
                PathBuf::from(&row.project_root),
                search_path.as_deref(),
                row.message_count > 0,
                self.lifetime.child_token(),
            );
            options
                .tools
                .push(tools::python_tool(Arc::clone(&python), python_on));
            options.extensions.push(tools::python_extension(python));
        }
        let mcp = TaskMcp::new_with_output_dir(
            Path::new(&row.project_root),
            search_path,
            Some(output_dir.clone()),
        );
        mcp.set_oauth_context(super::mcp::oauth::OAuthAccountContext::new(
            self.store.clone(),
        ));
        options.extensions.push(mcp.extension());
        let task_cua = TaskCua::new(&self.account_scope, &row.id, self.models.clone());
        options.extensions.push(task_cua.extension());
        // After a switch to a smaller window, the previous model summarizes.
        options
            .extensions
            .push(switch_compaction_extension(self.offered_model()));
        // Last, so every tool result (including extension rewrites) passes
        // through the unconditional text bound and disk spiller.
        options
            .extensions
            .push(tools::output_spill_extension(output_dir));
        let session = AgentSession::new(options)
            .await
            .map_err(|error| format!("Failed to start the Agent task: {error}"))?;
        let switched = match stored {
            Some(_) => self.switch_model(&session, row, model).await,
            None => {
                // A task without messages starts as a new task on its model.
                // ACP tasks start at the model's recommended default level
                // instead of the desktop composer's saved New Task pick.
                if row.message_count == 0 {
                    let recommended = self.recommended_level(&model).await;
                    let level = if row.kind == TaskKind::Acp {
                        recommended
                    } else {
                        self.new_task_level(&model, recommended)
                    };
                    session.set_thinking_level(level).await;
                }
                None
            }
        };
        sync_external_agent_tools(&session, &agents, providers);
        sessions.insert(
            row.id.clone(),
            LoadedTask {
                session: session.clone(),
                mcp,
                cua: task_cua,
                agents,
                permissions,
                shell,
                surface_tools,
                last_used: Instant::now(),
                unloading: Arc::new(AtomicBool::new(false)),
            },
        );
        drop(sessions);
        // External agents a restart of Maple cut short are recorded as such,
        // and the model hears of them with the task's next run.
        self.external_agents.reconcile(&session, &row.id).await;
        self.evict_idle_tasks(&row.id).await;
        Ok((session, switched))
    }

    async fn web_search_v2_enabled(&self) -> bool {
        self.host
            .is_feature_enabled(&self.user_id, super::WEB_SEARCH_V2_WORK_FLAG_KEY)
            .await
    }

    /// Give a session the core tools, their options and the permission
    /// extension, as a task and its Maple subagents share
    /// them. Returns the name of the shell tool it got.
    #[allow(clippy::too_many_arguments)]
    fn configure_core_session(
        &self,
        options: &mut AgentSessionOptions,
        permission: Arc<dyn pi_coding_agent::extensions::Extension>,
        ids: CoreSessionIds<'_>,
        search_path: Option<String>,
        switches: ToolSwitches,
        questions: Option<QuestionBroker>,
        web_search_v2: bool,
    ) -> Result<&'static str, String> {
        let model = options.model.as_ref().expect("the runtime selects a model");
        options.settings = self.settings();
        let mut tools = tools::task_tools(tools::TaskToolsFor {
            session_id: ids.task.to_owned(),
            // Keep UI-backed tools registered on shared sessions so
            // `set_tools_active` can toggle them per driving surface without
            // reloading the session.
            kind: TaskKind::Desktop,
            login_path: search_path,
            questions,
            web: self.api.clone(),
            web_search_v2,
            read_image: tools::ReadImageFor {
                session_id: ids.history.to_owned(),
                cwd: options.cwd.clone(),
                attachments: Arc::new(super::attachments::AgentAttachmentStore::new(
                    Arc::clone(self.store.store()),
                    self.store.account(),
                )),
                models: self.models.clone(),
                describe: !model.supports_images(),
            },
            switches,
        });
        tools.options.output_dir = Some(self.spill_output_dir(ids.history)?);
        options.tool_options = tools.options;
        options.builtin_tools = Some(tools.builtin);
        options.tools = tools.maple;
        options.extensions.push(tools.extension);
        options.extensions.push(permission);
        Ok(tools.shell)
    }

    /// The task's current model and the Maple catalog models a subagent may
    /// pick, formatted for `list_agent_providers`.
    pub(super) async fn subagent_model_summary(&self, session_id: &str) -> SubagentModelSummary {
        let current = self.session_model_id(session_id).await;
        let available = match self.thinking_catalog().await {
            Some(catalog) => format_selectable_models(&catalog, true),
            None => Vec::new(),
        };
        SubagentModelSummary { current, available }
    }

    /// Selectable Maple models and per-model effort levels for `list_agent_models`.
    pub(super) async fn subagent_provider_models(
        &self,
        session_id: &str,
        refresh: bool,
    ) -> Result<super::external_agents::models::ProviderModels, String> {
        let catalog = if refresh {
            self.api.model_catalog().await.map_err(|_| {
                "Maple's model catalog is unavailable. Omit `model` to use your current model."
                    .to_string()
            })?
        } else {
            self.thinking_catalog().await.ok_or_else(|| {
                "Maple's model catalog is unavailable. Omit `model` to use your current model."
                    .to_string()
            })?
        };
        let current = self.session_model_id(session_id).await;
        let selectable = super::catalog::selectable_catalog_models(&catalog);
        let models = selectable
            .into_iter()
            .filter_map(|id| catalog.data.iter().find(|model| model.id == id))
            .map(|model| {
                let (efforts, default_effort) = match catalog_entry(&catalog, &model.id) {
                    Some(entry) if entry.reasoning.is_some() => {
                        let pi_model = maple_model(&model.id, Some(&entry), None);
                        let levels = pi_model
                            .thinking_levels()
                            .into_iter()
                            .map(|level| level.as_str().to_string())
                            .collect::<Vec<_>>();
                        let default_effort = (!levels.is_empty()).then(|| {
                            recommended_thinking_level(&pi_model, Some(&entry))
                                .as_str()
                                .to_string()
                        });
                        (levels, default_effort)
                    }
                    _ => (Vec::new(), None),
                };
                super::external_agents::models::ProviderModel {
                    id: model.id.clone(),
                    name: subagent_model_display_name(model),
                    resolved_id: None,
                    description: None,
                    is_default: current.as_deref() == Some(model.id.as_str()),
                    efforts,
                    default_effort,
                }
            })
            .collect();
        Ok(super::external_agents::models::ProviderModels {
            models,
            default_effort: None,
        })
    }

    async fn session_model_id(&self, session_id: &str) -> Option<String> {
        match self.loaded_session(session_id).await {
            Some(session) => session.model().map(|model| model.id),
            None => self
                .external_agents
                .native_session(session_id)
                .await
                .and_then(|session| session.model())
                .map(|model| model.id),
        }
    }

    /// A Maple catalog model a subagent call names, with the thinking level
    /// its catalog entry recommends.
    pub(super) async fn subagent_model(&self, id: &str) -> Result<(Model, ThinkingLevel), String> {
        let catalog = self.api.model_catalog().await.map_err(|_| {
            "Maple's model catalog is unavailable. Omit model to use your current model."
                .to_string()
        })?;
        let selectable = super::catalog::selectable_catalog_models(&catalog);
        let entry = selectable
            .iter()
            .any(|allowed| allowed == id)
            .then(|| catalog_entry(&catalog, id))
            .flatten()
            .ok_or_else(|| {
                let available = format_selectable_models(&catalog, false);
                if available.is_empty() {
                    format!(
                        "Unknown Maple model '{id}'. No Maple models are available in the catalog. Omit model to use your current model."
                    )
                } else {
                    format!(
                        "Unknown Maple model '{id}'. Available Maple models: {}",
                        available.join(", ")
                    )
                }
            })?;
        let model = maple_model(id, Some(&entry), context_limit_override());
        let level = recommended_thinking_level(&model, Some(&entry));
        Ok((model, level))
    }

    /// Open a child's saved session with its current parent's resources and gate.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn subagent_session(
        &self,
        call: &super::external_agents::ExternalAgentCall,
        parent: &SubagentParent,
        child_id: &str,
        cwd: &Path,
        initial: Option<(Model, ThinkingLevel)>,
        permissions: super::external_agents::SubagentApprovalTarget,
        child_context: SubagentContext,
    ) -> Result<SubagentSession, String> {
        let store = Arc::clone(&self.store);
        let (parent_id, id, cwd_string) = (
            call.session_id.clone(),
            child_id.to_owned(),
            path_string(cwd),
        );
        let mut manager = tokio::task::spawn_blocking(move || {
            store.open_child_session(&parent_id, &id, &cwd_string)
        })
        .await
        .map_err(|error| format!("Failed to open Maple subagent history: {error}"))??;
        let model = if let Some((model, _)) = &initial {
            model.clone()
        } else if let Some((_, id)) = manager.projection().model {
            self.pi_model(&id, None, None).await
        } else {
            parent.session.model().ok_or("Parent task has no model")?
        };
        if let Some((_, level)) = &initial {
            manager.append_model_change(&model.provider, &model.id);
            manager.append_thinking_level_change(model.clamp_thinking_level(*level));
        }
        let mut options =
            AgentSessionOptions::new(cwd, APP_NAME, manager, self.attachment_models(child_id));
        options.models.register_models([model.clone()]);
        options.model = Some(model.clone());
        options.resources = self
            .resources(&path_string(&call.working_dir))
            .await
            .unwrap_or_default();
        let web_search_v2 = self.web_search_v2_enabled().await;
        let shell = self.configure_core_session(
            &mut options,
            permission_extension(
                call.permissions.clone(),
                Some(SubagentCalls {
                    target: permissions,
                    mcp: Arc::clone(&parent.mcp),
                }),
            ),
            CoreSessionIds {
                task: call.root_task_id(),
                history: child_id,
            },
            call.login_path.clone(),
            tool_switches(&self.host.paths, &self.user_id),
            None,
            web_search_v2,
        )?;
        let can_delegate = child_context.depth < child_context.max_depth;
        let child_providers = can_delegate.then(TaskProviders::default);
        if let Some(providers) = &child_providers {
            options
                .tools
                .extend(external_agent_tools(ExternalAgentToolsFor {
                    registry: Arc::clone(&self.external_agents),
                    session_id: child_id.to_owned(),
                    working_dir: cwd.to_path_buf(),
                    login_path: call.login_path.clone(),
                    providers: providers.clone(),
                    permissions: call.permissions.clone(),
                    subagent: child_context,
                }));
        }
        // The subagent calls the task's running MCP servers on the task's
        // own connections, so a stateful server sees its calls interleaved
        // with the task's and other subagents'; see `child_extension`.
        let active_tools = tools::ActiveToolsLock::default();
        options
            .extensions
            .push(parent.mcp.child_extension(active_tools.clone()));
        // Last, so every tool result in the subagent (including MCP and nested
        // subagents) passes through the unconditional text bound and spiller.
        let output_dir = options
            .tool_options
            .output_dir
            .clone()
            .expect("core session configures output_dir");
        options
            .extensions
            .push(tools::output_spill_extension(output_dir));
        options.settings.append_system_prompt.get_or_insert_with(String::new).push_str(
            "\n\nYou are a subagent working for another agent. Work from its briefing and finish with a concise report, including any questions or blockers for the calling agent.",
        );
        let session = AgentSession::new(options)
            .await
            .map_err(|error| format!("Failed to open the Maple subagent: {error}"))?;
        if let Some(providers) = &child_providers {
            sync_external_agent_tools(&session, providers, vec!["maple".to_string()]);
        }
        if let Some((_, level)) = initial {
            session.set_thinking_level(level).await;
        }
        Ok(SubagentSession {
            session,
            shell,
            active_tools,
        })
    }

    /// Give a Maple subagent's session the account's switches of Settings →
    /// Tools as they are now. A tool it was never given stays off. Read and
    /// applied under the lock a switch's change takes to reach the sessions,
    /// so an older reading never replaces a newer change.
    pub(super) async fn apply_tool_switches(
        &self,
        session: &AgentSession,
        shell: &'static str,
        active_tools: &tools::ActiveToolsLock,
    ) {
        let _sessions = self.sessions.lock().await;
        let switches = tool_switches(&self.host.paths, &self.user_id);
        let _active_tools = active_tools.hold();
        for switch in ToolSwitch::ALL {
            tools::set_tools_active(session, &switch.tool_names(shell), switches.enabled(switch));
        }
    }

    /// Bring a switch of Settings → Tools to every loaded task that
    /// registered its tools, as the account has the switch now. Only those
    /// tools change, from the task's next model request; see
    /// [`tools::set_tools_active`].
    pub(super) async fn apply_tool_switch(&self, switch: ToolSwitch) {
        let enabled = {
            let sessions = self.sessions.lock().await;
            // Read under the lock, as a session's build does: when changes
            // race, the last to get here applies the last one saved.
            let enabled = tool_switches(&self.host.paths, &self.user_id).enabled(switch);
            for task in sessions.values() {
                let active = enabled && task.surface_tools.allows_switch(switch);
                tools::set_tools_active(&task.session, &switch.tool_names(task.shell), active);
            }
            self.external_agents
                .set_subagent_tools(switch, enabled)
                .await;
            enabled
        };
        // Off means off: no interpreter, and no background work an earlier
        // cell left running, outlives the Python switch.
        if switch == ToolSwitch::Python
            && !enabled
            && let Some(python) = &self.python
        {
            python.discard_all(tools::SWITCHED_OFF_REASON).await;
        }
    }

    /// Move a session to `model`, as Pi's `setModel` does. A started task
    /// that switched to another model records a notice in its transcript,
    /// which is returned with its entry to show live.
    ///
    /// A switch to another model starts it at the level picked for it while
    /// the task waited for the switch, else at the level the catalog
    /// recommends for it, never at the previous model's level.
    async fn switch_model(
        &self,
        session: &AgentSession,
        row: &TaskRow,
        model: Model,
    ) -> Option<(String, AgentTimelineItem)> {
        let previous_id = session.model().map(|previous| previous.id);
        let previous_level = session.thinking_level();
        let changed = previous_id
            .as_deref()
            .is_none_or(|previous| previous != model.id);
        let model_id = model.id.clone();
        let has_pending_thinking = lock(&self.next_thinking).contains_key(&row.id);
        let catalog = if changed || has_pending_thinking {
            self.thinking_catalog().await
        } else {
            None
        };
        let is_fast_pair = changed
            && previous_id.as_deref().is_some_and(|prev| {
                catalog
                    .as_ref()
                    .is_some_and(|catalog| super::catalog_is_fast_pair(catalog, prev, &model_id))
            });
        let picked = lock(&self.next_thinking)
            .remove(&row.id)
            .filter(|(picked, _)| {
                picked == &model_id
                    || catalog.as_ref().is_some_and(|catalog| {
                        super::catalog_is_fast_pair(catalog, picked, &model_id)
                    })
            })
            .map(|(_, level)| model.clamp_thinking_level(level));
        let level = if changed {
            Some(match picked {
                Some(level) => level,
                None if is_fast_pair => model.clamp_thinking_level(previous_level),
                None => self.recommended_level(&model).await,
            })
        } else {
            picked
        };
        self.models.register_models([model.clone()]);
        session.set_model(model).await;
        let level = level?;
        session.set_thinking_level(level).await;
        if !changed || row.message_count == 0 {
            return None;
        }
        let (text, label) = if is_fast_pair {
            let fast_on = catalog
                .as_ref()
                .is_some_and(|catalog| super::catalog_is_fast_variant_entry(catalog, &model_id));
            if fast_on {
                (
                    "Fast mode on".to_string(),
                    AgentTimelineLabel {
                        kind: "fast-mode-on".into(),
                        name: None,
                        detail: None,
                    },
                )
            } else {
                (
                    "Fast mode off".to_string(),
                    AgentTimelineLabel {
                        kind: "fast-mode-off".into(),
                        name: None,
                        detail: None,
                    },
                )
            }
        } else {
            let model_name = self.model_label(&model_id).await;
            (
                format!("Switched to {model_name}"),
                AgentTimelineLabel {
                    kind: "model-switched".into(),
                    name: Some(model_name),
                    detail: None,
                },
            )
        };
        let id = format!("model-switch-{}", pi_ai::now_ms());
        session.extension_context().append_entry(
            MAPLE_NOTICE_ENTRY,
            Some(serde_json::json!({"id": id, "text": text, "label": label})),
        );
        let entry_id = session.with_session(|manager| {
            manager
                .branch()
                .iter()
                .rev()
                .find_map(|entry| match &entry.kind {
                    EntryKind::Custom {
                        custom_type,
                        data: Some(data),
                    } if custom_type == MAPLE_NOTICE_ENTRY
                        && data.get("id").and_then(serde_json::Value::as_str)
                            == Some(id.as_str()) =>
                    {
                        Some(entry.id.clone())
                    }
                    _ => None,
                })
        })?;
        let mut item = notice_item(id, "Agent notice", &text, pi_ai::now_ms());
        item.label = Some(label);
        Some((entry_id, item))
    }

    /// A model as the account's catalog offers it to tasks: `None` when the
    /// catalog does not offer it, or cannot be read.
    fn offered_model(&self) -> OfferedModel {
        let api = Arc::clone(&self.api);
        Arc::new(move |model_id: String| {
            let api = Arc::clone(&api);
            Box::pin(async move {
                let catalog = api.model_catalog().await.ok()?;
                if !super::catalog::selectable_catalog_models(&catalog).contains(&model_id) {
                    return None;
                }
                let entry = catalog_entry(&catalog, &model_id);
                Some(maple_model(
                    &model_id,
                    entry.as_ref(),
                    context_limit_override(),
                ))
            })
        })
    }

    /// The name the catalog shows for a model, or its id.
    async fn model_label(&self, model_id: &str) -> String {
        self.api
            .model_catalog()
            .await
            .ok()
            .and_then(|catalog| super::catalog_model_labels(&catalog).remove(model_id))
            .unwrap_or_else(|| model_id.to_string())
    }

    /// The cached catalog name for a model, or its id. Never waits on the
    /// network once the catalog has been fetched.
    pub(super) async fn cached_model_label(&self, model_id: &str) -> String {
        self.thinking_catalog()
            .await
            .and_then(|catalog| super::catalog_model_labels(&catalog).remove(model_id))
            .unwrap_or_else(|| model_id.to_string())
    }

    /// The skills, prompt templates and instruction files of a task in
    /// `cwd`, or `None` when they cannot be read.
    async fn resources(&self, cwd: &str) -> Option<Resources> {
        let (layout, user_id, cwd) = (
            self.host.paths.clone(),
            self.user_id.clone(),
            PathBuf::from(cwd),
        );
        let loaded =
            tokio::task::spawn_blocking(move || super::resources::load(&layout, &user_id, &cwd))
                .await
                .map_err(|error| error.to_string())
                .and_then(|loaded| loaded);
        match loaded {
            Ok(resources) => Some(resources),
            Err(error) => {
                log::warn!("Failed to read the task's skills and instructions: {error}");
                None
            }
        }
    }

    /// The settings of every session: Maple's retry budget, queued messages
    /// delivered together, and the host's opening instructions after Pi's
    /// own. A session's thinking level is set where it starts or switches
    /// models, from the catalog and the New Task pick.
    fn settings(&self) -> Settings {
        let appended = format!(
            "{}\n\n{} {}\n\n{}",
            tools::shell::GUIDANCE,
            crate::store::REPLY_PICTURES_GUIDANCE,
            crate::store::REPLY_FILE_LINKS_GUIDANCE,
            self.host.harness_instructions().trim()
        );
        Settings {
            retry: RETRY,
            // The transport times out a response that does not start or
            // stalls, with Maple's messages, so Pi's own timeout is off.
            http_idle_timeout_ms: Some(0),
            steering_mode: QueueMode::All,
            follow_up_mode: QueueMode::All,
            append_system_prompt: Some(appended).filter(|text| !text.is_empty()),
            ..Settings::default()
        }
    }

    /// Serve Maple's models with `stream` instead of the account's
    /// transport, for tests with a scripted provider.
    /// Answer permission checks with `classifier`, in place of System One.
    #[cfg(test)]
    pub(super) fn use_classifier(&self, classifier: Arc<dyn pi_ai::ClassifyFn>) {
        self.models
            .register_classifier_api(pi_ai::system_one::API, classifier);
    }

    #[cfg(test)]
    pub(super) fn use_stream_fn(&self, stream: Arc<dyn pi_ai::StreamFn>) {
        self.models.register_api(super::provider::MAPLE_API, stream);
    }

    #[cfg(test)]
    pub(super) async fn hold_loaded_sessions_for_test(&self) -> impl Send + '_ {
        self.sessions.lock().await
    }

    /// Retry pending source writes without changing the lifetime or ownership
    /// of any loaded context. A failure in one task does not skip the others.
    pub(super) async fn flush_loaded_sessions(&self) -> Result<(), String> {
        let sessions = self
            .sessions
            .lock()
            .await
            .values()
            .map(|task| task.session.clone())
            .collect::<Vec<_>>();
        let mut first_error = self.external_agents.flush_subagents().await.err();
        for session in sessions {
            if let Err(error) = flush_session(&session).await {
                first_error.get_or_insert(error);
            }
        }
        match first_error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Stop every run, end detached work and external agents, and close the
    /// loaded sessions.
    pub(super) async fn shutdown(&self) -> Result<(), String> {
        self.lifetime.cancel();
        self.runs.stop_all().await;
        self.external_agents
            .shutdown_all(EXTERNAL_AGENTS_SHUTDOWN)
            .await;
        let sessions = self
            .sessions
            .lock()
            .await
            .values()
            .map(|task| task.session.clone())
            .collect::<Vec<_>>();
        // Keep every LoadedTask in the map until every session has shut down and
        // its persistence retry succeeds. The host must retain this runtime on
        // failure and keep its ownership lock/key until a successful retry.
        futures_util::future::join_all(sessions.iter().map(AgentSession::shutdown)).await;
        if let Some(python) = &self.python {
            python.shutdown().await;
        }
        self.finish_shutdown().await
    }

    /// Discard a loaded task's Python scratchpad; its next call starts fresh
    /// and is told why.
    pub(super) async fn discard_python(&self, session_id: &str, reason: &str) {
        if let Some(python) = &self.python {
            python.discard(session_id, reason).await;
        }
    }

    /// Discard the Python scratchpads of a project's loaded tasks.
    pub(super) async fn discard_project_python(&self, project_root: &str) {
        if let Some(python) = &self.python {
            python
                .discard_project(Path::new(project_root), tools::PROJECT_REMOVED_REASON)
                .await;
        }
    }

    /// Finish saving an already-drained runtime without notifying extensions or
    /// stopping tools again. The service keeps this runtime non-runnable until
    /// every retained session is durable.
    pub(super) async fn finish_shutdown(&self) -> Result<(), String> {
        self.flush_loaded_sessions().await?;
        self.discard_drained_sessions().await;
        Ok(())
    }

    /// The service has awaited this runtime's drain, and an explicitly
    /// confirmed reset has committed or fenced the old generation for recovery.
    /// No second Pi shutdown fires.
    pub(super) async fn discard_drained_sessions(&self) {
        self.sessions.lock().await.clear();
        self.external_agents.clear_drained().await;
    }
}

/// A task's current model and selectable Maple catalog models for subagent
/// discovery.
#[derive(Default)]
pub(super) struct SubagentModelSummary {
    pub(super) current: Option<String>,
    pub(super) available: Vec<String>,
}

fn format_selectable_models(
    catalog: &maple_sdk::ModelCatalogResponse,
    include_efforts: bool,
) -> Vec<String> {
    let selectable = super::catalog::selectable_catalog_models(catalog);
    selectable
        .into_iter()
        .filter_map(|id| catalog.data.iter().find(|model| model.id == id))
        .map(|model| format_subagent_model(model, catalog, include_efforts))
        .collect()
}

fn subagent_model_display_name(model: &maple_sdk::CatalogModel) -> Option<String> {
    let short = model
        .short_name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty() && !name.eq_ignore_ascii_case(&model.id));
    let display = model.display_name.as_deref().map(str::trim).filter(|name| {
        !name.is_empty()
            && !name.eq_ignore_ascii_case(&model.id)
            && short.is_none_or(|short| !name.eq_ignore_ascii_case(short))
    });
    match (short, display) {
        (Some(short), Some(display)) => Some(format!("{short} / {display}")),
        (Some(name), None) | (None, Some(name)) => Some(name.to_string()),
        (None, None) => None,
    }
}

fn format_subagent_model(
    model: &maple_sdk::CatalogModel,
    catalog: &maple_sdk::ModelCatalogResponse,
    include_efforts: bool,
) -> String {
    let mut out = model.id.clone();
    if let Some(name) = subagent_model_display_name(model) {
        let _ = write!(out, " ({name})");
    }
    if include_efforts
        && let Some(entry) = catalog_entry(catalog, &model.id)
        && entry.reasoning.is_some()
    {
        let levels = maple_model(&model.id, Some(&entry), None)
            .thinking_levels()
            .into_iter()
            .map(ThinkingLevel::as_str)
            .collect::<Vec<_>>();
        if !levels.is_empty() {
            let _ = write!(out, " [effort: {}]", levels.join(", "));
        }
    }
    out
}

/// The sessions a core session's tools serve.
#[derive(Clone, Copy)]
struct CoreSessionIds<'a> {
    /// The task the session works for. Its commands get this ID as
    /// `AGENT_SESSION_ID`, so a subagent's commands name its task, as a CLI
    /// agent's do.
    task: &'a str,
    /// The session whose history keeps its spilled output and read images:
    /// the task's own, or a subagent's hidden child task, so deleting it
    /// collects them.
    history: &'a str,
}

fn context_limit_override() -> Option<u64> {
    std::env::var(CONTEXT_LIMIT_OVERRIDE_ENV)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .filter(|limit| *limit > 0)
}

/// SQLite runs off the async executor; the session mutex serializes the retry
/// against any final external append.
pub(super) async fn flush_session(session: &AgentSession) -> Result<(), String> {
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
