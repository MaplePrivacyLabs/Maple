//! One foreground turn in a Maple session, with the same transcript
//! projection and task lifetime as a delegated CLI turn.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use pi_agent_core::{AgentEvent, AgentToolResult};
use pi_ai::{AssistantMessageEvent, Content, Message, ThinkingLevel};
use pi_coding_agent::messages::SessionMessage;
use pi_coding_agent::{AgentSession, AgentSessionEvent, PromptOptions};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::owner::AgentInfo;
use super::{
    ACTIVITY_KEY, AGENT_START_TOOL, AgentStartParams, CatalogEntry, ExternalAgentActivity,
    ExternalAgentCall, ExternalAgentRegistry, FileChangeEntry, LIVE_ROW_INTERVAL,
    MAX_AGENTS_PER_SESSION, MAX_RESULT_TEXT_CHARS, NOTICE_RESULT_KEY, NOTICE_ROW_KEY,
    TURN_END_ENTRY, TodoEntry, activity_result, activity_row_item, external_run_id,
    first_line_label, latest_activity_label, lock, render_activity, subagent_row_id, tail_bounded,
    unix_ms,
};
use crate::agent::{
    AgentLiveRowIdentity, AgentSubagent, AgentTimelineItem, ExternalAgentRef,
    runs::next_timeline_revision, runtime::AgentRuntime,
};

impl ExternalAgentRegistry {
    pub(super) async fn start_native(
        &self,
        call: ExternalAgentCall,
        params: AgentStartParams,
        entry: &'static CatalogEntry,
        prompt: String,
        cwd: PathBuf,
    ) -> Result<AgentToolResult, String> {
        if params.background {
            return Err(format!(
                "Maple subagents only support foreground {AGENT_START_TOOL} calls."
            ));
        }
        let runtime = self.host.runtime.upgrade().ok_or("Agent runtime stopped")?;
        let (parent, child) = tokio::select! {
            result = prepare(&runtime, &call, &params, &cwd) => result?,
            () = call.cancel_token.cancelled() => return Err("Maple subagent start cancelled.".into()),
            () = self.host.lifetime.cancelled() => return Err("Agent runtime stopped".into()),
        };
        let row_id = call
            .row_id
            .ok_or("Maple subagent is missing its tool row")?;
        let agent = {
            let mut sessions = self.sessions.lock().await;
            if call.cancel_token.is_cancelled() || self.host.lifetime.is_cancelled() {
                return Err("Maple subagent start cancelled.".into());
            }
            let session = sessions.entry(call.session_id.clone()).or_default();
            if session.agents.len() + session.native.len() >= MAX_AGENTS_PER_SESSION {
                return Err(format!(
                    "This task already has {MAX_AGENTS_PER_SESSION} external agents."
                ));
            }
            let agent_id = format!(
                "{}-{}",
                entry.id,
                self.next_agent.fetch_add(1, Ordering::Relaxed)
            );
            let info = AgentInfo {
                entry,
                agent_id: agent_id.clone(),
                provider: entry.id.clone(),
                session_id: call.session_id.clone(),
                task: first_line_label(&prompt),
                cwd,
                started: Instant::now(),
                cancel: self.host.lifetime.child_token(),
                host: self.host.clone(),
            };
            let agent = Arc::new(NativeAgent::new(info, row_id));
            session.native.insert(agent_id, agent.clone());
            agent
        };
        // A dropped caller still stops the child. The owner waits for Pi to
        // settle so tool cleanup (including approval withdrawal) can finish.
        let caller = call.cancel_token.child_token();
        let _caller = caller.clone().drop_guard();
        let registry = Arc::clone(&runtime.external_agents);
        let working = self.admission.enter(&call.session_id);
        tokio::spawn(async move {
            let _done = agent.done.clone().drop_guard();
            let result = agent.run(child, &parent, &prompt, caller).await;
            if let Some(session) = registry
                .sessions
                .lock()
                .await
                .get_mut(&agent.info.session_id)
            {
                session.native.remove(&agent.info.agent_id);
            }
            drop(working);
            result
        })
        .await
        .map_err(|error| format!("Maple subagent owner failed: {error}"))
    }
}

async fn prepare(
    runtime: &AgentRuntime,
    call: &ExternalAgentCall,
    params: &AgentStartParams,
    cwd: &Path,
) -> Result<(AgentSession, AgentSession), String> {
    let parent = runtime
        .loaded_session(&call.session_id)
        .await
        .ok_or("Parent task is closed")?;
    let (model, default_level) = if let Some(id) = params.model.as_deref() {
        runtime.subagent_model(id.trim()).await?
    } else {
        (
            parent.model().ok_or("Parent task has no model")?,
            parent.thinking_level(),
        )
    };
    let level = match params.effort.as_deref() {
        Some(effort) => ThinkingLevel::parse(effort.trim())
            .ok_or_else(|| format!("Unknown Maple thinking level '{effort}'."))?,
        None => default_level,
    };
    let level = model.clamp_thinking_level(level);
    let child = runtime.subagent_session(call, cwd, model, level).await?;
    Ok((parent, child))
}

