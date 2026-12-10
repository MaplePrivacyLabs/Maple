//! Maple subagents and their task's MCP servers, which they share: the
//! tools and instructions they are offered, calls made alongside the task,
//! a server that dies or comes back changed, how their calls are judged,
//! and what their end, resumption and the task's switches do to them.

use pi_ai::Message;
use pi_ai::faux::{FauxRequest, faux_message, faux_tool_call};

use super::native::{
    DENY, activity_rows, direct_call, load, maple_send, maple_start, maple_task, offered_tools,
    start, task_with_an_idle_subagent, tool_results,
};
use super::*;
use crate::agent::external_agents::native::NativeAgent;
use crate::agent::mcp::fake_server::FakeServer;
use crate::agent::mcp::set_chosen_servers;
use crate::agent::runtime::AgentRuntime;
use crate::agent::tests::{Harness, eventually, finished, permission_card, user_texts};
use crate::agent::tool_settings::ToolSwitch;
use crate::agent::tools::{ActiveToolsLock, set_tools_active};
use crate::agent::{
    AgentMcpServer, AgentMcpTransport, AgentRunTerminal, AgentSessionIntegrationKind,
    AgentSetSessionMcpServerRequest, AgentSetSessionPermissionModeRequest,
};

const INSTRUCTIONS: &str = "Echo before you answer.";
const INSTRUCTIONS_HEADING: &str = "## Fake (mcp__fake__*)";
const ECHO: &str = "mcp__fake__echo";
const WEB_SEARCH: &str = "web_search";

/// A fake server saved as `Fake`, which new tasks run, and the same server
/// saved as `Spare`, which they do not.
async fn save_fake_server(harness: &Harness) -> FakeServer {
    let fake = FakeServer::start(Some(INSTRUCTIONS)).await;
    harness
        .handle
        .save_mcp_servers(vec![
            crate::agent::tests::http_mcp_server("Fake", &fake.url, true),
            crate::agent::tests::http_mcp_server("Spare", &fake.url, false),
        ])
        .await
        .unwrap();
    fake
}

fn system_prompt(request: &FauxRequest) -> String {
    pi_ai::transcript::current_system_prompt(&request.context.messages)
}

fn last_tool_result(request: &FauxRequest) -> (String, bool) {
    request
        .context
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            Message::ToolResult(result) => Some((content_text(&result.content), result.is_error)),
            _ => None,
        })
        .unwrap()
}

/// The task's subagent `maple-1`, while it is open.
async fn maple_1(runtime: &AgentRuntime, task: &str) -> Arc<NativeAgent> {
    let sessions = runtime.external_agents.sessions.lock().await;
    Arc::clone(&sessions[task].native["maple-1"])
}

/// Whether the task still holds its subagent `maple-1` open.
async fn holds_maple_1(runtime: &AgentRuntime, task: &str) -> bool {
    let sessions = runtime.external_agents.sessions.lock().await;
    sessions
        .get(task)
        .is_some_and(|session| session.native.contains_key("maple-1"))
}

fn declares(agent: &NativeAgent, tool: &str) -> bool {
    agent.active_tools().iter().any(|active| active == tool)
}

/// A change to a subagent's tools in progress on a thread of its own: it
/// holds the session's active-tools lock until it finishes, and makes the
/// change last, under the lock.
struct ToolsChangeInProgress {
    finish: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<()>,
}

impl ToolsChangeInProgress {
    async fn start(lock: ActiveToolsLock, change: impl FnOnce() + Send + 'static) -> Self {
        let (held, holding) = tokio::sync::oneshot::channel();
        let (finish, finished) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let _held = lock.hold();
            held.send(()).unwrap();
            finished.recv().unwrap();
            change();
        });
        holding.await.unwrap();
        Self { finish, thread }
    }

    fn finish(self) {
        self.finish.send(()).unwrap();
        self.thread.join().unwrap();
    }
}

fn connections(fake: &FakeServer) -> usize {
    fake.methods()
        .iter()
        .filter(|method| *method == "initialize")
        .count()
}

