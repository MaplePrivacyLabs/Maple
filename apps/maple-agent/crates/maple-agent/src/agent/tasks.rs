//! Tasks: create, list, read, rename, settle, archive and delete.
//!
//! A task is an account-authorized row in the host-owned store and, once it
//! has run, an append-only Pi source tree with materialized history rows. Everything here works whether or not the account's runtime
//! runs, except creating a task, which starts in the runtime's project.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use icu_properties::{CodePointSetData, props::DefaultIgnorableCodePoint};

use super::config::{
    ensure_session_project_root_is_visible, load_project_config_inner, normalize_project_root,
    path_string,
};
use super::mcp::{
    normalize_mcp_servers, servers_for_new_task, servers_with_project_defaults, set_chosen_servers,
};
use super::runtime::AgentRuntime;
use super::store::{TaskKind, TaskRow};
use super::timeline::{MAX_AGENT_SESSION_TITLE_CHARS, merge_into};
use super::{
    AgentCreateSessionRequest, AgentRenameSessionRequest, AgentRewound, AgentRuntimeHandle,
    AgentServiceEvent, AgentSessionDetail, AgentSessionSummary,
    AgentSetSessionPermissionModeRequest, AgentSetSessionWebRequest, AgentTaskState,
    emit_agent_event,
};
use crate::maple_api::MapleApiSession;

/// The title of a task that has no prompt yet.
pub(super) const DEFAULT_AGENT_SESSION_TITLE: &str = "New task";
/// The title an ACP connection gives the tasks it creates.
pub(super) const ACP_SESSION_FALLBACK_TITLE: &str = "Maple ACP";
/// Why `/compact` did nothing: the history is all recent enough to keep.
pub const NOTHING_TO_COMPACT_ERROR: &str = "There is nothing to compact yet";
/// Why `/compact` refused to start: a manual compaction is already in progress.
pub const ALREADY_COMPACTING_ERROR: &str = "This task is already compacting";
/// Why a send or surface prompt was refused while manual `/compact` runs.
pub(super) const COMPACTING_BUSY_ERROR: &str =
    "This task is compacting; wait for it to finish before sending";
const HISTORY_PREPARATION_BUDGET: Duration = Duration::from_secs(5);
/// What a controller on an older build hears when it switches web access
/// for one task: it is one switch for all tasks now.
pub(crate) const WEB_SWITCH_MOVED: &str = "Web access is now one switch for all tasks, in Settings → Tools. Update Maple to change it there.";
const HISTORY_PREPARING: &str =
    "Maple is preparing this task's saved history. Try opening it again shortly.";
/// Why a rewind refused to start: a run, a manual compaction, another rewind,
/// or a background agent is active on the task.
pub const REWIND_BUSY_ERROR: &str =
    "This task is busy; stop it or wait for it to finish before rewinding";
/// Why a rewind refused to start: the task's kind cannot be rewound, like an
/// ACP task.
pub const REWIND_UNSUPPORTED_TASK_ERROR: &str = "This kind of task cannot be rewound";
/// Why a rewind refused: the named row is no longer this conversation's
/// prompt, whether its epoch went stale, the row hid, or it is not a user
/// message on the current path.
pub const REWIND_TARGET_CHANGED_ERROR: &str = "That prompt is no longer part of the conversation";
/// Why a rewind refused: the prompt is older than the latest compaction.
pub const REWIND_BEFORE_COMPACTION_ERROR: &str =
    "That prompt is from before the latest compaction and cannot be rewound to";
/// The entry type of the marker a rewind appends, so the move survives a
/// restart. Pi keeps custom entries out of the model's context.
const REWIND_ENTRY_TYPE: &str = "maple.rewind";

/// How a caller of the history preparation may pass the admission gate.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryAdmission {
    /// A caller that needs the task idle of runs, compactions and rewinds.
    Idle,
    /// The caller already holds the task's rewind slot, which excludes runs,
    /// compactions, deletes and unloads; only the store service must be open.
    Rewind,
}

/// A title from a task's first prompt: its text on one line, shortened.
pub(super) fn session_title_from_prompt(prompt: &str) -> String {
    let collapsed = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= MAX_AGENT_SESSION_TITLE_CHARS {
        return collapsed;
    }
    let mut title = collapsed
        .chars()
        .take(MAX_AGENT_SESSION_TITLE_CHARS - 1)
        .collect::<String>();
    title.truncate(title.trim_end().len());
    title.push('…');
    title
}

/// Whether a task still takes its title from its first prompt.
pub(super) fn names_from_prompt(row: &TaskRow) -> bool {
    row.message_count == 0
        && !row.title_user_set
        && (row.title == DEFAULT_AGENT_SESSION_TITLE || row.title == ACP_SESSION_FALLBACK_TITLE)
}

pub(super) fn normalize_user_provided_session_title(title: &str) -> Result<String, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("Agent task title cannot be empty".to_string());
    }
    if title
        .chars()
        .any(|character| character.is_control() || matches!(character, '\u{2028}' | '\u{2029}'))
    {
        return Err(
            "Agent task title must be a single line without control characters".to_string(),
        );
    }
    let default_ignorable = CodePointSetData::new::<DefaultIgnorableCodePoint>();
    if !title.chars().any(|character| {
        !character.is_whitespace()
            && !character.is_control()
            && !default_ignorable.contains(character)
    }) {
        return Err("Agent task title must contain visible characters".to_string());
    }
    if title.chars().count() > MAX_AGENT_SESSION_TITLE_CHARS {
        return Err(format!(
            "Agent task title must be {MAX_AGENT_SESSION_TITLE_CHARS} characters or fewer"
        ));
    }
    Ok(title.to_string())
}

fn session_id_argument(session_id: &str) -> Result<String, String> {
    let session_id = session_id.trim();
    if session_id.is_empty() {
        return Err("Agent task ID cannot be empty".to_string());
    }
    Ok(session_id.to_string())
}

impl AgentRuntimeHandle {
    #[cfg(feature = "acp")]
    pub(crate) fn user_id(&self) -> &str {
        &self.user_id
    }