pub(super) struct NativeAgent {
    pub(super) info: AgentInfo,
    pub(super) done: CancellationToken,
    row_id: String,
    view: Mutex<NativeView>,
}

struct NativeView {
    activity: ExternalAgentActivity,
    revision: u64,
    last_update: Option<Instant>,
    streaming_text: bool,
    reply_error: Option<String>,
    tool_args: HashMap<String, Value>,
}

impl NativeAgent {
    fn new(info: AgentInfo, row_id: String) -> Self {
        let activity = ExternalAgentActivity {
            provider: info.provider.clone(),
            agent_id: info.agent_id.clone(),
            status: "running".into(),
            turns: 1,
            ..Default::default()
        };
        Self {
            info,
            row_id,
            done: CancellationToken::new(),
            view: Mutex::new(NativeView {
                activity,
                revision: 0,
                last_update: None,
                streaming_text: false,
                reply_error: None,
                tool_args: HashMap::new(),
            }),
        }
    }

    async fn run(
        self: &Arc<Self>,
        child: AgentSession,
        parent: &AgentSession,
        prompt: &str,
        caller: CancellationToken,
    ) -> AgentToolResult {
        self.info.emit_subagent_started(false);
        self.publish(None, false);
        let owner = Arc::clone(self);
        let listener = child.subscribe(move |event| owner.on_event(event));
        let outcome = if self.info.cancel.is_cancelled() || caller.is_cancelled() {
            None
        } else {
            let run = child.prompt(
                prompt,
                PromptOptions {
                    expand: false,
                    ..Default::default()
                },
            );
            tokio::pin!(run);
            let outcome = tokio::select! {
                biased;
                result = &mut run => Some(result),
                () = self.info.cancel.cancelled() => None,
                () = caller.cancelled() => None,
            };
            if outcome.is_none() {
                child.abort();
                let _ = run.await;
            }
            outcome
        };
        child.unsubscribe(listener);
        let activity = {
            let mut view = lock(&self.view);
            let reply_error = view.reply_error.take();
            let activity = &mut view.activity;
            match outcome {
                None => activity.status = "cancelled".into(),
                Some(result) => {
                    let error = result.err().map(|error| error.to_string()).or(reply_error);
                    activity.status = if error.is_some() {
                        "failed"
                    } else {
                        "completed"
                    }
                    .into();
                    activity.error = error.map(|error| tail_bounded(&error, MAX_RESULT_TEXT_CHARS));
                }
            }
            for command in &mut activity.commands {
                if command.status == "running" {
                    command.status = "failed".into();
                }
            }
            activity.elapsed_ms = self.elapsed_ms();
            activity.clone()
        };
        let guidance =
            "This Maple subagent's turn has ended. Start a new one to delegate another job.";
        let result_text = render_activity(&activity, guidance);
        // The parent may have been stopped while it was waiting for its tool
        // result. Keep the row's final state in the parent's transcript.
        parent.extension_context().append_entry(
            TURN_END_ENTRY,
            Some(json!({
                ACTIVITY_KEY: activity,
                NOTICE_ROW_KEY: self.row_id,
                NOTICE_RESULT_KEY: result_text,
            })),
        );
        self.publish(Some(&result_text), false);
        self.info.emit_subagent_finished();
        activity_result(&activity, guidance)
    }

    fn on_event(&self, event: &AgentSessionEvent) {
        let AgentSessionEvent::Agent(event) = event else {
            return;
        };
        let (changed, delta) = {
            let mut view = lock(&self.view);
            view.apply(event)
        };
        if changed {
            self.publish(None, delta);
        }
    }

    pub(super) fn activity(&self) -> ExternalAgentActivity {
        lock(&self.view).activity.clone()
    }