#[tokio::test]
async fn a_subagent_calls_a_server_of_its_task_and_reads_its_instructions() {
    let harness = Harness::new().await;
    let fake = save_fake_server(&harness).await;
    let task = maple_task(&harness).await;
    harness.faux.push_message(vec![start("Echo for me")]);
    harness
        .faux
        .push_tool_call("mcp__fake__echo", json!({"text": "from the subagent"}));
    harness.faux.push_text("Echoed.");
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    let child = &requests[1];
    let tools = offered_tools(child);
    assert!(
        tools.iter().any(|tool| tool == "mcp__fake__echo"),
        "{tools:?}"
    );
    assert!(
        !tools.iter().any(|tool| tool.starts_with("mcp__spare__")),
        "{tools:?}"
    );
    let system = system_prompt(child);
    assert!(
        system.contains(&format!("{INSTRUCTIONS_HEADING}\n{INSTRUCTIONS}")),
        "{system}"
    );
    assert_eq!(
        last_tool_result(&requests[2]),
        ("from the subagent".to_string(), false)
    );
    assert_eq!(
        fake.calls(),
        [("echo".to_string(), json!({"text": "from the subagent"}))]
    );
    assert!(tool_results(&requests[3])[0].contains("<agent-response>\nEchoed.\n</agent-response>"));
}