    /// ACP captures a private immutable replay before writing any history.
    /// Raw SQLite access and every scratch lifetime remain owned by store/.
    #[cfg(feature = "acp")]
    pub(crate) fn history_replay_source(
        &self,
    ) -> Result<(crate::store::AccountId, Arc<crate::store::Store>), String> {
        self.verify_generation_now()?;
        let tasks = self.store()?;
        Ok((tasks.account(), Arc::clone(tasks.store())))
    }

    #[cfg(test)]
    pub(crate) fn test_persistence(
        &self,
    ) -> Result<(Arc<crate::store::Store>, crate::store::AccountId), String> {
        let tasks = self.store()?;
        Ok((Arc::clone(tasks.store()), tasks.account()))
    }

    /// Summary-only navigation. Readers never instantiate a Pi session or load
    /// source entries, task settings, or the cached context base.
    pub async fn list_tasks_page(
        &self,
        query: crate::store::NavigationTaskQuery,
        transport: crate::store::PageTransport,
    ) -> Result<crate::store::NavigationTaskPage, String> {
        self.verify_generation().await?;
        let tasks = self.store()?;
        tokio::task::spawn_blocking(move || {
            tasks
                .store()
                .list_task_summaries(tasks.account(), &query, transport)
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|_| "Task navigation worker failed".to_string())?
    }

    pub async fn task_summary(&self, task: String) -> Result<crate::store::TaskSummary, String> {
        self.verify_generation().await?;
        let tasks = self.store()?;
        tokio::task::spawn_blocking(move || {
            let mut reply = tasks
                .store()
                .get_task_summaries(tasks.account(), &[task], crate::store::PageTransport::Local)
                .map_err(|error| error.to_string())?;
            reply
                .tasks
                .pop()
                .ok_or_else(|| "The requested Agent task was not found".to_string())
        })
        .await
        .map_err(|_| "Task summary worker failed".to_string())?
    }

    pub async fn task_facts(&self, task: String) -> Result<crate::store::TaskFactsReply, String> {
        self.verify_generation().await?;
        let tasks = self.store()?;
        tokio::task::spawn_blocking(move || {
            tasks
                .store()
                .task_facts(tasks.account(), &task)
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|_| "Task facts worker failed".to_string())?
    }

    pub async fn open_task_page(
        &self,
        request: crate::store::OpenTaskPageRequest,
        transport: crate::store::PageTransport,
    ) -> Result<crate::store::OpenTaskPage, String> {
        self.ensure_task_history_ready(&request.task).await?;
        let tasks = self.store()?;
        tokio::task::spawn_blocking(move || {
            tasks
                .store()
                .open_task_page(tasks.account(), &request, transport)
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|_| "Task page worker failed".to_string())?
    }

    /// Migration deliberately removes obsolete derived history. Opening a task
    /// gives its existing bounded projector immediate work instead of showing a
    /// false empty conversation while it waits in the background queue. ACP uses
    /// this same boundary before capturing its immutable history replay.
    pub async fn ensure_task_history_ready(&self, task: &str) -> Result<(), String> {
        self.ensure_history_ready(task, HistoryAdmission::Idle)
            .await
    }

    /// Finish a pending transcript rebuild for a caller that already holds the
    /// task's rewind slot. The rewind guard excludes runs and compactions, so
    /// the history gate only has to keep the store service open.
    pub(super) async fn ensure_rewind_history_ready(&self, task: &str) -> Result<(), String> {
        self.ensure_history_ready(task, HistoryAdmission::Rewind)
            .await
    }

    async fn ensure_history_ready(
        &self,
        task: &str,
        admission: HistoryAdmission,
    ) -> Result<(), String> {
        self.verify_generation().await?;
        let handle = self.clone();
        let task = task.to_owned();
        let deadline = Instant::now() + HISTORY_PREPARATION_BUDGET;
        tokio::task::spawn_blocking(move || {
            handle.prepare_history_for_read(&task, deadline, admission)
        })
        .await
        .map_err(|_| "Task history preparation worker failed".to_string())?
    }

    pub(super) fn prepare_history_for_read(
        &self,
        task: &str,
        deadline: Instant,
        admission: HistoryAdmission,
    ) -> Result<(), String> {
        use crate::store::{RebuildProgress, StoreError};

        macro_rules! admit {
            ($state:expr, $account:expr, $task:expr, $action:expr) => {
                match admission {
                    HistoryAdmission::Idle => {
                        super::maintenance::while_task_idle($state, $account, $task, $action)
                    }
                    HistoryAdmission::Rewind => {
                        super::maintenance::while_task_open($state, $account, $task, $action)
                    }
                }
            };
        }

        let tasks = self.store()?;
        let store = tasks.store();
        let account = tasks.account();
        let state = &self.service.state;
        let preparing = |error: StoreError| match error {
            StoreError::Busy => HISTORY_PREPARING.to_string(),
            other => other.to_string(),
        };
        // The rewind hands the task back with its branch already moved, so a
        // pending epoch from that move must be drained here rather than left
        // to background maintenance; the plain open path keeps the cheaper
        // legacy-format check and lets the background worker do the rest.
        let needs_work = |store: &crate::store::Store, account: crate::store::AccountId| {
            let mut needed = store.history_needs_rebuild(account, task)?;
            if !needed && admission == HistoryAdmission::Rewind {
                needed = store.timeline_rebuild_pending(account, task)?;
            }
            Ok::<_, StoreError>(needed)
        };
        'readiness: loop {
            self.verify_generation_now()?;
            match needs_work(store, account) {
                Ok(false) => return Ok(()),
                Ok(true) => {}
                Err(StoreError::Busy) => {
                    self.retry_history_preparation(deadline)?;
                    continue;
                }
                Err(error) => return Err(preparing(error)),
            }
            if Instant::now() >= deadline {
                return Err(HISTORY_PREPARING.to_string());
            }
            let ticket = loop {
                let result = admit!(state, account, task, || {
                    self.verify_generation_now()
                        .map_err(|_| StoreError::NotFound)?;
                    // Completion can race the initial read or a Busy retry.
                    // Under admission, a finished task needs no new epoch.
                    if !needs_work(store, account)? {
                        return Ok(None);
                    }
                    store.begin_timeline_rebuild(account, task, false).map(Some)
                });
                match result {
                    Ok(Some(ticket)) => break ticket,
                    Ok(None) => return Ok(()),
                    Err(StoreError::Busy) => self.retry_history_preparation(deadline)?,
                    Err(error) => return Err(preparing(error)),
                }
            };
            let prepared = loop {
                match store.prepare_timeline_rebuild_before(&ticket, Some(deadline)) {
                    Ok(prepared) => break prepared,
                    Err(StoreError::Busy) => self.retry_history_preparation(deadline)?,
                    // Another explicit open or the background worker completed
                    // this epoch. Recheck instead of reporting a failed load.
                    Err(StoreError::Conflict) => continue 'readiness,
                    Err(error) => return Err(preparing(error)),
                }
            };
            loop {
                self.verify_generation_now()?;
                let chunk = match store.prepare_timeline_chunk_before(&prepared, Some(deadline)) {
                    Ok(chunk) => chunk,
                    Err(StoreError::Busy) => {
                        self.retry_history_preparation(deadline)?;
                        continue;
                    }
                    Err(StoreError::Conflict) => continue 'readiness,
                    Err(error) => return Err(preparing(error)),
                };
                loop {
                    let progress = admit!(state, account, task, || {
                        self.verify_generation_now()
                            .map_err(|_| StoreError::NotFound)?;
                        store.commit_timeline_chunk(&chunk, false)
                    });
                    match progress {
                        Ok(RebuildProgress::Pending { .. }) => break,
                        Ok(RebuildProgress::NeedsSnapshot) | Err(StoreError::Conflict) => {
                            continue 'readiness;
                        }
                        Ok(RebuildProgress::Replaced { epoch }) => {
                            // A rewind announces the replacement itself, after
                            // any inline rebuild and this drain are both done.
                            if matches!(admission, HistoryAdmission::Idle) {
                                emit_agent_event(
                                    &self.service.host.events,
                                    AgentServiceEvent::HistoryReplaced {
                                        user_id: self.user_id.to_string(),
                                        session_id: task.to_owned(),
                                        rows_epoch: epoch,
                                    },
                                );
                            }
                            return Ok(());
                        }
                        // Keep the encoded chunk while admission or the writer
                        // is busy. Commit still checks its source and cursor.
                        Err(StoreError::Busy) => self.retry_history_preparation(deadline)?,
                        Err(error) => return Err(preparing(error)),
                    }
                }
            }
        }
    }

    fn retry_history_preparation(&self, deadline: Instant) -> Result<(), String> {
        self.verify_generation_now()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(HISTORY_PREPARING.to_string());
        }
        // This runs only in the blocking worker, after all admission, writer
        // and read guards are released. Brief contention consumes the existing
        // budget rather than surfacing as an immediate failed task open.
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
        if Instant::now() >= deadline {
            return Err(HISTORY_PREPARING.to_string());
        }
        Ok(())
    }

    pub async fn history_forward_page(
        &self,
        request: crate::store::HistoryPageRequest,
        transport: crate::store::PageTransport,
    ) -> Result<crate::store::HistoryPage, String> {
        self.verify_generation().await?;
        let tasks = self.store()?;
        tokio::task::spawn_blocking(move || {
            tasks
                .store()
                .history_forward_page(tasks.account(), &request, transport)
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|_| "Task history worker failed".to_string())?
    }

    pub async fn history_before_page(
        &self,
        request: crate::store::HistoryPageRequest,
        transport: crate::store::PageTransport,
    ) -> Result<crate::store::HistoryPage, String> {
        self.verify_generation().await?;
        let tasks = self.store()?;
        tokio::task::spawn_blocking(move || {
            tasks
                .store()
                .history_before_page(tasks.account(), &request, transport)
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|_| "Task history worker failed".to_string())?
    }

    /// A per-replay bounded row cache. Keep it only while the caller is
    /// authorized; dropping it wipes reconstructed payload allocations.
    pub async fn history_row_reader(
        &self,
    ) -> Result<(crate::store::AccountId, crate::store::RowReader), String> {
        self.verify_generation().await?;
        let tasks = self.store()?;
        Ok((
            tasks.account(),
            crate::store::RowReader::new(Arc::clone(tasks.store())),
        ))
    }

    /// Create a task in the requested project, or the runtime's.
    pub async fn create_session(
        &self,
        request: Option<AgentCreateSessionRequest>,
    ) -> Result<AgentSessionDetail, String> {
        self.ensure_accepting_new_work()?;
        let runtime = self.runtime().await?;
        let request = request.unwrap_or(AgentCreateSessionRequest {
            project_root: None,
            title: None,
            model: None,
            context_limit: None,
            mcp_server_names: None,
        });
        let row = self
            .new_task_row(&runtime, request, TaskKind::Desktop)
            .await?;
        runtime.store.insert(&row)?;
        let summary = row.summary();
        emit_agent_event(
            &self.service.host.events,
            AgentServiceEvent::SessionCreated(summary.clone()),
        );
        Ok(AgentSessionDetail {
            timeline_revision: 0,
            session: summary,
            timeline: Vec::new(),
            mcp_errors: Vec::new(),
            queue: runtime.runs.queue_snapshot(&row.id),
        })
    }

    /// The row of a new task of `kind`, not recorded yet: in the requested
    /// project or the runtime's, on the requested model or the runtime's,
    /// with the servers it asks for or those on for new tasks. New desktop
    /// tasks snapshot Settings-enabled external agents; ACP-created tasks
    /// leave that choice unset.
    pub(super) async fn new_task_row(
        &self,
        runtime: &AgentRuntime,
        request: AgentCreateSessionRequest,
        kind: TaskKind,
    ) -> Result<TaskRow, String> {
        let root = match request.project_root.as_deref() {
            Some(path) if !path.trim().is_empty() => normalize_project_root(Path::new(path))?,
            _ => runtime.project_root(),
        };
        let (config, mcp_servers, external_agents) = {
            let _settings = self.lock_settings().await;
            self.verify_generation().await?;
            let config = load_project_config_inner(self.paths(), &self.user_id, &root)
                .map_err(|error| error.to_string())?;
            let mut servers = normalize_mcp_servers(config.mcp_servers.clone())?;
            if request.mcp_server_names.is_none() {
                servers =
                    servers_with_project_defaults(self.paths(), &self.user_id, &root, servers)?;
            }
            let chosen = servers_for_new_task(&servers, request.mcp_server_names.as_deref())?;
            let external_agents = if kind == TaskKind::Desktop {
                super::integrations::external_agents_on(self.paths(), &self.user_id)
            } else {
                Vec::new()
            };
            (config, chosen, external_agents)
        };
        ensure_session_project_root_is_visible(&root, &config.removed_project_roots)?;
        let fallback_title = match kind {
            TaskKind::Desktop => DEFAULT_AGENT_SESSION_TITLE,
            TaskKind::Acp => ACP_SESSION_FALLBACK_TITLE,
        };
        let title = request
            .title
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| fallback_title.to_string());
        let model = request.model.unwrap_or_else(|| runtime.model.clone());
        let mut row = TaskRow::new(
            pi_coding_agent::session::SessionManager::new_id(),
            title,
            path_string(&root),
            kind,
            Some(model),
            pi_ai::now_ms(),
        );
        set_chosen_servers(&mut row, mcp_servers);
        if kind == TaskKind::Desktop {
            super::external_agents::set_chosen_providers(&mut row, external_agents);
        }
        // Built-in CUA set up on this device is on for any new task when
        // the composer asks for it, or by the default for new tasks.
        if let Some(cua_on) = super::cua::choice_for_new_task(
            super::integrations::cua_default(self.paths(), &self.user_id),
            request.mcp_server_names.as_deref(),
        ) {
            super::cua::set_task_choice(&mut row, cua_on);
        }
        Ok(row)
    }

    /// The tasks, newest first, optionally only one project's.
    pub async fn list_sessions(
        &self,
        project_root: Option<String>,
    ) -> Result<Vec<AgentSessionSummary>, String> {
        self.verify_generation().await?;
        let root = project_root
            .as_deref()
            .filter(|value| !value.trim().is_empty())
            .map(|path| normalize_project_root(Path::new(path)).map(|root| path_string(&root)))
            .transpose()?;
        Ok(self
            .store()?
            .list(root.as_deref())?
            .iter()
            .filter(|row| super::surface::is_listed(row))
            .map(TaskRow::summary)
            .collect())
    }

    /// Select the model of a task's next run, at the same boundary that
    /// admits runs. A started task switches when that run starts.
    pub async fn set_task_model(
        &self,
        session_id: &str,
        model: &str,
    ) -> Result<AgentSessionSummary, String> {
        self.verify_generation().await?;
        let runtime = self.runtime().await?;
        let summary = runtime.runs.while_idle(session_id, || {
            runtime
                .store
                .update(session_id, |row| row.model = Some(model.into()))?
                .map(|row| row.summary())
                .ok_or_else(|| "Task was not found".into())
        })?;
        emit_agent_event(
            &runtime.host.events,
            AgentServiceEvent::SessionUpdated {
                session_id: session_id.into(),
                run_id: None,
                session: summary.clone(),
            },
        );
        Ok(summary)
    }

    /// A task's summary, transcript and queue.
    pub async fn load_session(&self, session_id: String) -> Result<AgentSessionDetail, String> {
        self.ensure_task_history_ready(&session_id).await?;
        let runtime = self.current_runtime().await?;
        let store = self.store()?;
        let row = store
            .get(&session_id)?
            .ok_or_else(|| format!("Failed to load Agent task: {session_id} was not found"))?;
        let (mut timeline, timeline_revision) = loop {
            let before = runtime
                .as_ref()
                .and_then(|runtime| runtime.runs.snapshot_marker(&session_id));
            // History reads use the committed projection regardless of whether
            // Pi is loaded. Viewing a task never builds its model context.
            let (history_store, history_id) = (Arc::clone(&store), session_id.clone());
            let mut timeline =
                tokio::task::spawn_blocking(move || history_store.timeline(&history_id))
                    .await
                    .map_err(|error| format!("Failed to load Agent task: {error}"))??;

            let (after, revision, live, has_more) = runtime
                .as_ref()
                .map(|runtime| {
                    runtime
                        .runs
                        .live_snapshot_page(&session_id, 500, 4 * 1024 * 1024)
                })
                .unwrap_or_default();
            if has_more {
                return Err(
                    "The active task exceeds the live replay limit; reload after its turn finishes"
                        .into(),
                );
            }
            if before != after {
                continue;
            }
            for item in live {
                merge_into(&mut timeline, item);
            }
            break (timeline, revision);
        };
        let queue = match &runtime {
            Some(runtime) => {
                // An external agent's turn in progress is on its row only
                // once it ends; until then the row is as the agent left it.
                for row in runtime.external_agents.live_rows(&session_id).await {
                    merge_into(&mut timeline, row);
                }
                if let Some(failure) = runtime.failures.get(&session_id) {
                    timeline.push(failure);
                }
                runtime.runs.queue_snapshot(&session_id)
            }
            None => super::AgentDesktopQueueSnapshot {
                revision: 0,
                items: Vec::new(),
            },
        };
        Ok(AgentSessionDetail {
            timeline_revision,
            session: row.summary(),
            timeline,
            mcp_errors: Vec::new(),
            queue,
        })
    }

    /// How many tokens of its model's context a task fills, as Pi counts
    /// them: the last reply's reported usage, plus an estimate of what came
    /// after it. `None` for a task with nothing in it yet.
    pub async fn session_context_tokens(&self, session_id: &str) -> Result<Option<u64>, String> {
        let runtime = self.current_runtime().await?;
        let loaded = match &runtime {
            Some(runtime) => runtime.loaded_session(session_id).await,
            None => None,
        };
        if let Some(session) = loaded {
            return Ok(session.context_usage().and_then(|usage| usage.tokens));
        }
        let store = self.store()?;
        if store.get(session_id)?.is_none() {
            return Err(format!("Failed to find Agent task {session_id}"));
        }
        let id = session_id.to_string();
        tokio::task::spawn_blocking(move || store.context_tokens(&id))
            .await
            .map_err(|error| format!("Failed to read the Agent task: {error}"))?
    }

    /// The task's current title, or `None` when it does not exist.
    pub async fn session_display_title(&self, session_id: &str) -> Result<Option<String>, String> {
        self.verify_generation().await?;
        Ok(self.store()?.get(session_id)?.map(|row| row.title))
    }

    /// Give a task the user's title. Generated titles never replace it.
    pub async fn rename_session(
        &self,
        maple_api_session: Arc<MapleApiSession>,
        request: AgentRenameSessionRequest,
    ) -> Result<AgentSessionSummary, String> {
        if maple_api_session.account_scope() != self.account_scope.as_ref() {
            return Err(
                "Maple API authentication belongs to a different signed-in account".to_string(),
            );
        }
        self.verify_generation().await?;
        self.ensure_accepting_new_work()?;
        let session_id = request.session_id.trim().to_string();
        if session_id.is_empty() {
            return Err("Agent task rename requires a task ID".to_string());
        }
        let title = normalize_user_provided_session_title(&request.title)?;
        // A rename is the signed-in user's: not once they signed out.
        let _signed_in = maple_api_session.active_lease().await?;
        let row = self
            .store()?
            .update_transactional(&session_id, |row| {
                row.title = title;
                row.title_user_set = true;
                true
            })?
            .map(|(row, _)| row)
            .ok_or_else(|| format!("Failed to rename Agent task: {session_id} was not found"))?;
        let summary = row.summary();
        emit_agent_event(
            &self.service.host.events,
            AgentServiceEvent::SessionUpdated {
                session_id,
                run_id: None,
                session: summary.clone(),
            },
        );
        Ok(summary)
    }

    /// Move a task between active, settled and archived. A running task can
    /// only be made active.
    pub async fn set_session_state(
        &self,
        session_id: String,
        state: AgentTaskState,
    ) -> Result<AgentSessionSummary, String> {
        self.ensure_accepting_new_work()?;
        let session_id = session_id_argument(&session_id)?;
        let runtime = self.current_runtime().await?;
        self.verify_generation().await?;
        let store = self.store()?;
        let task = session_id.clone();
        let archived = runtime
            .clone()
            .filter(|_| state == AgentTaskState::Archived);
        let summary = tokio::task::spawn_blocking(move || {
            let action = || {
                store
                    .update_transactional(&task, |row| {
                        row.state = state;
                        true
                    })?
                    .map(|(row, _)| row.summary())
                    .ok_or_else(|| format!("Failed to load Agent task: {task} was not found"))
            };
            if state != AgentTaskState::Active
                && let Some(runtime) = runtime
            {
                runtime
                    .maintenance_while_idle(&task, action)
                    .map_err(|error| {
                        if error == "The task is running; its model cannot change" {
                            "Stop the running agent before changing this task's state".to_owned()
                        } else {
                            error
                        }
                    })
            } else {
                action()
            }
        })
        .await
        .map_err(|_| "Task state worker did not complete".to_owned())??;
        if let Some(runtime) = archived {
            runtime
                .discard_python(&session_id, super::tools::ARCHIVED_REASON)
                .await;
        }
        emit_agent_event(
            &self.service.host.events,
            AgentServiceEvent::SessionUpdated {
                session_id,
                run_id: None,
                session: summary.clone(),
            },
        );
        Ok(summary)
    }

    /// Explicitly archive every task before hiding its project. Each scan and
    /// write batch is bounded; normal and autonomous run admission share the
    /// final check for every batch. A retry resumes already completed progress.
    pub async fn archive_project_root(
        &self,
        path: String,
        fallback: Option<String>,
    ) -> Result<(), String> {
        self.verify_generation().await?;
        self.ensure_accepting_new_work()?;
        let path = path.trim().to_owned();
        if !super::config::structurally_valid_project_root(&path) {
            return Err("Project path must be an absolute folder path".into());
        }
        let _lifecycle = self.service.state.lifecycle.lock().await;
        let runtime = self.current_runtime().await?;
        if let Some(runtime) = &runtime {
            runtime.maintenance_while_all_idle(|| Ok(()))?;
        }
        let tasks = self.store()?;
        let mut total = 0usize;
        for _ in 0..3 {
            let mut cursor = None;
            let mut changed = 0usize;
            loop {
                self.verify_generation().await?;
                self.ensure_accepting_new_work()?;
                let (tasks, path, after, guard, events) = (
                    tasks.clone(),
                    path.clone(),
                    cursor,
                    runtime.clone(),
                    self.service.host.events.clone(),
                );
                let result = tokio::task::spawn_blocking(move || {
                    let batch = tasks
                        .store()
                        .archive_project_candidates(tasks.account(), &path, after.as_ref(), 200)
                        .map_err(|error| error.to_string())?;
                    let action = || {
                        let mut count = 0;
                        for task in batch.task_ids {
                            if let Some((row, _)) = tasks.update_transactional(&task, |row| {
                                row.state = AgentTaskState::Archived;
                                true
                            })? {
                                emit_agent_event(
                                    &events,
                                    AgentServiceEvent::SessionUpdated {
                                        session_id: task,
                                        run_id: None,
                                        session: row.summary(),
                                    },
                                );
                                count += 1;
                            }
                        }
                        Ok::<_, String>((batch.next, count))
                    };
                    if let Some(runtime) = guard {
                        runtime.maintenance_while_all_idle(action)
                    } else {
                        action()
                    }
                })
                .await
                .map_err(|_| "Project archive worker did not complete".to_owned())?;
                let (next,count)=result.map_err(|error|format!("Project archive stopped after {total} tasks: {error}. Retry after agents are idle."))?;
                total += count;
                changed += count;
                cursor = next;
                if cursor.is_none() {
                    break;
                }
                tokio::task::yield_now().await;
            }
            if changed == 0 {
                self.remove_project_root(path, fallback).await?;
                return Ok(());
            }
        }
        Err(format!(
            "Project changed while archiving. {total} tasks were archived; retry to finish."
        ))
    }

    /// Refuse the per-task web switch that a controller on an older build
    /// still sends. Every task follows the web switch of Settings → Tools,
    /// so saving a flag no tool follows would let that controller show web
    /// access as off while the tools stay on. Its chip returns to the task's
    /// state and shows why.
    pub async fn set_session_web_enabled(
        &self,
        _request: AgentSetSessionWebRequest,
    ) -> Result<AgentSessionSummary, String> {
        Err(WEB_SWITCH_MOVED.into())
    }

    /// Current opaque incarnation token of this account's open store.
    pub fn store_incarnation(&self) -> Result<String, String> {
        Ok(self.store()?.incarnation())
    }

    /// Update a task's configuration resource under uniform Strict Optimistic
    /// Concurrency. Takes neither `service.state.lifecycle` nor
    /// `runtime.sessions`, and executes the commit, bypass-turn invalidation,
    /// and `SessionUpdated` broadcast inside a host-owned task so caller
    /// cancellation never leaves persisted state, live enforcement, and event
    /// subscribers out of sync.
    pub async fn update_task_settings(
        &self,
        request: super::AgentUpdateTaskSettingsRequest,
    ) -> Result<super::AgentUpdateTaskSettingsResult, String> {
        self.verify_generation().await?;
        self.ensure_accepting_new_work()?;
        let session_id = session_id_argument(&request.session_id)?;
        let request = super::AgentUpdateTaskSettingsRequest {
            session_id: session_id.clone(),
            ..request
        };
        let store = self.store()?;
        let handle = self.clone();
        tokio::spawn(async move {
            let result = store.update_task_settings(request).await?;
            if let super::AgentUpdateTaskSettingsResult::Applied {
                ref snapshot,
                ref session,
            } = result
            {
                if snapshot.settings.permission_mode != super::AgentPermissionMode::FullAccess
                    && let Ok(Some(runtime)) = handle.current_runtime().await
                {
                    runtime
                        .external_agents
                        .invalidate_bypass_turns(&session_id)
                        .await;
                }
                emit_agent_event(
                    &handle.service.host.events,
                    AgentServiceEvent::SessionUpdated {
                        session_id,
                        run_id: None,
                        session: session.clone(),
                    },
                );
            }
            Ok::<_, String>(result)
        })
        .await
        .map_err(|error| format!("Task settings update did not complete: {error}"))?
    }

    /// Resolve an uncertain (timed-out or disconnected) task settings write via
    /// conditional revision retirement. If `(expected_incarnation,
    /// lost_base_revision)` still matches the task's stored revision, the host
    /// advances `configRevision` by one without changing settings so any
    /// delayed write fails Strict CAS.
    pub async fn resolve_task_settings_change(
        &self,
        request: super::AgentResolveTaskSettingsRequest,
    ) -> Result<super::AgentResolveTaskSettingsResult, String> {
        self.verify_generation().await?;
        self.ensure_accepting_new_work()?;
        let session_id = session_id_argument(&request.session_id)?;
        let request = super::AgentResolveTaskSettingsRequest {
            session_id: session_id.clone(),
            ..request
        };
        let store = self.store()?;
        let handle = self.clone();
        tokio::spawn(async move {
            let result = store.resolve_task_settings_change(request).await?;
            if result.retired {
                emit_agent_event(
                    &handle.service.host.events,
                    AgentServiceEvent::SessionUpdated {
                        session_id,
                        run_id: None,
                        session: result.session.clone(),
                    },
                );
            }
            Ok::<_, String>(result)
        })
        .await
        .map_err(|error| format!("Task settings resolution did not complete: {error}"))?
    }

    /// Set what a task may do without asking, from its next tool call.
    /// Legacy local setter; routes through `TaskGate` and increments
    /// `configRevision` so Strict CAS callers stay coherent.
    pub async fn set_session_permission_mode(
        &self,
        request: AgentSetSessionPermissionModeRequest,
    ) -> Result<AgentSessionSummary, String> {
        self.verify_generation().await?;
        self.ensure_accepting_new_work()?;
        let session_id = session_id_argument(&request.session_id)?;
        let store = self.store()?;
        let handle = self.clone();
        tokio::spawn(async move {
            let row = store
                .set_permission_mode_unconditional(session_id.clone(), request.mode)
                .await?;
            if request.mode != super::AgentPermissionMode::FullAccess
                && let Ok(Some(runtime)) = handle.current_runtime().await
            {
                runtime
                    .external_agents
                    .invalidate_bypass_turns(&session_id)
                    .await;
            }
            // Every window showing the task follows, here and on paired computers.
            let summary = row.summary();
            emit_agent_event(
                &handle.service.host.events,
                AgentServiceEvent::SessionUpdated {
                    session_id,
                    run_id: None,
                    session: summary.clone(),
                },
            );
            Ok::<_, String>(summary)
        })
        .await
        .map_err(|error| format!("Task permission update did not complete: {error}"))?
    }

    /// Delete a task, its history and its attachments. Refused while it runs.
    pub async fn delete_session(&self, session_id: String) -> Result<(), String> {
        self.ensure_accepting_new_work()?;
        let session_id = session_id_argument(&session_id)?;
        let runtime = self.current_runtime().await?;
        if let Some(runtime) = &runtime {
            if runtime.runs.is_busy(&session_id) {
                return Err(if runtime.runs.is_running(&session_id) {
                    "Stop the running agent before deleting this task".to_string()
                } else {
                    "Wait for the compaction or rewind to finish before deleting this task"
                        .to_string()
                });
            }
            runtime.unload_task(&session_id).await?;
            // Its external agents end with it, before its history goes.
            runtime.external_agents.shutdown_session(&session_id).await;
            runtime.runs.clear_queue(&session_id);
            runtime.failures.clear(&session_id);
        }
        let store = self.store()?;
        let delete_id = session_id.clone();
        let service = self.service.clone();
        let scope = Arc::clone(&self.account_scope);
        let generation = self.generation;
        let deleted = tokio::task::spawn_blocking(move || {
            // Re-read the current runtime under the service lifecycle gate.
            // A run can register while async unload/extension shutdown waits;
            // only the same admission lock may grant the final durable hide.
            super::maintenance::while_task_idle(&service.state, store.account(), &delete_id, || {
                Ok(if service.generation(&scope) != generation {
                    Err("Agent Mode data changed while this operation was waiting".to_string())
                } else {
                    store.delete(&delete_id)
                })
            }).map_err(|error| match error {
                crate::store::StoreError::Busy => "The task became active while deletion was waiting. Stop its work and try again.".to_string(),
                other => other.to_string(),
            })?
        })
            .await
            .map_err(|error| format!("Failed to delete the Agent task: {error}"))??;
        if !deleted {
            return Err(format!("Failed to find Agent task {session_id}"));
        }
        Ok(())
    }

    /// ACP's protocol-native images enter the same file store as desktop
    /// imports and remote streams. Sending subsequently uses committed IDs.
    pub async fn import_image_attachments(
        &self,
        session_id: String,
        images: Vec<super::AgentImageUpload>,
    ) -> Result<Vec<super::AgentAttachment>, String> {
        self.verify_generation().await?;
        let tasks = self.store()?;
        if tasks.get(&session_id)?.is_none() {
            return Err(format!("Failed to find Agent task {session_id}"));
        }
        let attachments = super::attachments::AgentAttachmentStore::new(
            Arc::clone(tasks.store()),
            tasks.account(),
        );
        tokio::task::spawn_blocking(move || attachments.store_uploads(&session_id, &images))
            .await
            .map_err(|error| format!("Attachment import failed: {error}"))?
    }

    /// Raw bytes of a stored image attachment, for display.
    pub async fn read_image_attachment(
        &self,
        session_id: String,
        attachment_id: String,
    ) -> Result<Vec<u8>, String> {
        self.verify_generation().await?;
        if self.store()?.get(&session_id)?.is_none() {
            return Err(format!("Failed to find Agent task {session_id}"));
        }
        let tasks = self.store()?;
        let attachments = super::attachments::AgentAttachmentStore::new(
            Arc::clone(tasks.store()),
            tasks.account(),
        );
        tokio::task::spawn_blocking(move || attachments.read(&session_id, &attachment_id))
            .await
            .map_err(|error| format!("Agent image attachment task failed: {error}"))?
    }

    /// Compact a task's history now (`/compact`). Registered in the shared
    /// task scheduler so concurrent sends, deletes, unloads, and second
    /// compactions are excluded atomically, and broadcast via `RuntimeStatus`.
    pub async fn compact_session(&self, session_id: String) -> Result<(), String> {
        self.ensure_accepting_new_work()?;
        let runtime = self.runtime().await?;
        let guard = runtime.begin_manual_compaction(&session_id)?;
        let row = runtime
            .store
            .get(&session_id)?
            .ok_or_else(|| format!("Failed to find Agent task {session_id}"))?;
        let session = match runtime.loaded_session(&session_id).await {
            Some(session) => session,
            None => {
                let model_id = row.model.clone().unwrap_or_else(|| runtime.model.clone());
                let model = runtime.pi_model(&model_id, None, None).await;
                runtime.task_session(&row, model).await?
            }
        };
        guard.attach_session(session.clone());
        match super::runs::until_stopped(&session, guard.stopped(), session.compact(None)).await {
            Ok(_) => {}
            Err(pi_coding_agent::AgentSessionError::NothingToCompact) => {
                return Err(NOTHING_TO_COMPACT_ERROR.to_string());
            }
            Err(_) if guard.stopped().is_cancelled() => {
                return Err("Compaction was cancelled".to_string());
            }
            Err(error) => return Err(format!("Compaction failed: {error}")),
        }
        let facts = session.with_session(super::store::SessionFacts::of);
        if let Some(row) = runtime.store.refresh_caches(&session_id, &facts)? {
            emit_agent_event(
                &self.service.host.events,
                AgentServiceEvent::SessionUpdated {
                    session_id,
                    run_id: None,
                    session: row.summary(),
                },
            );
        }
        drop(guard);
        Ok(())
    }

    /// Rewind a task to just before one of its prompts: the prompt and every
    /// turn after it leave the conversation, and the prompt's text comes back
    /// so the caller can offer it up for editing. The prompt must be one sent
    /// after the task's latest compaction; anything else is refused, and a
    /// task with a run, a compaction, another rewind or a background agent is
    /// refused before anything is read or written. The removed turns stay in
    /// the store, out of the transcript and the model's context.
    pub async fn rewind_session(
        &self,
        session_id: String,
        rows_epoch: i64,
        row_seq: i64,
    ) -> Result<AgentRewound, String> {
        use pi_ai::Message;
        use pi_coding_agent::session::EntryKind;
        use pi_coding_agent::{SessionMessage, TreeNavigation};

        self.ensure_accepting_new_work()?;
        let runtime = self.runtime().await?;
        let row = runtime
            .store
            .get(&session_id)?
            .ok_or_else(|| format!("Failed to find Agent task {session_id}"))?;
        if row.kind == TaskKind::Acp {
            return Err(REWIND_UNSUPPORTED_TASK_ERROR.to_string());
        }
        runtime
            .external_agents
            .while_session_idle(&session_id, || Ok(()))
            .map_err(|_| REWIND_BUSY_ERROR.to_string())?;
        let guard = runtime.begin_rewind(&session_id)?;
        let store = self.store()?;
        let target = store
            .store()
            .row_entry(store.account(), &session_id, rows_epoch, row_seq)
            .map_err(|error| match error {
                crate::store::StoreError::NotFound
                | crate::store::StoreError::EpochChanged
                | crate::store::StoreError::InvalidInput => REWIND_TARGET_CHANGED_ERROR.to_string(),
                other => {
                    log::warn!("A rewind could not read the task's folded rows: {other}");
                    "The rewind failed".to_string()
                }
            })?;
        let entry_id = target.entry_id;
        let session = match runtime.loaded_session(&session_id).await {
            Some(session) => session,
            None => {
                let model_id = row.model.clone().unwrap_or_else(|| runtime.model.clone());
                let model = runtime.pi_model(&model_id, None, None).await;
                runtime.task_session(&row, model).await?
            }
        };
        guard.attach_session(session.clone());
        let before = session.with_session(|manager| {
            let branch = manager.branch();
            let Some(index) = branch.iter().position(|entry| entry.id == entry_id) else {
                // A session loaded from the store starts at the latest
                // compaction's first kept entry, so an older prompt is
                // missing from it rather than followed by the compaction.
                if target.before_context_start {
                    return Err(REWIND_BEFORE_COMPACTION_ERROR);
                }
                return Err(REWIND_TARGET_CHANGED_ERROR);
            };
            if !matches!(
                &branch[index].kind,
                EntryKind::Message {
                    message: SessionMessage::Llm(Message::User(_))
                }
            ) {
                return Err(REWIND_TARGET_CHANGED_ERROR);
            }
            if branch[index + 1..]
                .iter()
                .any(|entry| matches!(entry.kind, EntryKind::Compaction { .. }))
            {
                return Err(REWIND_BEFORE_COMPACTION_ERROR);
            }
            Ok(manager.leaf_id().map(str::to_owned))
        })?;
        let model = session.model();
        let thinking_level = session.thinking_level();
        // Pi treats a move to the leaf as a no-op, which would leave the
        // marker as a child of the prompt it removes. Such a conversation
        // has nothing before the prompt to rewind to.
        if before.as_deref() == Some(entry_id.as_str()) {
            return Err("The rewind failed".to_string());
        }
        let moved = match session
            .navigate_tree(&entry_id, TreeNavigation::default())
            .await
        {
            Ok(moved) => moved,
            Err(pi_coding_agent::AgentSessionError::Busy) => {
                return Err(REWIND_BUSY_ERROR.to_string());
            }
            Err(pi_coding_agent::AgentSessionError::Session(
                pi_coding_agent::session::SessionError::NotFound(_)
                | pi_coding_agent::session::SessionError::NotOnBranch(_),
            )) => return Err(REWIND_TARGET_CHANGED_ERROR.to_string()),
            Err(_) => {
                log::warn!("A rewind failed unexpectedly");
                return Err("The rewind failed".to_string());
            }
        };
        let Some(prompt) = moved.editor_text else {
            // A user-message target always yields its text, so this cannot
            // happen after the checks above; refusing keeps the marker from
            // landing inside the removed region if it ever does.
            log::warn!("A rewind produced no prompt text");
            return Err("The rewind failed".to_string());
        };
        let epoch_before_marker = store
            .store()
            .task_history_stamp(store.account(), &session_id)
            .map(|stamp| stamp.rows_epoch)
            .ok();
        session.extension_context().append_entry(
            REWIND_ENTRY_TYPE,
            Some(serde_json::json!({ "target": entry_id, "from": before })),
        );
        // Model and thinking level follow the conversation's path in Pi: the
        // branch the rewind lands on carries the choices the prompt ran
        // with, and the store caches both from the branch. Compare the
        // branch's projection with what the task was on and set anything
        // back through the ordinary append path, so the change is saved as
        // ordinary entries.
        let branch_model = session.with_session(|manager| manager.projection().model);
        let model_changed = match (&branch_model, &model) {
            (Some((provider, id)), Some(model)) => provider != &model.provider || id != &model.id,
            (None, Some(_)) => true,
            _ => false,
        };
        if model_changed && let Some(model) = model {
            session.set_model(model).await;
        }
        let branch_level = session.with_session(|manager| manager.projection().thinking_level);
        if branch_level != thinking_level {
            // Pi records a level change only when the agent's level moves,
            // and a rewind does not move it, so a direct call can no-op and
            // leave the branch without the level. Step through another level
            // so the branch carries the choice like an ordinary change.
            let aside = if thinking_level == pi_ai::ThinkingLevel::Off {
                pi_ai::ThinkingLevel::Minimal
            } else {
                pi_ai::ThinkingLevel::Off
            };
            session.set_thinking_level(aside).await;
            session.set_thinking_level(thinking_level).await;
        }
        super::runtime::flush_session(&session).await?;
        // A branch move rebuilds the transcript rows, either inline inside
        // the append or as a pending epoch the read-side drain installs.
        // Drain anything pending and announce the replacement exactly once,
        // whether the rebuild happened inline or here.
        // The rewind itself already happened; a drain failure must not turn
        // it into an error the caller would read as "nothing changed".
        // Background maintenance still picks the epoch up and announces it.
        if let Err(error) = self.ensure_rewind_history_ready(&session_id).await {
            log::warn!("A rewound task's transcript was not rebuilt inline: {error}");
        }
        match store
            .store()
            .task_history_stamp(store.account(), &session_id)
        {
            Ok(stamp) if Some(stamp.rows_epoch) != epoch_before_marker => {
                emit_agent_event(
                    &self.service.host.events,
                    AgentServiceEvent::HistoryReplaced {
                        user_id: self.user_id.to_string(),
                        session_id: session_id.clone(),
                        rows_epoch: stamp.rows_epoch,
                    },
                );
            }
            Ok(_) => {}
            Err(error) => {
                log::warn!("A rewind could not read the task's epoch stamp: {error}");
            }
        }
        let facts = session.with_session(super::store::SessionFacts::of);
        match runtime.store.refresh_caches(&session_id, &facts) {
            Ok(Some(row)) => {
                emit_agent_event(
                    &self.service.host.events,
                    AgentServiceEvent::SessionUpdated {
                        session_id: session_id.clone(),
                        run_id: None,
                        session: row.summary(),
                    },
                );
            }
            Ok(None) => {}
            Err(error) => {
                log::warn!("A rewound task's summary could not be re-read: {error}");
            }
        }
        drop(guard);
        let text = match super::attachments::split_attachment_prompt(&prompt) {
            Some((typed, _)) => typed,
            None => prompt,
        };
        Ok(AgentRewound { text })
    }
}

#[cfg(test)]
mod tests;