    fn elapsed_ms(&self) -> u64 {
        self.info
            .started
            .elapsed()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX)
    }

    pub(super) fn subagent_row(&self) -> Option<AgentSubagent> {
        let activity = self.activity();
        (activity.status == "running").then(|| AgentSubagent {
            id: subagent_row_id(&self.info.agent_id),
            task: self.info.task.clone(),
            background: false,
            elapsed_ms: self.elapsed_ms(),
            activity: latest_activity_label(&activity),
            external: Some(ExternalAgentRef {
                provider: self.info.provider.clone(),
                agent_id: self.info.agent_id.clone(),
            }),
        })
    }

    pub(super) fn live_row(&self) -> Option<AgentTimelineItem> {
        let mut item = {
            let view = lock(&self.view);
            if view.activity.status != "running" {
                return None;
            }
            self.row(&view, None)
        };
        self.info.decorate_live_item(&mut item);
        Some(item)
    }

    pub(super) fn last_row_revision(&self) -> u64 {
        lock(&self.view).revision
    }

    fn row(&self, view: &NativeView, result_text: Option<&str>) -> AgentTimelineItem {
        let mut item = activity_row_item(&self.row_id, &view.activity, unix_ms());
        item.revision = view.revision;
        item.live = Some(AgentLiveRowIdentity {
            run_id: external_run_id(&self.info.agent_id),
            occurrence: 1,
        });
        if let Some(text) = result_text {
            item.output = Some(json!({
                "text": text,
                "structuredContent": { ACTIVITY_KEY: view.activity },
                "content": [],
            }));
        }
        item
    }

    fn publish(&self, result_text: Option<&str>, delta: bool) {
        let (item, label) = {
            let mut view = lock(&self.view);
            let now = Instant::now();
            if delta
                && view
                    .last_update
                    .is_some_and(|last| now - last < LIVE_ROW_INTERVAL)
            {
                return;
            }
            view.last_update = Some(now);
            view.revision = next_timeline_revision();
            view.activity.elapsed_ms = self.elapsed_ms();
            (
                self.row(&view, result_text),
                latest_activity_label(&view.activity),
            )
        };
        self.info.emit_item(item);
        if !delta && let Some(label) = label {
            self.info.emit_subagent_activity(label);
        }
    }
}

impl NativeView {
    /// Whether the row changed and whether to throttle the update.
    fn apply(&mut self, event: &AgentEvent<SessionMessage>) -> (bool, bool) {
        match event {
            AgentEvent::MessageStart {
                message: SessionMessage::Llm(Message::Assistant(_)),
            } => {
                self.streaming_text = false;
                (false, false)
            }
            AgentEvent::MessageUpdate {
                event: AssistantMessageEvent::TextDelta { delta, .. },
            } => {
                let first_delta = !self.streaming_text;
                if first_delta {
                    self.activity.text.clear();
                    self.streaming_text = true;
                }
                self.activity.text.push_str(delta);
                self.activity.text = tail_bounded(&self.activity.text, MAX_RESULT_TEXT_CHARS);
                (true, !first_delta)
            }
            AgentEvent::MessageEnd {
                message: SessionMessage::Llm(Message::Assistant(reply)),
            } => {
                self.reply_error = reply.is_failure().then(|| {
                    reply
                        .error_message
                        .clone()
                        .unwrap_or_else(|| "No reply from the Maple model".into())
                });
                let text = reply.text();
                if text.is_empty() && reply.is_failure() {
                    return (false, false);
                }
                self.activity.text = tail_bounded(&text, MAX_RESULT_TEXT_CHARS);
                (true, false)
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
            } => (
                self.tool_finished(tool_call_id, tool_name, result, *is_error),
                false,
            ),
            _ => (false, false),
        }
    }

    fn tool_started(&mut self, id: &str, name: &str, args: &Value) -> (bool, bool) {
        match name {
            "bash" | "powershell" => {
                let Some(command) = args["command"].as_str() else {
                    return (false, false);
                };
                self.activity
                    .record_command_started(id.into(), command.into());
                (true, false)
            }
            "edit" | "write" | "todo_write" => {
                self.tool_args.insert(id.into(), args.clone());
                (false, false)
            }
            _ => (false, false),
        }
    }

    fn tool_finished(
        &mut self,
        id: &str,
        name: &str,
        result: &AgentToolResult,
        is_error: bool,
    ) -> bool {
        if matches!(name, "bash" | "powershell") {
            let Some(command) = self
                .activity
                .commands
                .iter_mut()
                .find(|command| command.id == id)
            else {
                return false;
            };
            command.status = if is_error { "failed" } else { "completed" }.into();
            command.exit_code = if is_error {
                shell_error_code(result)
            } else {
                Some(0)
            };
            return true;
        }
        let Some(args) = self.tool_args.remove(id).filter(|_| !is_error) else {
            return false;
        };
        match name {
            "edit" | "write" => {
                let Some(path) = args["path"].as_str() else {
                    return false;
                };
                self.activity.record_file_changes(vec![FileChangeEntry {
                    path: tail_bounded(path, MAX_RESULT_TEXT_CHARS),
                    kind: "update".into(),
                }]);
            }
            "todo_write" => {
                let Some(todos) = args["todos"].as_array() else {
                    return false;
                };
                self.activity.record_todos(
                    todos
                        .iter()
                        .filter_map(|todo| {
                            Some(TodoEntry {
                                text: tail_bounded(
                                    todo["content"].as_str()?,
                                    MAX_RESULT_TEXT_CHARS,
                                ),
                                completed: todo["status"] == "completed",
                            })
                        })
                        .take(super::MAX_ACTIVITY_TODOS)
                        .collect(),
                );
            }
            _ => return false,
        }
        true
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