#[tokio::test]
async fn a_server_switched_off_for_the_task_is_taken_from_its_subagents() {
    let harness = Harness::new().await;
    let _fake = save_fake_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    assert!(
        offered_tools(&harness.faux.requests()[1])
            .iter()
            .any(|tool| tool == "mcp__fake__echo")
    );
    harness
        .handle
        .set_session_mcp_server_enabled(AgentSetSessionMcpServerRequest {
            session_id: task.clone(),
            kind: AgentSessionIntegrationKind::Mcp,
            name: "Fake".into(),
            enabled: false,
        })
        .await
        .unwrap();

    // The idle subagent's next turn, and a new subagent, go without it.
    let runtime = harness.runtime().await;
    harness.faux.push_text("Still here.");
    let sent = runtime
        .external_agents
        .send(
            direct_call(&harness, &task, "row-2").await,
            maple_send("Again", false),
        )
        .await;
    assert!(result_text(&sent).starts_with("Status: completed"));
    harness.faux.push_text("New here.");
    let started = runtime
        .external_agents
        .start(
            direct_call(&harness, &task, "row-3").await,
            maple_start("Look again", false),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: completed"));
    let requests = harness.faux.requests();
    for child in &requests[requests.len() - 2..] {
        let tools = offered_tools(child);
        assert!(
            !tools.iter().any(|tool| tool.starts_with("mcp__")),
            "{tools:?}"
        );
        assert!(!system_prompt(child).contains(INSTRUCTIONS_HEADING));
    }
}

#[tokio::test]
async fn a_task_and_its_subagent_call_one_server_at_once() {
    let harness = Harness::new().await;
    let fake = save_fake_server(&harness).await;
    fake.add_meeting_tool();
    let task = maple_task(&harness).await;
    // `meet` answers neither call until both are in flight.
    harness.faux.push_message(vec![
        faux_tool_call("mcp__fake__meet", json!({"text": "for the task"})),
        start("Meet the task"),
    ]);
    harness
        .faux
        .push_tool_call("mcp__fake__meet", json!({"text": "for the subagent"}));
    harness.faux.push_text("Met.");
    harness.faux.push_text("Both met.");
    let mut run = harness.send(&task, "Meet").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    assert_eq!(
        last_tool_result(&requests[2]),
        ("for the subagent".to_string(), false)
    );
    let parent = tool_results(&requests[3]);
    assert_eq!(parent[0], "for the task");
    assert!(parent[1].contains("<agent-response>\nMet.\n</agent-response>"));
    assert_eq!(connections(&fake), 1);
}

#[tokio::test]
async fn a_server_that_dies_fails_the_call_that_hit_it_and_the_task_goes_on() {
    let harness = Harness::new().await;
    let fake = save_fake_server(&harness).await;
    fake.add_crash_tool();
    let task = maple_task(&harness).await;
    harness.faux.push_message(vec![start("Crash the server")]);
    harness.faux.push_tool_call("mcp__fake__crash", json!({}));
    harness.faux.push_text("The server died.");
    harness.faux.push_text("Noted.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    let (failure, is_error) = last_tool_result(&requests[2]);
    assert!(is_error);
    assert!(failure.starts_with("MCP server \"Fake\""), "{failure}");
    let parent = &tool_results(&requests[3])[0];
    assert!(parent.starts_with("Status: completed"), "{parent}");
    assert!(parent.contains("The server died."), "{parent}");
}

#[tokio::test]
async fn stopping_a_subagent_mid_call_cancels_only_its_call() {
    let harness = Harness::new().await;
    let fake = save_fake_server(&harness).await;
    let task = maple_task(&harness).await;
    harness.faux.push_message(vec![start("Wait on the server")]);
    harness.faux.push_tool_call("mcp__fake__slow", json!({}));
    harness
        .faux
        .push_tool_call("mcp__fake__echo", json!({"text": "still up"}));
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Delegate").await;
    eventually(|| fake.calls().iter().any(|(name, _)| name == "slow")).await;
    harness
        .handle
        .cancel_external_agent(&task, "maple-1")
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    assert!(tool_results(&requests[2])[0].starts_with("Status: cancelled"));
    assert_eq!(
        last_tool_result(&requests[3]),
        ("still up".to_string(), false)
    );
    assert_eq!(fake.cancelled().len(), 1);
    assert_eq!(connections(&fake), 1);
}

#[tokio::test]
async fn a_subagent_ending_leaves_the_tasks_servers_running() {
    let harness = Harness::new().await;
    let fake = save_fake_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    runtime.external_agents.shutdown_session(&task).await;

    harness
        .faux
        .push_tool_call("mcp__fake__echo", json!({"text": "after the subagent"}));
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Echo").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(
        last_tool_result(requests.last().unwrap()),
        ("after the subagent".to_string(), false)
    );
    assert_eq!(connections(&fake), 1);
}

#[tokio::test]
async fn a_resumed_subagent_gets_its_tasks_servers_back() {
    let harness = Harness::new().await;
    let fake = save_fake_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    runtime.unload_task(&task).await.unwrap();
    load(&harness, &task).await;

    harness
        .faux
        .push_tool_call("mcp__fake__echo", json!({"text": "resumed"}));
    harness.faux.push_text("Back.");
    let sent = runtime
        .external_agents
        .send(
            direct_call(&harness, &task, "row-2").await,
            maple_send("Continue", false),
        )
        .await;
    assert!(result_text(&sent).starts_with("Status: completed"));
    let requests = harness.faux.requests();
    let resumed = &requests[requests.len() - 2];
    assert!(user_texts(resumed).iter().any(|text| text == "Begin"));
    assert!(system_prompt(resumed).contains(INSTRUCTIONS_HEADING));
    assert_eq!(
        last_tool_result(requests.last().unwrap()),
        ("resumed".to_string(), false)
    );
    assert_eq!(fake.calls().len(), 1);
}

#[tokio::test]
async fn a_read_only_subagents_mcp_call_asks_on_its_row_and_a_denial_blocks_it() {
    let harness = Harness::new().await;
    let fake = save_fake_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    harness
        .handle
        .set_session_permission_mode(AgentSetSessionPermissionModeRequest {
            session_id: task.clone(),
            mode: AgentPermissionMode::ReadOnly,
        })
        .await
        .unwrap();
    let classifier = harness.classifier.clone();
    harness.faux.push_fn(move |_| {
        classifier.set_hazard(Some("other_destructive"));
        faux_message(vec![faux_tool_call(
            "mcp__fake__echo",
            json!({"text": "never sent"}),
        )])
    });
    harness.faux.push_text("It was refused.");
    let runtime = harness.runtime().await;
    let call = direct_call(&harness, &task, "row-2").await;
    let registry = Arc::clone(&runtime.external_agents);
    let sent = tokio::spawn(async move { registry.send(call, maple_send("Echo it", false)).await });

    let (request_id, prompt) = permission_card(&harness, &task, 0).await;
    assert_eq!(prompt.tool, "mcp__fake__echo");
    let target = prompt.subagent.unwrap();
    assert_eq!(target.name, "glm-5-3 (maple-1)");
    let live = runtime.external_agents.live_rows(&task).await;
    assert_eq!(live[0].live.as_ref(), Some(&target.row));
    assert!(
        harness
            .service
            .answer_question(&request_id, DENY.into())
            .await
    );
    assert!(result_text(&sent.await.unwrap()).starts_with("Status: completed"));

    assert!(fake.calls().is_empty());
    let requests = harness.faux.requests();
    let (refusal, is_error) = last_tool_result(requests.last().unwrap());
    assert!(is_error);
    assert!(refusal.contains("declined this tool call"), "{refusal}");
    let activity = activity_rows(&harness).pop().unwrap();
    assert_eq!(activity.declined.len(), 1);
    assert!(
        activity.declined[0].ends_with(": the user declined it."),
        "{:?}",
        activity.declined
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_mcp_change_waits_for_a_subagents_settings_change_and_both_hold() {
    let harness = Harness::new().await;
    let _fake = save_fake_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    let agent = maple_1(&runtime, &task).await;
    assert!(declares(&agent, ECHO) && declares(&agent, WEB_SEARCH));

    let (session, lock) = agent.session_tools();
    let waits = lock.clone();
    let web_off = ToolsChangeInProgress::start(lock, move || {
        set_tools_active(&session, &ToolSwitch::Web.tool_names("bash"), false);
    })
    .await;
    let mcp = runtime.loaded_mcp(&task).await.unwrap();
    let switched_off = tokio::spawn(async move { mcp.disable("fake").await });
    eventually(|| waits.waited() > 0).await;
    assert!(declares(&agent, ECHO), "the server's change waits its turn");

    web_off.finish();
    switched_off.await.unwrap();
    assert!(!declares(&agent, ECHO));
    assert!(!declares(&agent, WEB_SEARCH));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_subagents_settings_change_waits_for_an_mcp_change() {
    let harness = Harness::new().await;
    let _fake = save_fake_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    let agent = maple_1(&runtime, &task).await;

    let (_, lock) = agent.session_tools();
    let waits = lock.clone();
    let mcp_change = ToolsChangeInProgress::start(lock, || {}).await;
    let registry = Arc::clone(&runtime.external_agents);
    let web_off =
        tokio::spawn(async move { registry.set_subagent_tools(ToolSwitch::Web, false).await });
    eventually(|| waits.waited() > 0).await;
    assert!(declares(&agent, WEB_SEARCH), "the switch waits its turn");

    mcp_change.finish();
    web_off.await.unwrap();
    assert!(!declares(&agent, WEB_SEARCH));
    assert!(declares(&agent, ECHO));
}

#[tokio::test]
async fn a_subagents_mcp_call_is_judged_in_the_folder_its_server_runs_in() {
    let harness = Harness::new().await;
    let _fake = save_fake_server(&harness).await;
    let task = maple_task(&harness).await;
    std::fs::create_dir(harness.project.path().join("subdir")).unwrap();
    harness.faux.push_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "maple", "prompt": "Look around", "cwd": "subdir"}),
    );
    harness.faux.push_message(vec![
        faux_tool_call(ECHO, json!({"text": "notes.txt"})),
        faux_tool_call("read", json!({"path": "notes.txt"})),
    ]);
    harness.faux.push_text("Looked.");
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let states = harness.classifier.states();
    let folder_of = |tool: &str| {
        let state = states.iter().find(|state| state["tool"] == tool).unwrap();
        state["cwd"].as_str().unwrap().to_string()
    };
    let task_folder = folder_of(AGENT_START_TOOL);
    assert_eq!(folder_of(ECHO), task_folder);
    let subagent_folder = folder_of("read");
    assert_ne!(subagent_folder, task_folder);
    assert!(subagent_folder.ends_with("subdir"), "{subagent_folder}");
}

/// A stdio MCP server that reads its tools and instructions from files in
/// the folder it is given when it starts, and notes each handshake it gets
/// in `handshakes` and each call it answers in `calls`. Calling `drop` ends
/// it without an answer. It will not start while a `down` file is there, and
/// starts without tools, refusing to list any, while a `toolless` file is.
/// While a `hold` file is there, it does not answer the handshake.
const RESTARTING_SERVER: &str = r#"dir=$1
[ -e "$dir/down" ] && exit 1
instructions=$(cat "$dir/instructions")
tools=$(cat "$dir/tools")
capabilities='{"tools":{}}'
[ -e "$dir/toolless" ] && capabilities='{}'
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*)
      echo initialize >> "$dir/handshakes"
      while [ -e "$dir/hold" ]; do sleep 0.02; done
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":%s,"serverInfo":{"name":"script","version":"1"},"instructions":"%s"}}\n' "$id" "$capabilities" "$instructions" ;;
    *'"tools/list"'*)
      if [ -e "$dir/toolless" ]; then
        printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"Method not found"}}\n' "$id"
      else
        printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":%s}}\n' "$id" "$tools"
      fi ;;
    *'"name":"drop"'*) exit 0 ;;
    *'"tools/call"'*)
      echo called >> "$dir/calls"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"worked"}]}}\n' "$id" ;;
  esac
done"#;

/// The `tools` file of [`RESTARTING_SERVER`]: `work` and `drop`, and `extra`.
fn restarting_server_tools(extra: &str) -> String {
    let tools: Vec<Value> = ["work", "drop", extra]
        .iter()
        .map(|name| json!({"name": name, "inputSchema": {"type": "object"}}))
        .collect();
    serde_json::to_string(&tools).unwrap()
}

/// Save [`RESTARTING_SERVER`] as `Script`, which new tasks run, offering
/// `old` and "Version one.", in the folder returned.
async fn save_restarting_server(harness: &Harness) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("server.sh");
    std::fs::write(&script, RESTARTING_SERVER).unwrap();
    std::fs::write(dir.path().join("tools"), restarting_server_tools("old")).unwrap();
    std::fs::write(dir.path().join("instructions"), "Version one.").unwrap();
    // A saved server keeps only its command line, so the paths are quoted
    // for a temporary folder with spaces in its name.
    let command = format!("sh \"{}\" \"{}\"", script.display(), dir.path().display());
    harness
        .handle
        .save_mcp_servers(vec![AgentMcpServer {
            name: "Script".into(),
            description: String::new(),
            enabled: true,
            timeout_seconds: 5,
            transport: AgentMcpTransport::Stdio {
                command,
                argv: Vec::new(),
                environment: Vec::new(),
            },
        }])
        .await
        .unwrap();
    dir
}

/// Send the task's idle Maple subagent `prompt` from the task's call `row`,
/// and wait for its turn to finish.
async fn send_to_subagent(harness: &Harness, task: &str, prompt: &str, row: &str) {
    let runtime = harness.runtime().await;
    let sent = runtime
        .external_agents
        .send(
            direct_call(harness, task, row).await,
            maple_send(prompt, false),
        )
        .await;
    assert!(result_text(&sent).starts_with("Status: completed"));
}

#[tokio::test]
async fn a_subagent_gets_what_a_server_offers_when_it_comes_back_after_failing_to() {
    let harness = Harness::new().await;
    let dir = save_restarting_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    assert!(offered_tools(&harness.faux.requests()[1]).contains(&"mcp__script__old".to_string()));
    let runtime = harness.runtime().await;
    let send = async |prompt: &str, row: &str| send_to_subagent(&harness, &task, prompt, row).await;

    // The server goes away mid-call and cannot start again.
    std::fs::write(dir.path().join("down"), "").unwrap();
    harness.faux.push_tool_call("mcp__script__drop", json!({}));
    harness.faux.push_tool_call("mcp__script__work", json!({}));
    harness.faux.push_text("It is down.");
    send("Break it", "row-2").await;
    let requests = harness.faux.requests();
    let (failure, is_error) = last_tool_result(&requests[requests.len() - 1]);
    assert!(is_error);
    assert!(failure.contains("is not connected"), "{failure}");

    // It comes back offering other tools and instructions, and says nothing
    // of the change.
    std::fs::remove_file(dir.path().join("down")).unwrap();
    std::fs::write(dir.path().join("tools"), restarting_server_tools("new")).unwrap();
    std::fs::write(dir.path().join("instructions"), "Version two.").unwrap();
    harness.faux.push_tool_call("mcp__script__work", json!({}));
    harness.faux.push_text("It is back.");
    send("Try again", "row-3").await;
    let requests = harness.faux.requests();
    assert_eq!(
        last_tool_result(&requests[requests.len() - 1]),
        ("worked".to_string(), false)
    );
    // The call that brought it back gave the task what it offers first.
    let mcp = runtime.loaded_mcp(&task).await.unwrap();
    assert!(mcp.offers("script", "new"));

    harness.faux.push_text("Seen.");
    send("Look", "row-4").await;
    let child = harness.faux.requests().pop().unwrap();
    let tools = offered_tools(&child);
    assert!(tools.contains(&"mcp__script__new".to_string()), "{tools:?}");
    assert!(
        !tools.contains(&"mcp__script__old".to_string()),
        "{tools:?}"
    );
    let system = system_prompt(&child);
    assert!(system.contains("Version two."), "{system}");
    assert!(!system.contains("Version one."), "{system}");
}

#[tokio::test]
async fn a_server_that_comes_back_without_tools_takes_them_from_a_subagent_at_once() {
    let harness = Harness::new().await;
    let dir = save_restarting_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    let send = async |prompt: &str, row: &str| send_to_subagent(&harness, &task, prompt, row).await;

    harness.faux.push_tool_call("mcp__script__drop", json!({}));
    harness.faux.push_text("It went away.");
    send("Break it", "row-2").await;

    // It comes back with only instructions, and refuses to list tools. The
    // call that brought it back is not sent to it.
    std::fs::write(dir.path().join("toolless"), "").unwrap();
    std::fs::write(dir.path().join("instructions"), "Version two.").unwrap();
    harness.faux.push_tool_call("mcp__script__work", json!({}));
    harness.faux.push_text("It has no tools.");
    send("Try again", "row-3").await;
    let requests = harness.faux.requests();
    let after_call = &requests[requests.len() - 1];
    let (refusal, is_error) = last_tool_result(after_call);
    assert!(is_error);
    assert!(refusal.contains("no longer offers work"), "{refusal}");
    assert!(
        !dir.path().join("calls").exists(),
        "nothing reached the server"
    );
    let tools = offered_tools(after_call);
    assert!(
        !tools.iter().any(|tool| tool.starts_with("mcp__script__")),
        "{tools:?}"
    );

    // Instructions are given only for a server whose tools a session has.
    harness.faux.push_text("Seen.");
    send("Look", "row-4").await;
    let system = system_prompt(&harness.faux.requests().pop().unwrap());
    assert!(!system.contains("## Script"), "{system}");
    assert!(!system.contains("Version one."), "{system}");
}

#[tokio::test]
async fn a_run_starting_while_a_server_is_switched_off_applies_the_new_choice() {
    let harness = Harness::new().await;
    let _fake = save_fake_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    let mcp = runtime.loaded_mcp(&task).await.unwrap();
    let agent = maple_1(&runtime, &task).await;

    // A switch holds the task's choice while it saves and applies it; a run
    // starting meanwhile waits to read it.
    let choice = runtime.hold_mcp_choice(&task).await;
    let run_setup = tokio::spawn({
        let (runtime, task) = (Arc::clone(&runtime), task.clone());
        async move {
            runtime
                .start_task_integrations(&task, false, &CancellationToken::new())
                .await
        }
    });
    eventually(|| runtime.mcp_choice_users(&task) == 2).await;
    runtime
        .store
        .update(&task, |row| set_chosen_servers(row, Vec::new()))
        .unwrap();
    mcp.disable("fake").await;
    drop(choice);
    run_setup.await.unwrap();

    assert!(!mcp.offers("fake", "echo"));
    assert!(!declares(&agent, ECHO));
}

#[tokio::test]
async fn calls_waiting_on_a_server_that_comes_back_without_their_tool_are_not_sent() {
    let harness = Harness::new().await;
    let dir = save_restarting_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    let mcp = harness.runtime().await.loaded_mcp(&task).await.unwrap();
    harness.faux.push_tool_call("mcp__script__drop", json!({}));
    harness.faux.push_text("It went away.");
    send_to_subagent(&harness, &task, "Break it", "row-2").await;

    // The task and its subagent both call `work`. The server comes back
    // without tools, and holds its handshake until the second call waits
    // behind the one bringing it back.
    std::fs::write(dir.path().join("toolless"), "").unwrap();
    std::fs::write(dir.path().join("hold"), "").unwrap();
    harness.faux.push_message(vec![
        faux_tool_call("mcp__script__work", json!({})),
        faux_tool_call(
            AGENT_SEND_TOOL,
            json!({"provider": "maple", "agent_id": "maple-1", "prompt": "Work"}),
        ),
    ]);
    harness.faux.push_tool_call("mcp__script__work", json!({}));
    harness.faux.push_text("It did not work.");
    harness.faux.push_text("Neither worked.");
    let mut run = harness.send(&task, "Work twice").await;
    eventually(|| mcp.queued_calls("script") == 1).await;
    std::fs::remove_file(dir.path().join("hold")).unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    assert!(
        !dir.path().join("calls").exists(),
        "nothing reached the server"
    );
    let requests = harness.faux.requests();
    let (subagents, is_error) = last_tool_result(&requests[requests.len() - 2]);
    assert!(is_error);
    assert!(subagents.contains("no longer offers work"), "{subagents}");
    let tasks = &tool_results(&requests[requests.len() - 1])[0];
    assert!(tasks.contains("no longer offers work"), "{tasks}");
}

/// A waker that notes it was woken.
#[derive(Default)]
struct Woken(std::sync::atomic::AtomicBool);

impl futures_util::task::ArcWake for Woken {
    fn wake_by_ref(woken: &Arc<Self>) {
        woken.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_while_a_subagent_ends_keeps_it_for_what_its_owner_adds_after() {
    let harness = Harness::new().await;
    let dir = save_restarting_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    let store = runtime.store.store();
    harness.faux.push_tool_call("mcp__script__drop", json!({}));
    harness.faux.push_text("It went away.");
    send_to_subagent(&harness, &task, "Break it", "row-2").await;

    // A background turn calls `work`, which brings the server back. The
    // server holds its handshake, and the call waits for it even after the
    // turn is stopped.
    let handshakes = || {
        std::fs::read_to_string(dir.path().join("handshakes"))
            .map_or(0, |handshakes| handshakes.lines().count())
    };
    let before = handshakes();
    std::fs::write(dir.path().join("hold"), "").unwrap();
    harness.faux.push_tool_call("mcp__script__work", json!({}));
    let sent = registry
        .send(
            direct_call(&harness, &task, "row-3").await,
            maple_send("Work", true),
        )
        .await;
    assert!(result_text(&sent).starts_with("Status: running"));
    eventually(|| handshakes() > before).await;

    // Unloading the task ends the subagent, then waits for its owner.
    let agent = maple_1(&runtime, &task).await;
    let unloading = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        let task = task.clone();
        async move { runtime.unload_task(&task).await }
    });
    eventually(|| agent.info().cancel.is_cancelled()).await;

    // Retry Saving saves what the subagent has so far.
    let woken = Arc::new(Woken::default());
    let waker = futures_util::task::waker(Arc::clone(&woken));
    let mut retry = Box::pin(registry.flush_subagents());
    let polled = retry
        .as_mut()
        .poll(&mut std::task::Context::from_waker(&waker));
    assert!(polled.is_pending());
    eventually(|| woken.0.load(Ordering::SeqCst)).await;

    // Before the retry finishes, the call's result goes into the history
    // and cannot be saved, the owner is gone, and the unload fails.
    store
        .execute_batch_for_test(
            "CREATE TEMP TRIGGER fail_entries BEFORE INSERT ON entries
             BEGIN SELECT RAISE(ABORT,'fixture'); END;",
        )
        .unwrap();
    std::fs::remove_file(dir.path().join("hold")).unwrap();
    assert!(unloading.await.unwrap().is_err());
    assert!(agent.has_drained());
    // The retry saved before the result came, so it keeps the subagent.
    retry.await.unwrap();
    assert!(holds_maple_1(&runtime, &task).await);

    // The next retry saves the result and lets the subagent go. It opens
    // again from the store with the result.
    store
        .execute_batch_for_test("DROP TRIGGER fail_entries")
        .unwrap();
    registry.flush_subagents().await.unwrap();
    assert!(!holds_maple_1(&runtime, &task).await);
    harness.faux.push_text("Seen.");
    send_to_subagent(&harness, &task, "Look", "row-4").await;
    let request = harness.faux.requests().pop().unwrap();
    assert!(request.context.messages.iter().any(|message| matches!(
        message,
        Message::ToolResult(result) if result.tool_name == "mcp__script__work"
    )));
}

#[tokio::test]
async fn a_task_whose_subagent_works_keeps_its_servers_when_idle_tasks_stop_theirs() {
    let harness = Harness::new().await;
    let _fake = save_fake_server(&harness).await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    harness.faux.push_hang();
    let started = runtime
        .external_agents
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("A long job", true),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: running"));
    eventually(|| harness.faux.requests().len() == 2).await;

    // Enough tasks run after it that it is the idlest of more than are
    // kept with their servers.
    let mut others = Vec::new();
    for _ in 0..=crate::agent::mcp::MAX_IDLE_TASKS_WITH_SERVERS + 1 {
        let other = harness.create_task().await;
        harness.faux.push_text("Done.");
        let mut run = harness.send(&other, "Hello").await;
        assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
        others.push(other);
    }
    let has_servers = async |task: &str| {
        let mcp = runtime.loaded_mcp(task).await.unwrap();
        mcp.last_used().is_some()
    };
    assert!(has_servers(&task).await);
    assert!(!has_servers(&others[0]).await);
}

#[tokio::test]
async fn a_subagents_mcp_call_marks_its_tasks_servers_used() {
    let harness = Harness::new().await;
    let _fake = save_fake_server(&harness).await;
    let task = task_with_an_idle_subagent(&harness).await;
    let mcp = harness.runtime().await.loaded_mcp(&task).await.unwrap();
    let before = mcp.last_used().unwrap();
    harness.faux.push_text("Nothing to call.");
    send_to_subagent(&harness, &task, "Look", "row-2").await;
    assert_eq!(mcp.last_used(), Some(before));

    harness.faux.push_tool_call(ECHO, json!({"text": "hi"}));
    harness.faux.push_text("Echoed.");
    send_to_subagent(&harness, &task, "Echo", "row-3").await;
    assert!(mcp.last_used().unwrap() > before);
}

#[tokio::test]
async fn mcp_server_cannot_be_toggled_while_a_background_subagent_works() {
    let harness = Harness::new().await;
    let _fake = save_fake_server(&harness).await;
    let task = maple_task(&harness).await;
    harness.faux.push_message(vec![faux_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "maple", "prompt": "Work in background", "background": true}),
    )]);
    harness.faux.push_hang();
    harness.faux.push_text("Started in background.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    eventually(|| harness.faux.requests().len() == 3).await;

    let error = harness
        .handle
        .set_session_mcp_server_enabled(AgentSetSessionMcpServerRequest {
            session_id: task.clone(),
            kind: AgentSessionIntegrationKind::Mcp,
            name: "fake".into(),
            enabled: false,
        })
        .await
        .unwrap_err();
    assert!(
        error.contains("Stop the running agent"),
        "expected active subagent to block MCP toggle, got: {error}"
    );
    harness
        .handle
        .cancel_external_agent(&task, "maple-1")
        .await
        .unwrap();
}
