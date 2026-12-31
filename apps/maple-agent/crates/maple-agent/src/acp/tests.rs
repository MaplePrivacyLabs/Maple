//! The ACP server: over its framed stdio transport on the scripted runtime,
//! and its conversions and checks one by one.

use super::convert::{
    acp_config_options, acp_tool_update, client_supports_form_elicitation, timeline_tool_text,
};
use super::session::completed_runtime_start;
use super::transport::is_session_update_line;
use super::*;
use crate::agent::tests::{Harness, eventually};
use crate::agent::{AgentRunUsage, AgentSessionSummary};
use agent_client_protocol::v1::schema::{
    ClientCapabilities, ElicitationCapabilities, ElicitationFormCapabilities, EnvVariable,
    InitializeRequest, McpServer, McpServerAcp, McpServerHttp, McpServerStdio,
    RequestPermissionOutcome, SelectedPermissionOutcome,
};
use pi_ai::AssistantContent;
use pi_ai::faux::faux_tool_call;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

/// Answers the agent's requests to the client: by method and params.
type Answer = Box<dyn Fn(&str, &Value) -> Value + Send>;

/// One ACP client on the same framed-line transport `serve_stdio` runs,
/// over in-memory pipes instead of stdin and stdout.
struct StdioAcpClient {
    write: tokio::io::DuplexStream,
    read: BufReader<tokio::io::DuplexStream>,
    next_id: u64,
    /// The `session/update` params seen so far, in order.
    updates: Vec<Value>,
    /// The agent's requests seen so far, by method.
    requests: Vec<String>,
    /// Every frame the agent sent, in order, as it arrived.
    frames: Vec<Value>,
    answer: Answer,
}

impl StdioAcpClient {
    async fn send_line(&mut self, message: Value) {
        self.write
            .write_all(message.to_string().as_bytes())
            .await
            .unwrap();
        self.write.write_all(b"\n").await.unwrap();
        self.write.flush().await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send_line(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    async fn notification(&mut self, method: &str, params: Value) {
        self.send_line(json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await;
    }

    /// Read one frame, recording updates and answering the agent's requests.
    async fn receive(&mut self) -> Value {
        let mut line = String::new();
        let read = self
            .read
            .read_line(&mut line)
            .await
            .expect("reading the agent's side should not fail");
        assert!(
            read > 0,
            "the agent closed the connection before the expected frame"
        );
        assert!(
            line.len() <= MAX_ACP_FRAME_BYTES + 1,
            "ACP must bound every encoded frame"
        );
        let message: Value =
            serde_json::from_str(line.trim()).expect("every frame should be valid JSON");
        self.frames.push(message.clone());
        match message.get("method").and_then(Value::as_str) {
            Some("session/update") => self.updates.push(message["params"].clone()),
            Some(method) => {
                if let Some(request_id) = message.get("id").cloned() {
                    self.requests.push(method.to_string());
                    let result = (self.answer)(method, &message["params"]);
                    self.send_line(json!({"jsonrpc": "2.0", "id": request_id, "result": result}))
                        .await;
                }
            }
            None => {}
        }
        message
    }

    /// The response for `id`. Updates on the way are kept, and the agent's
    /// own requests answered.
    async fn response(&mut self, id: u64) -> Value {
        loop {
            let message = tokio::time::timeout(Duration::from_secs(30), self.receive())
                .await
                .expect("a response should arrive within 30s");
            if message.get("method").is_none()
                && message.get("id").and_then(Value::as_u64) == Some(id)
            {
                return message;
            }
        }
    }

    /// Drain notifications directly while a prompt is held open. Polling
    /// session/list adds unrelated storage work and can consume a prompt reply.
    async fn wait_for_updates(&mut self, description: &str, received: impl Fn(&[Value]) -> bool) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while !received(&self.updates) {
                let message = self.receive().await;
                assert!(
                    message.get("method").is_some(),
                    "{description}: received a response before the expected updates: {message}"
                );
            }
        })
        .await
        .expect(description);
    }

    /// Send a request and wait for its result, which must not be an error.
    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        let response = self.response(id).await;
        assert!(
            response.get("error").is_none(),
            "{method} failed: {}",
            response["error"]
        );
        response["result"].clone()
    }

    async fn initialize(&mut self, capabilities: Value) -> Value {
        self.call(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": capabilities}),
        )
        .await
    }

    async fn new_session(&mut self, cwd: &Path) -> String {
        self.new_session_with(json!({"cwd": cwd, "mcpServers": []}))
            .await
    }

    async fn new_session_with(&mut self, params: Value) -> String {
        let result = self.call("session/new", params).await;
        result["sessionId"]
            .as_str()
            .expect("session/new returns a session id")
            .to_string()
    }

    async fn prompt(&mut self, session_id: &str, text: &str) -> Value {
        self.call(
            "session/prompt",
            json!({"sessionId": session_id, "prompt": [{"type": "text", "text": text}]}),
        )
        .await
    }

    /// The updates of one kind, taken from those seen so far.
    fn take(&mut self, kind: &str) -> Vec<Value> {
        let (taken, kept) = std::mem::take(&mut self.updates)
            .into_iter()
            .partition(|update| update["update"]["sessionUpdate"] == kind);
        self.updates = kept;
        taken
    }

    /// The text of the message chunks of one kind, joined per message.
    fn texts(&mut self, kind: &str) -> Vec<(String, String)> {
        let mut texts: Vec<(String, String)> = Vec::new();
        for update in self.take(kind) {
            let id = update["update"]["messageId"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let text = update["update"]["content"]["text"]
                .as_str()
                .unwrap_or_default();
            match texts.iter_mut().find(|(seen, _)| *seen == id) {
                Some((_, joined)) => joined.push_str(text),
                None => texts.push((id, text.to_string())),
            }
        }
        texts
    }

    async fn shutdown(mut self) {
        self.write.shutdown().await.unwrap();
    }
}

fn append_test_messages(handle: &AgentRuntimeHandle, task: &str, project: &Path, texts: &[String]) {
    let (store, account) = handle.test_persistence().unwrap();
    let mut session = store
        .load_session(account, task, crate::store::SessionLoad::Context)
        .unwrap()
        .into_manager(&project.to_string_lossy());
    for text in texts {
        // Repeated timestamps deliberately produce duplicate legacy row keys.
        let message = pi_ai::Message::User(pi_ai::UserMessage {
            content: vec![pi_ai::Content::text(text)],
            timestamp: 7,
        });
        session.append_message(message.into());
    }
    session.flush().unwrap();
}

#[tokio::test]
async fn session_list_keysets_do_not_skip_neighbors_when_a_seen_task_reorders() {
    let harness = Harness::new().await;
    let (store, account) = harness.handle.test_persistence().unwrap();
    let project = harness.project.path().canonicalize().unwrap();
    for index in 0..150 {
        store
            .create_task(
                account,
                &crate::store::NewTask {
                    uuid: format!("00000000-0000-7000-8000-{index:012x}"),
                    project_root: project.to_string_lossy().into_owned(),
                    kind: crate::store::TaskKind::Desktop,
                    title: format!("Task {index}"),
                    provisional: false,
                    model: None,
                    created_ms: index + 1,
                },
            )
            .unwrap();
    }
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let first = client.call("session/list", json!({"cwd":project})).await;
    assert_eq!(first["sessions"].as_array().unwrap().len(), 100);
    let cursor = first["nextCursor"].as_str().unwrap();
    assert!(cursor.parse::<usize>().is_err());
    let seen = first["sessions"][0]["sessionId"].as_str().unwrap();
    append_test_messages(
        &harness.handle,
        seen,
        &project,
        &["A newly saved message".to_string()],
    );
    let second = client
        .call("session/list", json!({"cwd":project,"cursor":cursor}))
        .await;
    assert_eq!(second["sessions"].as_array().unwrap().len(), 50);
    let ids = first["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .chain(second["sessions"].as_array().unwrap())
        .map(|session| session["sessionId"].as_str().unwrap())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(ids.len(), 150);
    let invalid = client
        .request("session/list", json!({"cwd":project,"cursor":"100"}))
        .await;
    assert_eq!(client.response(invalid).await["error"]["code"], -32602);
    client.shutdown().await;
    finish(serving).await;
}

#[tokio::test]
async fn session_load_replays_more_than_two_pages_with_distinct_duplicate_key_messages() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let texts = (0..401)
        .map(|index| format!("History message {index}"))
        .collect::<Vec<_>>();
    append_test_messages(&harness.handle, &task, harness.project.path(), &texts);
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    client
        .call(
            "session/load",
            json!({"sessionId":task,"cwd":harness.project.path(),"mcpServers":[]}),
        )
        .await;
    let replayed = client.texts("user_message_chunk");
    assert_eq!(replayed.len(), texts.len());
    assert_eq!(
        replayed.iter().map(|(_, text)| text).collect::<Vec<_>>(),
        texts.iter().collect::<Vec<_>>()
    );
    assert_eq!(
        replayed
            .iter()
            .map(|(id, _)| id)
            .collect::<std::collections::HashSet<_>>()
            .len(),
        texts.len()
    );
    client.shutdown().await;
    finish(serving).await;
}

#[tokio::test]
async fn session_load_prepares_retired_history_before_registering_and_can_prompt() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let texts = vec![
        "Saved question one".to_owned(),
        "Saved question two".to_owned(),
    ];
    append_test_messages(&harness.handle, &task, harness.project.path(), &texts);
    let (store, account) = harness.handle.test_persistence().unwrap();
    let (mut client, serving, context) = connect_with_context(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let old_epoch = store.task_history_stamp(account, &task).unwrap().rows_epoch;
    store.retire_task_timeline_for_test(account, &task).unwrap();
    assert!(store.history_needs_rebuild(account, &task).unwrap());

    // Block registration at its normal publication fence. Preparation must
    // finish before reaching that fence, without a registered observer for
    // its own replacement event to invalidate.
    let registration = context.finalization.lock().await;
    let request = client
        .request(
            "session/load",
            json!({"sessionId":task,"cwd":harness.project.path(),"mcpServers":[]}),
        )
        .await;
    eventually(|| !store.history_needs_rebuild(account, &task).unwrap()).await;
    let prepared_epoch = store.task_history_stamp(account, &task).unwrap().rows_epoch;
    assert!(prepared_epoch > old_epoch);
    assert!(!context.session_operations.lock().await.contains_key(&task));
    drop(registration);

    let response = client.response(request).await;
    assert!(
        response.get("error").is_none(),
        "session/load failed: {response}"
    );
    let replayed = client.texts("user_message_chunk");
    assert_eq!(
        replayed.iter().map(|(_, text)| text).collect::<Vec<_>>(),
        texts.iter().collect::<Vec<_>>()
    );
    let operation = context.session_operations.lock().await[&task].clone();
    assert_eq!(operation.history_epoch, prepared_epoch);
    assert!(!operation.cancellation.is_cancelled());
    harness.faux.push_text("The loaded session can answer.");
    assert_eq!(
        client.prompt(&task, "Continue after loading.").await["stopReason"],
        "end_turn"
    );
    assert_eq!(
        client.texts("agent_message_chunk")[0].1,
        "The loaded session can answer."
    );
    client.shutdown().await;
    finish(serving).await;
}

#[tokio::test]
async fn oversized_replay_text_is_complete_and_every_encoded_frame_is_bounded() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let text = "\0\n\"\\🦀é".repeat(400_000);
    append_test_messages(
        &harness.handle,
        &task,
        harness.project.path(),
        std::slice::from_ref(&text),
    );
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    client
        .call(
            "session/load",
            json!({"sessionId":task,"cwd":harness.project.path(),"mcpServers":[]}),
        )
        .await;
    assert!(
        client
            .updates
            .iter()
            .filter(|update| update["update"]["sessionUpdate"] == "user_message_chunk")
            .count()
            > 1
    );
    let replayed = client.texts("user_message_chunk");
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].1, text);
    client.shutdown().await;
    finish(serving).await;
}

#[tokio::test]
async fn source_append_during_replay_keeps_a_complete_snapshot_and_one_live_message() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let texts = (0..601)
        .map(|index| format!("History {index}: {}", "a".repeat(1024)))
        .collect::<Vec<_>>();
    append_test_messages(&harness.handle, &task, harness.project.path(), &texts);
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let request = client
        .request(
            "session/load",
            json!({"sessionId":task,"cwd":harness.project.path(),"mcpServers":[]}),
        )
        .await;
    client
        .wait_for_updates("history replay starts", |updates| {
            updates
                .iter()
                .any(|update| update["update"]["sessionUpdate"] == "user_message_chunk")
        })
        .await;
    let canary = "new-source-canary";
    append_test_messages(
        &harness.handle,
        &task,
        harness.project.path(),
        &[canary.to_owned()],
    );
    // Publish the append the way the host's shared run does. Its committed
    // occurrence is after the frozen snapshot and must arrive exactly once.
    let (store, account) = harness.handle.test_persistence().unwrap();
    let mut page = store
        .open_task_page(
            account,
            &crate::store::OpenTaskPageRequest {
                task: task.clone(),
                limit_rows: Some(1),
                limit_bytes: None,
            },
            crate::store::PageTransport::Local,
        )
        .unwrap();
    let last = page.rows.pop().unwrap();
    let mut live = last.item;
    live.persisted = Some(crate::agent::AgentPersistedRowIdentity {
        task_id: task.clone(),
        rows_epoch: last.rows_epoch,
        row_seq: last.row_seq,
        update_seq: last.update_seq,
    });
    harness.emit_timeline_item(&task, live);
    let response = client.response(request).await;
    assert!(response.get("error").is_none(), "{response}");
    client
        .wait_for_updates("post-snapshot append", |updates| {
            updates
                .iter()
                .any(|update| update["update"]["content"]["text"] == canary)
        })
        .await;
    let replayed = client.texts("user_message_chunk");
    let mut expected = texts;
    expected.push(canary.to_owned());
    assert_eq!(
        replayed.iter().map(|(_, text)| text).collect::<Vec<_>>(),
        expected.iter().collect::<Vec<_>>()
    );
    let ids = replayed
        .iter()
        .map(|(id, _)| id)
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(ids.len(), expected.len());
    client.shutdown().await;
    finish(serving).await;
}

#[tokio::test]
async fn tool_completion_during_history_replay_updates_the_original_call() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let history = (0..601)
        .map(|i| format!("History {i}: {}", "a".repeat(1024)))
        .collect::<Vec<_>>();
    append_test_messages(&harness.handle, &task, harness.project.path(), &history);
    let _responder = harness.handle.question_responder();
    let mut events = harness.handle.subscribe();
    harness.faux.push_message(vec![faux_tool_call(
        "request_user_input",
        json!({"question":"Continue?","options":[{"label":"Yes"}]}),
    )]);
    harness.faux.push_text("The tool completed during replay.");
    let mut run = harness.send(&task, "Continue the existing task").await;
    let question = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let crate::agent::AgentServiceEvent::Question {
                session_id,
                request_id,
                ..
            } = events.recv().await.unwrap()
                && session_id == task
            {
                break request_id;
            }
        }
    })
    .await
    .unwrap();
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let request = client
        .request(
            "session/load",
            json!({"sessionId":task,"cwd":harness.project.path(),"mcpServers":[]}),
        )
        .await;
    client
        .wait_for_updates("immutable history begins replay", |updates| {
            updates
                .iter()
                .any(|update| update["update"]["sessionUpdate"] == "user_message_chunk")
        })
        .await;
    assert!(
        harness
            .handle
            .answer_question_via_handle(&question, "Yes".into())
            .await
            .unwrap()
    );
    let response = client.response(request).await;
    assert!(response.get("error").is_none(), "{response}");
    client
        .wait_for_updates("completed tool follows replay", |updates| {
            updates.iter().any(|update| {
                update["update"]["sessionUpdate"] == "tool_call_update"
                    && update["update"]["status"] == "completed"
            })
        })
        .await;
    crate::agent::tests::finished(&mut run).await;
    let calls = client.take("tool_call");
    assert_eq!(
        calls.len(),
        1,
        "the replayed call must not be announced twice"
    );
    let completed = client.take("tool_call_update");
    assert!(completed.iter().any(|update| update["update"]["toolCallId"]
        == calls[0]["update"]["toolCallId"]
        && update["update"]["status"] == "completed"));
    client.shutdown().await;
    finish(serving).await;
}

/// The editor's stdio MCP server is started with the exact program,
/// arguments and environment it gave, its tools join the run, and it stops
/// when the editor disconnects.
#[cfg(unix)]
#[tokio::test]
async fn a_client_stdio_mcp_server_joins_a_prompted_session_and_stops_on_disconnect() {
    // Answers one tool with its second argument and an environment variable,
    // and leaves its pid behind so the test can see it stop.
    const SERVER: &str = r#"echo $$ > "$1"
shown=$(printf '%s' "$2" | sed 's/"/\\"/g')
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"editor","version":"1"}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"echo","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *'"tools/call"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"%s / %s"}]}}\n' "$id" "$shown" "$EDITOR_MCP_VALUE" ;;
  esac
done"#;
    let harness = Harness::new().await;
    let project = harness.project.path().to_path_buf();
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("server.sh");
    std::fs::write(&script, SERVER).unwrap();
    let pid_file = dir.path().join("pid");
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;

    let session_id = client
        .new_session_with(json!({
            "cwd": project,
            "mcpServers": [{
                "name": "editor",
                "command": "/bin/sh",
                // A typed command line could not carry this argument: it has
                // a space and both kinds of quote.
                "args": [script, pid_file, "it's \"exact\""],
                "env": [{"name": "EDITOR_MCP_VALUE", "value": "from the editor"}],
            }],
        }))
        .await;

    harness
        .faux
        .push_message(vec![faux_tool_call("mcp__editor__echo", json!({}))]);
    harness.faux.push_text("Done.");
    let result = client.prompt(&session_id, "Use the echo tool.").await;
    assert_eq!(result["stopReason"], "end_turn", "{result}");

    let requests = harness.faux.requests();
    let results: Vec<String> = requests[1]
        .context
        .messages
        .iter()
        .filter_map(|message| match message {
            pi_ai::Message::ToolResult(result) => Some(pi_ai::content_text(&result.content)),
            _ => None,
        })
        .collect();
    assert_eq!(results, ["it's \"exact\" / from the editor"]);

    let pid: u32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let alive = |pid: u32| {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
        !state.is_empty() && !state.starts_with('Z')
    };
    assert!(alive(pid), "the server runs while the editor is attached");

    client.shutdown().await;
    finish(serving).await;
    eventually(|| !alive(pid)).await;
}

/// A connection to `handle`'s runtime, served the way `serve_stdio` serves.
fn connect(
    handle: &AgentRuntimeHandle,
    answer: Answer,
) -> (StdioAcpClient, tokio::task::JoinHandle<Result<(), String>>) {
    let (client, serving, _) = connect_with_context(handle, answer);
    (client, serving)
}

fn connect_with_context(
    handle: &AgentRuntimeHandle,
    answer: Answer,
) -> (
    StdioAcpClient,
    tokio::task::JoinHandle<Result<(), String>>,
    Arc<AcpConnectionContext>,
) {
    let context = AcpConnectionContext::new(
        handle.clone(),
        Arc::new(AgentAcpStats::default()),
        completed_runtime_start(),
    );
    let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
    let (agent_write, client_read) = tokio::io::duplex(64 * 1024);
    let serving = tokio::spawn(serve(context.clone(), agent_read, agent_write));
    (
        StdioAcpClient {
            write: client_write,
            read: BufReader::new(client_read),
            next_id: 0,
            updates: Vec::new(),
            requests: Vec::new(),
            frames: Vec::new(),
            answer,
        },
        serving,
        context,
    )
}

fn no_answers() -> Answer {
    Box::new(|method, _| panic!("the agent asked {method} unexpectedly"))
}

async fn finish(serving: tokio::task::JoinHandle<Result<(), String>>) {
    let served = tokio::time::timeout(Duration::from_secs(30), serving)
        .await
        .expect("the connection ends after the client's EOF")
        .expect("serving does not panic");
    served.expect("serving completes cleanly after the client's EOF");
}

/// The stdio contract an editor depends on before it can do anything:
/// `initialize` answers, `session/new` and `session/load` offer the model
/// selector and no modes. A task created and never prompted is discarded
/// with its connection; any other task loads in a later one.
#[tokio::test]
async fn sessions_offer_the_model_selector_and_no_modes() {
    let harness = Harness::new().await;
    let project = harness.project.path().to_path_buf();
    let (mut client, serving) = connect(&harness.handle, no_answers());
    let initialize = client.initialize(json!({})).await;
    assert_eq!(initialize["agentInfo"]["name"], "maple");
    assert_eq!(initialize["protocolVersion"], 1);
    assert_eq!(initialize["agentCapabilities"]["loadSession"], true);

    let result = client
        .call(
            "session/new",
            json!({"cwd": project, "mcpServers": [], "additionalDirectories": ["/tmp"]}),
        )
        .await;
    let untouched = result["sessionId"].as_str().unwrap().to_string();
    assert!(result["modes"].is_null(), "{result}");
    let options = result["configOptions"].as_array().unwrap();
    assert_eq!(options.len(), 1, "only the model selector: {result}");
    assert_eq!(options[0]["id"], "model");
    let current = options[0]["currentValue"].as_str().unwrap().to_string();
    let offered: Vec<&str> = options[0]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["value"].as_str().unwrap())
        .collect();
    assert!(offered.contains(&current.as_str()), "{offered:?}");
    // The session's commands: the built-ins first.
    let commands = client.take("available_commands_update");
    assert_eq!(
        commands[0]["update"]["availableCommands"][0]["name"],
        "compact"
    );

    // Client EOF ends the connection and discards the untouched task.
    client.shutdown().await;
    finish(serving).await;
    assert!(harness.handle.load_session(untouched).await.is_err());

    let desktop = harness.create_task().await;
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let loaded = client
        .call(
            "session/load",
            json!({"sessionId": desktop, "cwd": project, "mcpServers": []}),
        )
        .await;
    assert!(loaded["modes"].is_null(), "{loaded}");
    assert_eq!(loaded["configOptions"][0]["id"], "model");
    client.shutdown().await;
    finish(serving).await;
    // A loaded task is never discarded.
    assert!(harness.handle.load_session(desktop).await.is_ok());
}

#[tokio::test]
async fn acp_and_desktop_share_project_mcp_defaults_but_keep_task_choices() {
    use crate::agent::{
        AgentMcpServer, AgentMcpTransport, AgentSessionIntegrationKind,
        AgentSetSessionMcpServerRequest,
    };

    let harness = Harness::new().await;
    let project = harness.project.path().to_string_lossy().into_owned();
    harness
        .handle
        .save_mcp_servers(vec![AgentMcpServer {
            name: "Docs".into(),
            description: String::new(),
            enabled: true,
            timeout_seconds: 30,
            transport: AgentMcpTransport::StreamableHttp {
                url: "http://127.0.0.1:1/mcp".into(),
                headers: Vec::new(),
                environment: Vec::new(),
            },
        }])
        .await
        .unwrap();
    harness
        .handle
        .set_project_mcp_server_enabled(project.clone(), "Docs".into(), false)
        .await
        .unwrap();

    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let acp_task = client.new_session(harness.project.path()).await;
    let desktop_task = harness.create_task().await;
    for task in [&acp_task, &desktop_task] {
        let rows = harness
            .handle
            .list_session_mcp_servers(task.clone())
            .await
            .unwrap();
        assert!(!rows.iter().find(|row| row.name == "Docs").unwrap().enabled);
    }

    harness
        .handle
        .set_project_mcp_server_enabled(project.clone(), "Docs".into(), true)
        .await
        .unwrap();
    let next_acp_task = client.new_session(harness.project.path()).await;
    let next_desktop_task = harness.create_task().await;
    for (task, expected) in [
        (&acp_task, false),
        (&desktop_task, false),
        (&next_acp_task, true),
        (&next_desktop_task, true),
    ] {
        let rows = harness
            .handle
            .list_session_mcp_servers(task.clone())
            .await
            .unwrap();
        assert_eq!(
            rows.iter().find(|row| row.name == "Docs").unwrap().enabled,
            expected
        );
    }

    // Changing an ACP-created task through the desktop runtime is task-only;
    // reattaching ACP must retain that selection rather than reapply defaults.
    harness
        .handle
        .set_session_mcp_server_enabled(AgentSetSessionMcpServerRequest {
            session_id: next_acp_task.clone(),
            name: "Docs".into(),
            kind: AgentSessionIntegrationKind::Mcp,
            enabled: false,
        })
        .await
        .unwrap();
    harness
        .faux
        .push_text("The task keeps its own MCP selection.");
    client
        .prompt(&next_acp_task, "Confirm the task selection.")
        .await;
    client.shutdown().await;
    finish(serving).await;
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    client
        .call(
            "session/load",
            json!({"sessionId": next_acp_task, "cwd": project, "mcpServers": []}),
        )
        .await;
    assert!(
        !harness
            .handle
            .list_session_mcp_servers(next_acp_task)
            .await
            .unwrap()
            .iter()
            .find(|row| row.name == "Docs")
            .unwrap()
            .enabled
    );
    assert!(
        harness
            .handle
            .list_project_mcp_servers(project)
            .await
            .unwrap()[0]
            .enabled
    );
    client.shutdown().await;
    finish(serving).await;
}

/// `session/set_mode` is answered with `invalid_params` for every mode id,
/// including the ids older builds advertised.
#[tokio::test]
async fn set_mode_is_rejected() {
    let harness = Harness::new().await;
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;
    for mode_id in ["approve_all", "interactive", "bogus"] {
        let id = client
            .request(
                "session/set_mode",
                json!({"sessionId": session_id, "modeId": mode_id}),
            )
            .await;
        let rejected = client.response(id).await;
        assert_eq!(rejected["error"]["code"], -32602, "{rejected}");
        assert!(
            rejected["error"]["data"]
                .as_str()
                .unwrap_or_default()
                .contains("no session modes"),
            "{rejected}"
        );
    }
    client.shutdown().await;
    finish(serving).await;
}

/// A turn streams to the caller as it happens: thinking and text once each,
/// tool calls with their results and the task's title; it ends with the
/// turn's usage. The task is listed from then on,
/// and a later connection replays it.
#[tokio::test]
async fn a_prompt_streams_its_turn_and_a_later_load_replays_it() {
    let harness = Harness::new().await;
    let project = harness.project.path().to_path_buf();
    std::fs::write(project.join("notes.txt"), "Remember the milk.\n").unwrap();
    harness.faux.push_message(vec![
        AssistantContent::thinking("Look at the notes."),
        AssistantContent::text("Reading them."),
        faux_tool_call("read", json!({"path": "notes.txt"})),
    ]);
    harness.faux.push_text("They say to remember the milk.");

    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(&project).await;
    client.updates.clear();
    let result = client.prompt(&session_id, "What do the notes say?").await;
    assert_eq!(result["stopReason"], "end_turn");
    assert!(result["usage"].is_object(), "{result}");

    let thoughts = client.texts("agent_thought_chunk");
    assert_eq!(thoughts.len(), 1);
    assert_eq!(thoughts[0].1, "Look at the notes.");
    let messages = client.texts("agent_message_chunk");
    let texts: Vec<&str> = messages.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(texts, ["Reading them.", "They say to remember the milk."]);
    let calls = client.take("tool_call");
    assert_eq!(calls.len(), 1);
    let call_id = calls[0]["update"]["toolCallId"].clone();
    let updates = client.take("tool_call_update");
    assert_eq!(calls[0]["update"]["kind"], "read");
    // No update takes the kind back.
    assert!(
        updates
            .iter()
            .all(|update| update["update"]["kind"].is_null() || update["update"]["kind"] == "read"),
        "{updates:?}"
    );
    let last = updates.last().unwrap();
    assert_eq!(last["update"]["toolCallId"], call_id);
    assert_eq!(last["update"]["status"], "completed");
    assert!(
        last["update"]["content"][0]["content"]["text"]
            .as_str()
            .unwrap()
            .contains("Remember the milk."),
        "{last}"
    );
    // The first message changes no option: the model selector stays.
    assert!(client.take("config_option_update").is_empty());
    let titles = client.take("session_info_update");
    assert_eq!(titles[0]["update"]["title"], "What do the notes say?");
    // Prompted, the task is listed.
    let listed = client.call("session/list", json!({})).await;
    assert_eq!(listed["sessions"][0]["sessionId"], session_id);
    client.shutdown().await;
    finish(serving).await;

    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    client
        .call(
            "session/load",
            json!({"sessionId": session_id, "cwd": project, "mcpServers": []}),
        )
        .await;
    let users = client.texts("user_message_chunk");
    assert_eq!(users[0].1, "What do the notes say?");
    let replayed = client.texts("agent_message_chunk");
    let replayed: Vec<&str> = replayed.iter().map(|(_, text)| text.as_str()).collect();
    assert_eq!(
        replayed,
        ["Reading them.", "They say to remember the milk."]
    );
    let replayed_calls = client.take("tool_call");
    assert_eq!(replayed_calls[0]["update"]["status"], "completed");
    client.shutdown().await;
    finish(serving).await;
}

/// A started task takes another model: the selector offers every model
/// after the first prompt, and the next prompt runs on the one picked.
#[tokio::test]
async fn a_started_task_switches_to_the_model_picked() {
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [{"id": "glm-5-3"}, {"id": "kimi-k3"}],
            "aliases": [],
        }))
        .await;
    harness.faux.push_text("First.");
    harness.faux.push_text("Second.");
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;
    let first = client.prompt(&session_id, "One").await;
    assert_eq!(first["stopReason"], "end_turn");

    let picked = client
        .call(
            "session/set_config_option",
            json!({"sessionId": session_id, "configId": "model", "value": "kimi-k3"}),
        )
        .await;
    let selector = &picked["configOptions"][0];
    assert_eq!(selector["currentValue"], "kimi-k3", "{picked}");
    assert_eq!(selector["options"].as_array().unwrap().len(), 2);
    let second = client.prompt(&session_id, "Two").await;
    assert_eq!(second["stopReason"], "end_turn");
    // The response told the client its new options; no update repeats them.
    assert!(client.take("config_option_update").is_empty());

    let models: Vec<String> = harness
        .faux
        .requests()
        .iter()
        .map(|request| request.model.id.clone())
        .collect();
    assert_eq!(models, ["glm-5-3", "kimi-k3"]);
    let summary = harness
        .handle
        .task_summary(session_id.clone())
        .await
        .unwrap();
    assert_eq!(summary.model.as_deref(), Some("kimi-k3"));
    client.shutdown().await;
    finish(serving).await;
}

/// A scripted MCP-over-ACP client: `mcp/connect` opens one connection, and
/// each `mcp/message` request is answered as the inner MCP server would.
fn acp_mcp_answers(recorded: &Arc<std::sync::Mutex<Vec<(String, Value)>>>) -> Answer {
    let recorded = Arc::clone(recorded);
    Box::new(move |method, params| {
        recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push((method.to_string(), params.clone()));
        match method {
            "mcp/connect" => json!({"connectionId": "bridge-connection-1"}),
            "mcp/message" => match params["method"].as_str() {
                Some("initialize") => json!({
                    "protocolVersion": "2025-11-25",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "t3-code", "version": "0.1.10"},
                }),
                Some("tools/list") => json!({
                    "tools": [{
                        "name": "echo",
                        "description": "Echo the text",
                        "inputSchema": {
                            "type": "object",
                            "properties": {"text": {"type": "string"}},
                        },
                    }],
                }),
                Some("tools/call") => json!({
                    "content": [{
                        "type": "text",
                        "text": format!(
                            "Echo: {}",
                            params["params"]["arguments"]["text"]
                                .as_str()
                                .unwrap_or_default()
                        ),
                    }],
                }),
                Some(other) => panic!("unexpected inner method {other}"),
                None => panic!("mcp/message without a method: {params}"),
            },
            other => panic!("the agent asked {other} unexpectedly"),
        }
    })
}

/// The editor's own MCP server, declared `{"type":"acp"}`, reaches the
/// task over `mcp/connect` and `mcp/message` on the same connection, and
/// its tools join the run like any other server's.
#[tokio::test]
async fn mcp_over_acp_tools_join_a_prompted_session() {
    let harness = Harness::new().await;
    let project = harness.project.path().to_path_buf();
    let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (mut client, serving) = connect(&harness.handle, acp_mcp_answers(&recorded));
    let initialize = client.initialize(json!({})).await;
    assert_eq!(
        initialize["agentCapabilities"]["mcpCapabilities"]["acp"], true,
        "the agent must say it serves MCP over ACP: {initialize}"
    );

    let session_id = client
        .new_session_with(json!({
            "cwd": project,
            "mcpServers": [{"type": "acp", "name": "t3-code", "serverId": "t3-code"}],
        }))
        .await;

    harness.faux.push_message(vec![faux_tool_call(
        "mcp__t3_code__echo",
        json!({"text": "hello"}),
    )]);
    harness.faux.push_text("Done.");
    let result = client
        .prompt(&session_id, "Echo the word hello with the echo tool.")
        .await;
    assert_eq!(result["stopReason"], "end_turn", "{result}");

    // The whole MCP session traveled over the ACP connection.
    let recorded = recorded
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let connects: Vec<&Value> = recorded
        .iter()
        .filter(|(method, _)| method == "mcp/connect")
        .map(|(_, params)| params)
        .collect();
    assert_eq!(connects.len(), 1, "one connection for the session");
    assert_eq!(connects[0]["serverId"], "t3-code");
    let inner: Vec<&str> = recorded
        .iter()
        .filter(|(method, _)| method == "mcp/message")
        .filter_map(|(_, params)| params["method"].as_str())
        .collect();
    assert_eq!(
        inner,
        ["initialize", "tools/list", "tools/call"],
        "the handshake lists tools before the run calls one"
    );

    // The model read the tool's answer.
    let requests = harness.faux.requests();
    let results: Vec<String> = requests[1]
        .context
        .messages
        .iter()
        .filter_map(|message| match message {
            pi_ai::Message::ToolResult(result) => Some(pi_ai::content_text(&result.content)),
            _ => None,
        })
        .collect();
    assert_eq!(results, ["Echo: hello"]);

    client.shutdown().await;
    finish(serving).await;
}

/// `session/new` and `session/load` answer the v1 unstable `models`
/// extension: every offered model's reasoning levels in `_meta`, read the
/// same way the `thought_level` option shows them.
#[tokio::test]
async fn session_setup_reports_every_models_reasoning_levels() {
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {"id": "reasoner", "reasoning": {"supported_efforts": ["low", "high", "max"], "default_effort": "high"}},
                {"id": "always-on", "reasoning": {"supported_efforts": ["low", "high"], "mandatory": true, "default_effort": "low"}},
                {"id": "plain"},
            ],
            "aliases": [],
        }))
        .await;
    let project = harness.project.path().to_path_buf();
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let created = client
        .call("session/new", json!({"cwd": project, "mcpServers": []}))
        .await;

    let meta_of = |models: &Value, model: &str| {
        models["availableModels"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["modelId"] == model)
            .unwrap_or_else(|| panic!("{model} is offered: {models}"))["_meta"]
            .clone()
    };
    fn levels_of(meta: &Value) -> Vec<&str> {
        meta["reasoningEfforts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|effort| effort["value"].as_str().unwrap())
            .collect::<Vec<_>>()
    }

    assert_eq!(created["models"]["currentModelId"], "reasoner");
    let reasoner = meta_of(&created["models"], "reasoner");
    assert_eq!(levels_of(&reasoner), ["off", "low", "high", "max"]);
    assert_eq!(reasoner["reasoningEffort"], "high");
    // Each level carries the same name under every key a client may read.
    assert_eq!(
        reasoner["reasoningEfforts"][0],
        json!({"id": "off", "value": "off", "label": "off"})
    );
    let always_on = meta_of(&created["models"], "always-on");
    assert_eq!(levels_of(&always_on), ["low", "high"]);
    assert_eq!(always_on["reasoningEffort"], "low");
    let plain = meta_of(&created["models"], "plain");
    assert_eq!(plain["supportsReasoningEffort"], false);
    assert!(plain["reasoningEfforts"].is_null());

    // The current model's levels are the ones its option offers.
    let options = created["configOptions"].as_array().unwrap();
    let thinking = options
        .iter()
        .find(|option| option["id"] == "thought_level")
        .unwrap_or_else(|| panic!("the current model has a thinking option: {created}"));
    assert_eq!(thinking["currentValue"], "high");
    assert_eq!(
        thinking["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["value"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["off", "low", "high", "max"]
    );

    // A loaded task answers the same shape, on the model it runs on.
    let desktop = harness
        .handle
        .create_session(Some(crate::agent::AgentCreateSessionRequest {
            project_root: None,
            title: None,
            model: Some("always-on".to_string()),
            context_limit: None,
            mcp_server_names: None,
        }))
        .await
        .unwrap()
        .session
        .id;
    let loaded = client
        .call(
            "session/load",
            json!({"sessionId": desktop, "cwd": project, "mcpServers": []}),
        )
        .await;
    assert_eq!(loaded["models"]["currentModelId"], "always-on");
    assert_eq!(
        levels_of(&meta_of(&loaded["models"], "reasoner")),
        ["off", "low", "high", "max"]
    );
    let always_on = meta_of(&loaded["models"], "always-on");
    assert_eq!(levels_of(&always_on), ["low", "high"]);
    assert_eq!(always_on["reasoningEffort"], "low");

    client.shutdown().await;
    finish(serving).await;
}

/// `session/new` uses the catalog default model and that model's default
/// thinking level rather than inheriting what the user last picked in the
/// desktop New Task composer. Explicit ACP overrides still apply.
#[tokio::test]
async fn new_session_uses_catalog_default_model_and_thinking_ignoring_desktop_picks() {
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {
                    "id": "kimi-k3-1-pro",
                    "reasoning": {"supported_efforts": ["low", "high", "max"], "default_effort": "max"}
                },
                {
                    "id": "deepseek-v4-1-flash-1214",
                    "reasoning": {"supported_efforts": ["low", "high", "max"], "default_effort": "high"}
                },
            ],
            "aliases": [],
            "defaults": {"agent": "deepseek-v4-1-flash-1214"},
        }))
        .await;

    // Desktop user picked a different model and non-default effort on New Task.
    harness
        .handle
        .set_thinking_level(None, "kimi-k3-1-pro", crate::agent::ThinkingLevel::Low)
        .await
        .unwrap();
    assert_eq!(
        harness.handle.available_model_ids().await.unwrap(),
        ["kimi-k3-1-pro", "deepseek-v4-1-flash-1214"]
    );

    let project = harness.project.path().to_path_buf();
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;

    let option_value = |response: &Value, id: &str| -> String {
        response["configOptions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|option| option["id"] == id)
            .unwrap_or_else(|| panic!("missing {id} option: {response}"))["currentValue"]
            .as_str()
            .unwrap()
            .to_string()
    };

    let first = client
        .call("session/new", json!({"cwd": project, "mcpServers": []}))
        .await;
    let first_id = first["sessionId"].as_str().unwrap().to_string();
    assert_eq!(option_value(&first, "model"), "deepseek-v4-1-flash-1214");
    assert_eq!(
        first["models"]["currentModelId"],
        "deepseek-v4-1-flash-1214"
    );
    assert_eq!(option_value(&first, "thought_level"), "high");

    harness.faux.push_text("First reply.");
    client.prompt(&first_id, "Hello").await;
    let first_request = harness.faux.requests().pop().unwrap();
    assert_eq!(first_request.model.id, "deepseek-v4-1-flash-1214");
    assert_eq!(
        first_request.options.reasoning,
        Some(crate::agent::ThinkingLevel::High)
    );

    // Even when the desktop New Task pick is on the default model itself, a
    // new ACP session still starts at the model's recommended default level.
    harness
        .handle
        .set_thinking_level(
            None,
            "deepseek-v4-1-flash-1214",
            crate::agent::ThinkingLevel::Low,
        )
        .await
        .unwrap();
    let second = client
        .call("session/new", json!({"cwd": project, "mcpServers": []}))
        .await;
    let second_id = second["sessionId"].as_str().unwrap().to_string();
    assert_eq!(option_value(&second, "model"), "deepseek-v4-1-flash-1214");
    assert_eq!(option_value(&second, "thought_level"), "high");

    harness.faux.push_text("Second reply.");
    client.prompt(&second_id, "Run at default").await;
    let second_request = harness.faux.requests().pop().unwrap();
    assert_eq!(second_request.model.id, "deepseek-v4-1-flash-1214");
    assert_eq!(
        second_request.options.reasoning,
        Some(crate::agent::ThinkingLevel::High)
    );

    // Explicit ACP thinking selection on the session still takes effect.
    let updated = client
        .call(
            "session/set_config_option",
            json!({"sessionId": second_id, "configId": "thought_level", "value": "low"}),
        )
        .await;
    assert_eq!(option_value(&updated, "thought_level"), "low");
    harness.faux.push_text("Third reply.");
    client.prompt(&second_id, "Run at low").await;
    let third_request = harness.faux.requests().pop().unwrap();
    assert_eq!(third_request.model.id, "deepseek-v4-1-flash-1214");
    assert_eq!(
        third_request.options.reasoning,
        Some(crate::agent::ThinkingLevel::Low)
    );

    client.shutdown().await;
    finish(serving).await;
}

/// A model picked elsewhere reaches the client with every option, the new
/// model's thinking levels included: the update replaces the client's list.
#[tokio::test]
async fn a_model_picked_elsewhere_keeps_the_thinking_option() {
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {"id": "reasoner", "reasoning": {"supported_efforts": ["low", "high", "max"], "default_effort": "high"}},
                {"id": "always-on", "reasoning": {"supported_efforts": ["low", "high"], "mandatory": true, "default_effort": "low"}},
            ],
            "aliases": [],
        }))
        .await;
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;

    harness
        .handle
        .set_task_model(&session_id, "always-on")
        .await
        .unwrap();
    client
        .wait_for_updates("the model picked elsewhere", |updates| {
            updates
                .iter()
                .any(|update| update["update"]["sessionUpdate"] == "config_option_update")
        })
        .await;
    let updates = client.take("config_option_update");
    let options = updates[0]["update"]["configOptions"].as_array().unwrap();
    let option = |id: &str| {
        options
            .iter()
            .find(|option| option["id"] == id)
            .unwrap_or_else(|| panic!("the update keeps the {id} option: {options:?}"))
    };
    assert_eq!(option("model")["currentValue"], "always-on");
    let thinking = option("thought_level");
    assert_eq!(thinking["currentValue"], "low");
    assert_eq!(
        thinking["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["value"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["low", "high"]
    );

    client.shutdown().await;
    finish(serving).await;
}

/// A level picked elsewhere for a started task's next model leaves the
/// session on its own model's levels.
#[tokio::test]
async fn a_level_picked_for_the_next_model_keeps_the_models_own_levels() {
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {"id": "reasoner", "reasoning": {"supported_efforts": ["low", "high", "max"], "default_effort": "high"}},
                {"id": "always-on", "reasoning": {"supported_efforts": ["low", "high"], "mandatory": true, "default_effort": "low"}},
            ],
            "aliases": [],
        }))
        .await;
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;
    harness.faux.push_text("Done.");
    client.prompt(&session_id, "Start").await;
    client.take("config_option_update");

    harness
        .handle
        .set_thinking_level(
            Some(&session_id),
            "always-on",
            crate::agent::ThinkingLevel::High,
        )
        .await
        .unwrap();
    client
        .wait_for_updates("the level picked elsewhere", |updates| {
            updates
                .iter()
                .any(|update| update["update"]["sessionUpdate"] == "config_option_update")
        })
        .await;
    let updates = client.take("config_option_update");
    let options = updates[0]["update"]["configOptions"].as_array().unwrap();
    let option = |id: &str| {
        options
            .iter()
            .find(|option| option["id"] == id)
            .unwrap_or_else(|| panic!("the update keeps the {id} option: {options:?}"))
    };
    assert_eq!(option("model")["currentValue"], "reasoner");
    assert_eq!(
        option("thought_level")["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["value"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["off", "low", "high", "max"]
    );

    client.shutdown().await;
    finish(serving).await;
}

/// Models picked here and elsewhere at once never pair one model with
/// another's thinking levels, in a response or in an update.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_model_picks_keep_each_models_own_levels() {
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {"id": "reasoner", "reasoning": {"supported_efforts": ["low", "high", "max"], "default_effort": "high"}},
                {"id": "always-on", "reasoning": {"supported_efforts": ["low", "high"], "mandatory": true, "default_effort": "low"}},
            ],
            "aliases": [],
        }))
        .await;
    let levels_of = |model: &str| match model {
        "reasoner" => vec!["off", "low", "high", "max"],
        "always-on" => vec!["low", "high"],
        other => panic!("unexpected model {other}"),
    };
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;

    let mut lists = Vec::new();
    for round in 0..60 {
        let (here, elsewhere) = if round % 2 == 0 {
            ("always-on", "reasoner")
        } else {
            ("reasoner", "always-on")
        };
        let (picked, set) = tokio::join!(
            client.call(
                "session/set_config_option",
                json!({"sessionId": session_id, "configId": "model", "value": here}),
            ),
            harness.handle.set_task_model(&session_id, elsewhere),
        );
        set.unwrap();
        lists.push(picked["configOptions"].clone());
    }
    client.call("session/list", json!({})).await;
    lists.extend(
        client
            .take("config_option_update")
            .into_iter()
            .map(|update| update["update"]["configOptions"].clone()),
    );
    for list in &lists {
        let options = list.as_array().unwrap();
        let option = |id: &str| {
            options
                .iter()
                .find(|option| option["id"] == id)
                .unwrap_or_else(|| panic!("the list has the {id} option: {list}"))
        };
        let model = option("model")["currentValue"].as_str().unwrap();
        let levels: Vec<&str> = option("thought_level")["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|level| level["value"].as_str().unwrap())
            .collect();
        assert_eq!(levels, levels_of(model), "{list}");
    }

    client.shutdown().await;
    finish(serving).await;
}

/// Models the task cannot take mid-turn leave the session on its own, even
/// when the refused picks overlap: the next turn still runs on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn models_refused_mid_turn_leave_the_session_on_its_model() {
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [{"id": "glm-5-3"}, {"id": "kimi-k3"}, {"id": "qwen-4"}],
            "aliases": [],
        }))
        .await;
    harness.faux.push_hang();
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;
    let prompt = client
        .request(
            "session/prompt",
            json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "Wait"}]}),
        )
        .await;
    eventually(|| !harness.faux.requests().is_empty()).await;

    let mut picks = Vec::new();
    for model in ["kimi-k3", "qwen-4"].repeat(8) {
        picks.push(
            client
                .request(
                    "session/set_config_option",
                    json!({"sessionId": session_id, "configId": "model", "value": model}),
                )
                .await,
        );
    }
    // The picks may be answered in either order.
    tokio::time::timeout(Duration::from_secs(30), async {
        while !picks.is_empty() {
            let message = client.receive().await;
            let Some(id) = message.get("id").and_then(Value::as_u64) else {
                continue;
            };
            if message.get("method").is_none() && picks.contains(&id) {
                assert!(message.get("error").is_some(), "{message}");
                picks.retain(|pick| *pick != id);
            }
        }
    })
    .await
    .expect("both picks should be answered within 30s");
    client
        .notification("session/cancel", json!({"sessionId": session_id}))
        .await;
    let cancelled = client.response(prompt).await;
    assert_eq!(
        cancelled["result"]["stopReason"], "cancelled",
        "{cancelled}"
    );

    harness.faux.push_text("Still here.");
    let result = client.prompt(&session_id, "Again").await;
    assert_eq!(result["stopReason"], "end_turn", "{result}");
    let models: Vec<String> = harness
        .faux
        .requests()
        .iter()
        .map(|request| request.model.id.clone())
        .collect();
    assert_eq!(models, ["glm-5-3", "glm-5-3"]);

    client.shutdown().await;
    finish(serving).await;
}

/// `session/cancel` stops a turn in progress; the next prompt runs.
#[tokio::test]
async fn cancel_stops_the_turn_in_progress() {
    let harness = Harness::new().await;
    harness.faux.push_hang();
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;
    let id = client
        .request(
            "session/prompt",
            json!({"sessionId": session_id, "prompt": [{"type": "text", "text": "Wait"}]}),
        )
        .await;
    eventually(|| !harness.faux.requests().is_empty()).await;
    client
        .notification("session/cancel", json!({"sessionId": session_id}))
        .await;
    let cancelled = client.response(id).await;
    assert_eq!(
        cancelled["result"]["stopReason"], "cancelled",
        "{cancelled}"
    );

    harness.faux.push_text("Ready now.");
    let result = client.prompt(&session_id, "Answer").await;
    assert_eq!(result["stopReason"], "end_turn");
    client.shutdown().await;
    finish(serving).await;
}

/// A failed turn tells its error once and still ends the turn: a client may
/// take an error response as a turn that changed nothing, and retry it.
#[tokio::test]
async fn a_failed_turn_tells_its_error_and_ends_the_turn() {
    let harness = Harness::new().await;
    harness.faux.push_error("Maple credits are exhausted");
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;
    let result = client.prompt(&session_id, "Hi").await;
    assert_eq!(result["stopReason"], "end_turn");
    let messages = client.texts("agent_message_chunk");
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(
        messages[0].1.contains("credits"),
        "the failure is told: {messages:?}"
    );
    client.shutdown().await;
    finish(serving).await;
}

/// `/compact` summarizes the task's history without a model turn of its
/// own, and says so; a history all recent enough to keep is left as it is.
#[tokio::test]
async fn the_compact_command_says_what_it_did() {
    let harness = Harness::new().await;
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;
    harness.faux.push_text("Short.");
    client.prompt(&session_id, "Hi").await;
    client.updates.clear();
    let result = client.prompt(&session_id, "/compact").await;
    assert_eq!(result["stopReason"], "end_turn");
    let messages = client.texts("agent_message_chunk");
    assert_eq!(messages[0].1, "Nothing to compact yet.\n");

    // A long history is summarized.
    harness.faux.push_text(&"A long answer. ".repeat(8_000));
    client.prompt(&session_id, "Tell me everything").await;
    // The summary of the history before the cut, and of the turn it cuts.
    harness.faux.push_text("The user asked for everything.");
    harness.faux.push_text("The answer went on at length.");
    client.updates.clear();
    let result = client.prompt(&session_id, "/compact").await;
    assert_eq!(result["stopReason"], "end_turn");
    let messages = client.texts("agent_message_chunk");
    assert_eq!(messages[0].1, "Compaction completed.\n");
    client.shutdown().await;
    finish(serving).await;
}

/// Images reach every model: a model the catalog does not mark as seeing
/// images gets each one through the read_image helper. The scripted
/// runtime's catalog cannot be reached, which fails closed to the helper.
#[tokio::test]
async fn prompt_images_travel_through_the_read_image_helper() {
    let harness = Harness::new().await;
    harness.faux.push_text("A single pixel.");
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;
    let result = client
        .call(
            "session/prompt",
            json!({
                "sessionId": session_id,
                "prompt": [
                    {"type": "text", "text": "What do you see?"},
                    {"type": "image", "data": "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptVAAAADElEQVR4nGNgYGAAAAAEAAH2FzhVAAAAAELFTkSuQmCC", "mimeType": "image/png"},
                ],
            }),
        )
        .await;
    assert_eq!(result["stopReason"], "end_turn");
    let detail = harness.handle.load_session(session_id).await.unwrap();
    let item = detail
        .timeline
        .iter()
        .find(|item| item.role.as_deref() == Some("user"))
        .unwrap();
    assert_eq!(item.text.as_deref(), Some("What do you see?"));
    let attachment = &item.input.as_ref().unwrap()["attachments"][0];
    assert_eq!(attachment["name"], "acp-image-1.png");
    assert!(
        attachment["source"]
            .as_str()
            .unwrap()
            .starts_with("maple-attachment://"),
        "{attachment}"
    );
    // The model was told to look with read_image.
    let request = harness.faux.requests().pop().unwrap();
    let prompt = crate::agent::tests::last_user_text(&request);
    assert!(prompt.contains("read_image"), "{prompt}");
    client.shutdown().await;
    finish(serving).await;
}

/// Every turn runs on what the catalog says about the model, a turn
/// without images included: a vision model sees images, and the run and
/// its `usage_update` use the model's own window.
#[tokio::test]
async fn turns_run_on_the_catalogs_vision_and_context_window() {
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [{"id": "glm-5-3", "context_window": 64000, "max_context_tokens": 64000,
                      "capabilities": {"vision": true}}],
            "aliases": [],
        }))
        .await;
    harness.faux.push_text("Hello.");
    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    let session_id = client.new_session(harness.project.path()).await;
    let result = client.prompt(&session_id, "Hi").await;
    assert_eq!(result["stopReason"], "end_turn");

    let request = harness.faux.requests().pop().unwrap();
    assert!(request.model.supports_images());
    assert_eq!(request.model.context_window, 64_000);
    // read_image shows a model that sees the image itself.
    let read_image = pi_ai::transcript::current_tools(&request.context.messages)
        .into_iter()
        .find(|tool| tool.name == "read_image")
        .unwrap();
    assert_eq!(read_image.parameters["required"], json!(["source"]));
    let usage = client.take("usage_update");
    assert_eq!(usage.last().unwrap()["update"]["size"], 64_000);
    client.shutdown().await;
    finish(serving).await;
}

/// A project with guidance of its own asks the caller's user once whether
/// to trust it, before the first turn, and keeps the answer.
#[tokio::test]
async fn project_trust_is_asked_once_and_kept() {
    let harness = Harness::new().await;
    let project = harness.project.path().to_path_buf();
    let skill = project.join(".claude/skills/deploy/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: deploy\ndescription: Deploy the project\n---\nDeploy it.",
    )
    .unwrap();
    let answer: Answer = Box::new(|method, params| {
        assert_eq!(method, "session/request_permission");
        assert_eq!(params["options"][0]["optionId"], "keep_untrusted");
        json!({"outcome": {"outcome": "selected", "optionId": "trust_project"}})
    });
    let (mut client, serving) = connect(&harness.handle, answer);
    client.initialize(json!({})).await;
    let session_id = client.new_session(&project).await;
    harness.faux.push_text("Trusted.");
    let result = client.prompt(&session_id, "Hi").await;
    assert_eq!(result["stopReason"], "end_turn");
    assert_eq!(client.requests, ["session/request_permission"]);
    let status = harness
        .handle
        .get_project_trust(project.to_string_lossy().into_owned())
        .await
        .unwrap();
    assert_eq!(status.decision, Some(true));
    // The project's skill is offered to the model now.
    let system =
        pi_ai::transcript::current_system_prompt(&harness.faux.requests()[0].context.messages);
    assert!(system.contains("deploy"), "{system}");

    harness.faux.push_text("Again.");
    client.prompt(&session_id, "Hi again").await;
    assert_eq!(client.requests.len(), 1, "asked once");
    client.shutdown().await;
    finish(serving).await;
}

#[test]
fn session_ids_are_canonicalized_and_empty_ids_are_rejected() {
    assert_eq!(
        canonical_session_id(&SessionId::new("  task-123  ")).unwrap(),
        "task-123"
    );
    assert!(canonical_session_id(&SessionId::new(" \n\t ")).is_err());
}

fn session_summary(id: &str) -> AgentSessionSummary {
    AgentSessionSummary {
        id: id.to_string(),
        title: id.to_string(),
        project_root: "/tmp/project".to_string(),
        created_ms: 1,
        updated_ms: 1,
        message_count: 0,
        model: Some("model".to_string()),
        thinking_level: None,
        web_enabled: false,
        permission_mode: Default::default(),
        state: AgentTaskState::Active,
        acp: false,
        config_revision: None,
    }
}

/// Only a missing task is refused.
#[test]
fn session_load_preflight_rejects_missing_tasks() {
    let sessions = [session_summary("one"), session_summary("two")];
    for id in ["one", "two"] {
        assert_eq!(find_acp_session(&sessions, id).unwrap().id, id);
    }
    assert!(
        find_acp_session(&sessions, "missing")
            .unwrap_err()
            .contains("does not exist")
    );
}

#[tokio::test]
async fn session_operation_cancellation_keeps_close_behind_the_active_fence() {
    let connection_lifetime = CancellationToken::new();
    let operation = AcpSessionOperation::new(&connection_lifetime, 1);
    let active = Arc::clone(&operation.gate).lock_owned().await;
    let waiting_gate = Arc::clone(&operation.gate);
    let waiting = tokio::spawn(async move { waiting_gate.lock_owned().await });

    operation.cancellation.cancel();
    assert!(operation.cancellation.is_cancelled());
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished());

    drop(active);
    let closing = tokio::time::timeout(Duration::from_secs(1), waiting)
        .await
        .unwrap()
        .unwrap();
    drop(closing);
}

fn row(
    id: &str,
    item_type: &str,
    role: Option<&str>,
    text: &str,
    merge: &str,
) -> AgentTimelineItem {
    AgentTimelineItem {
        call_id: None,
        label: None,
        persisted: None,
        live: None,
        truncated: None,
        revision: 0,
        id: id.to_string(),
        item_type: item_type.to_string(),
        role: role.map(str::to_string),
        title: None,
        text: Some(text.to_string()),
        status: None,
        input: None,
        output: None,
        created_ms: 1,
        merge: merge.to_string(),
    }
}

#[test]
fn completed_replayed_tool_prefers_result_over_request_summary() {
    let item = AgentTimelineItem {
        call_id: None,
        label: None,
        persisted: None,
        live: None,
        truncated: None,
        revision: 0,
        id: "tool-1".to_string(),
        item_type: "tool".to_string(),
        role: Some("assistant".to_string()),
        title: Some("Terminal".to_string()),
        text: Some("listing project root".to_string()),
        status: Some("completed".to_string()),
        input: Some(json!({ "command": "pwd" })),
        output: Some(json!({ "text": "/tmp/project" })),
        created_ms: 1,
        merge: "replace".to_string(),
    };
    let mut projection = AcpProjection::default();
    let encoded = serde_json::to_value(acp_tool_update(&item, &mut projection)).unwrap();

    assert_eq!(timeline_tool_text(&item).as_deref(), Some("/tmp/project"));
    assert_eq!(encoded["content"][0]["content"]["text"], "/tmp/project");
    assert_eq!(encoded["rawInput"]["command"], "pwd");
}

#[test]
fn a_completion_of_a_frozen_historical_tool_is_an_update_without_retaining_all_ids() {
    let mut projection = AcpProjection::default();
    projection.note_replayed_history("task", 4, 20);
    let mut completed = row("legacy-tool", "tool", Some("assistant"), "", "replace");
    completed.status = Some("completed".into());
    completed.output = Some(json!({"text":"Done"}));
    completed.persisted = Some(crate::agent::AgentPersistedRowIdentity {
        task_id: "task".into(),
        rows_epoch: 4,
        row_seq: 20,
        update_seq: 99,
    });
    completed.live = Some(crate::agent::AgentLiveRowIdentity {
        run_id: "run".into(),
        occurrence: 7,
    });
    assert!(matches!(
        timeline_update(&completed, &mut projection, true),
        Some(SessionUpdate::ToolCallUpdate(_))
    ));

    let mut later = completed.clone();
    later.live = Some(crate::agent::AgentLiveRowIdentity {
        run_id: "run".into(),
        occurrence: 8,
    });
    later.persisted.as_mut().unwrap().row_seq = 21;
    assert!(matches!(
        timeline_update(&later, &mut projection, true),
        Some(SessionUpdate::ToolCall(_))
    ));
    let mut other_epoch = completed;
    other_epoch.live = Some(crate::agent::AgentLiveRowIdentity {
        run_id: "run".into(),
        occurrence: 9,
    });
    other_epoch.persisted.as_mut().unwrap().rows_epoch = 5;
    assert!(matches!(
        timeline_update(&other_epoch, &mut projection, true),
        Some(SessionUpdate::ToolCall(_))
    ));
}

#[test]
fn retained_projection_limits_fail_explicitly_without_capping_ephemeral_history_rows() {
    let first = row("a", "message", Some("assistant"), "123", "replace");
    let second = row("b", "message", Some("assistant"), "456", "replace");
    let mut count_limited = AcpProjection::default();
    assert!(
        convert::checked_timeline_update_with_limits(&first, &mut count_limited, true, 1, 100)
            .unwrap()
            .is_some()
    );
    assert_eq!(
        convert::checked_timeline_update_with_limits(&second, &mut count_limited, true, 1, 100)
            .unwrap_err(),
        convert::ACP_PROJECTION_LIMIT_MESSAGE
    );
    let mut byte_limited = AcpProjection::default();
    assert_eq!(
        convert::checked_timeline_update_with_limits(&first, &mut byte_limited, true, 100, 3)
            .unwrap_err(),
        convert::ACP_PROJECTION_LIMIT_MESSAGE
    );
    // A finalized frozen row uses its own disposable projection and retains
    // the independent reconstruction allowance, not the session state cap.
    assert!(timeline_update(&first, &mut AcpProjection::default(), true).is_some());
}

#[test]
fn main_and_external_live_rows_keep_text_prefixes_and_one_tool_identity() {
    let mut projection = AcpProjection::default();
    let mut main = row(
        "main-text",
        "message",
        Some("assistant"),
        "Hello",
        "replace",
    );
    main.live = Some(crate::agent::AgentLiveRowIdentity {
        run_id: "main".into(),
        occurrence: 1,
    });
    let first = checked_timeline_update(&main, &mut projection, true)
        .unwrap()
        .unwrap();
    let mut text = serde_json::to_value(&first).unwrap()["content"]["text"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut tool = row("tool", "tool", Some("assistant"), "", "replace");
    tool.status = Some("running".into());
    tool.live = Some(crate::agent::AgentLiveRowIdentity {
        run_id: "main".into(),
        occurrence: 2,
    });
    let announced = checked_timeline_update(&tool, &mut projection, true)
        .unwrap()
        .unwrap();
    let announced_id = serde_json::to_value(&announced).unwrap()["toolCallId"].clone();
    // The source receipt arrives after the first live announcement, then an
    // external agent repaints that same persisted tool through its own run.
    tool.persisted = Some(crate::agent::AgentPersistedRowIdentity {
        task_id: "task".into(),
        rows_epoch: 1,
        row_seq: 9,
        update_seq: 9,
    });
    assert!(matches!(
        checked_timeline_update(&tool, &mut projection, true).unwrap(),
        Some(SessionUpdate::ToolCallUpdate(_))
    ));
    tool.live = Some(crate::agent::AgentLiveRowIdentity {
        run_id: "external-agent".into(),
        occurrence: 1,
    });
    let external = checked_timeline_update(&tool, &mut projection, true)
        .unwrap()
        .unwrap();
    assert!(matches!(&external, SessionUpdate::ToolCallUpdate(_)));
    assert_eq!(
        serde_json::to_value(external).unwrap()["toolCallId"],
        announced_id
    );
    main.text = Some("Hello world".into());
    let suffix = checked_timeline_update(&main, &mut projection, true)
        .unwrap()
        .unwrap();
    text.push_str(
        serde_json::to_value(suffix).unwrap()["content"]["text"]
            .as_str()
            .unwrap(),
    );
    assert_eq!(text, "Hello world");
    assert!(
        checked_timeline_update(&main, &mut projection, true)
            .unwrap()
            .is_none()
    );
    tool.status = Some("completed".into());
    let completed = checked_timeline_update(&tool, &mut projection, true)
        .unwrap()
        .unwrap();
    assert_eq!(
        serde_json::to_value(completed).unwrap()["toolCallId"],
        announced_id
    );
}

#[test]
fn slash_commands_parse_like_the_desktop_composer() {
    assert_eq!(
        parse_slash_command("/compact"),
        Some(("compact".to_string(), "".to_string()))
    );
    assert_eq!(
        parse_slash_command("  /skill-name some args  "),
        Some(("skill-name".to_string(), "some args".to_string()))
    );
    assert_eq!(parse_slash_command("plain text"), None);
    assert_eq!(parse_slash_command("/"), None);
    assert_eq!(parse_slash_command("/a/b nested"), None);
    assert_eq!(parse_slash_command("not/leading"), None);
}

#[test]
fn available_commands_lead_with_the_built_ins_plus_skills() {
    let encoded =
        serde_json::to_value(acp_available_commands(&[crate::agent::AgentSlashCommand {
            name: "worklog".to_string(),
            description: "Publish a coding update".to_string(),
            input_hint: None,
        }]))
        .unwrap();
    assert_eq!(encoded["sessionUpdate"], "available_commands_update");
    let commands = encoded["availableCommands"].as_array().unwrap();
    assert_eq!(commands[0]["name"], "compact");
    assert_eq!(commands[1]["name"], "worklog");
    assert_eq!(commands[1]["description"], "Publish a coding update");
}

#[test]
fn failed_replayed_tool_preserves_result_and_failure_badge_message() {
    let mut projection = AcpProjection::default();
    let pending = AgentTimelineItem {
        call_id: None,
        label: None,
        persisted: None,
        live: None,
        truncated: None,
        revision: 0,
        id: "tool-1".to_string(),
        item_type: "tool".to_string(),
        role: Some("assistant".to_string()),
        title: Some("Terminal".to_string()),
        text: Some("running command".to_string()),
        status: Some("pending".to_string()),
        input: Some(json!({ "command": "false" })),
        output: None,
        created_ms: 1,
        merge: "replace".to_string(),
    };
    let _ = acp_tool_update(&pending, &mut projection);
    let failed = AgentTimelineItem {
        text: Some("running command".to_string()),
        status: Some("failed".to_string()),
        output: Some(json!({
            "text": "command exited with status 1",
            "isError": true,
        })),
        ..pending
    };
    let encoded = serde_json::to_value(acp_tool_update(&failed, &mut projection)).unwrap();

    assert_eq!(encoded["sessionUpdate"], "tool_call_update");
    assert_eq!(
        encoded["content"][0]["content"]["text"],
        "command exited with status 1"
    );
    assert_eq!(
        encoded["rawOutput"]["message"],
        "command exited with status 1"
    );
}

#[test]
fn usage_update_carries_context_tokens_and_window() {
    let encoded = serde_json::to_value(SessionUpdate::UsageUpdate(UsageUpdate::new(
        53_000, 200_000,
    )))
    .unwrap();
    assert_eq!(encoded["sessionUpdate"], "usage_update");
    assert_eq!(encoded["used"], 53_000);
    assert_eq!(encoded["size"], 200_000);
    assert!(encoded.get("cost").is_none());
}

#[test]
fn prompt_usage_serializes_one_turn_without_session_accumulation() {
    let turn = AgentRunUsage {
        input_tokens: 10,
        output_tokens: 4,
        total_tokens: 14,
        cached_read_tokens: 3,
        cached_write_tokens: 1,
    };
    let encoded = serde_json::to_value(acp_usage(turn)).unwrap();

    assert_eq!(encoded["inputTokens"], 10);
    assert_eq!(encoded["outputTokens"], 4);
    assert_eq!(encoded["totalTokens"], 14);
    assert_eq!(encoded["cachedReadTokens"], 3);
    assert_eq!(encoded["cachedWriteTokens"], 1);
}

/// The model selector is the only config option, and offers every model.
#[test]
fn model_selector_offers_every_model() {
    let models = vec!["model-a".to_string(), "model-b".to_string()];
    let options = serde_json::to_value(acp_config_options("model-b", &models)).unwrap();

    assert_eq!(
        options.as_array().unwrap().len(),
        1,
        "no mode option: {options}"
    );
    assert_eq!(options[0]["id"], "model");
    assert_eq!(options[0]["currentValue"], "model-b");
    assert_eq!(options[0]["options"].as_array().unwrap().len(), 2);
}

#[test]
fn streamed_message_chunks_keep_the_timeline_item_id() {
    let mut projection = AcpProjection::default();
    for (role, item_type, expected_variant) in [
        (Some("assistant"), "message", "agent_message_chunk"),
        (Some("thought"), "thinking", "agent_thought_chunk"),
    ] {
        let item = row(
            &format!("stable-{expected_variant}"),
            item_type,
            role,
            "delta",
            "append",
        );
        let update = timeline_update(&item, &mut projection, false).unwrap();
        let encoded = serde_json::to_value(update).unwrap();
        assert_eq!(encoded["sessionUpdate"], expected_variant);
        assert_eq!(encoded["messageId"], item.id);
    }
    // A live user message is the caller's own prompt; a replay sends it.
    let user = row("u1", "message", Some("user"), "Hi", "replace");
    assert!(timeline_update(&user, &mut projection, false).is_none());
    let replayed = serde_json::to_value(timeline_update(&user, &mut projection, true)).unwrap();
    assert_eq!(replayed["sessionUpdate"], "user_message_chunk");
    assert_eq!(replayed["messageId"], "u1");
}

/// A message streams as `append` rows, then settles as one `replace` row
/// with the whole text: only what did not stream goes then.
#[test]
fn a_settled_message_sends_only_what_did_not_stream() {
    let mut projection = AcpProjection::default();
    let mut sent = String::new();
    for (text, merge) in [
        ("", "append"),
        ("Hello", "append"),
        (", world", "append"),
        ("Hello, world", "replace"),
    ] {
        if let Some(update) = timeline_update(
            &row("a1-text", "message", Some("assistant"), text, merge),
            &mut projection,
            false,
        ) {
            let encoded = serde_json::to_value(update).unwrap();
            sent.push_str(encoded["content"]["text"].as_str().unwrap());
        }
    }
    assert_eq!(sent, "Hello, world");
    // A message that did not stream is sent whole when it settles.
    let settled = timeline_update(
        &row(
            "a2-text",
            "message",
            Some("assistant"),
            "All at once",
            "replace",
        ),
        &mut projection,
        false,
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(settled).unwrap()["content"]["text"],
        "All at once"
    );
}

#[test]
fn notices_reach_the_client_only_for_compaction_and_failures() {
    let mut projection = AcpProjection::default();
    let mut notice = row(
        "compaction-1",
        "system",
        Some("system"),
        "Earlier messages were summarized to make room in the context.",
        "replace",
    );
    notice.title = Some("Context compacted".to_string());
    let encoded =
        serde_json::to_value(timeline_update(&notice, &mut projection, true).unwrap()).unwrap();
    assert_eq!(encoded["sessionUpdate"], "agent_message_chunk");
    assert_eq!(encoded["content"]["text"], "Compaction completed.\n");
    // Other notices stay out of the ACP stream.
    let mut stopped = row(
        "stopped-1",
        "system",
        Some("system"),
        "Stopped by user",
        "replace",
    );
    stopped.title = Some("Agent notice".to_string());
    assert!(timeline_update(&stopped, &mut projection, true).is_none());
    // A stored failure replays as agent text; a live one waits for the end
    // of its run, which may still retry it.
    let failure = row(
        "a1-error",
        "error",
        Some("system"),
        "Maple credits are exhausted",
        "replace",
    );
    assert!(timeline_update(&failure, &mut projection, false).is_none());
    let encoded =
        serde_json::to_value(timeline_update(&failure, &mut projection, true).unwrap()).unwrap();
    assert_eq!(encoded["content"]["text"], "Maple credits are exhausted");
}

#[test]
fn project_trust_chooser_is_fail_closed_and_cannot_be_auto_accepted() {
    let encoded = serde_json::to_value(project_trust_permission_options()).unwrap();

    assert_eq!(
        encoded,
        json!([
            {
                "optionId": "keep_untrusted",
                "name": "Keep project trust disabled",
                "kind": "allow_once"
            },
            {
                "optionId": "trust_project",
                "name": "Trust this project",
                "kind": "allow_once"
            },
            { "optionId": "cancel", "name": "Cancel turn", "kind": "reject_once" }
        ])
    );
    assert_eq!(
        project_trust_permission_decision(&RequestPermissionOutcome::Selected(
            SelectedPermissionOutcome::new("keep_untrusted")
        )),
        Ok(Some(false))
    );
    assert_eq!(
        project_trust_permission_decision(&RequestPermissionOutcome::Selected(
            SelectedPermissionOutcome::new("trust_project")
        )),
        Ok(Some(true))
    );
    assert_eq!(
        project_trust_permission_decision(&RequestPermissionOutcome::Selected(
            SelectedPermissionOutcome::new("cancel")
        )),
        Ok(None)
    );
    assert_eq!(
        project_trust_permission_decision(&RequestPermissionOutcome::Cancelled),
        Ok(None)
    );
    assert!(
        project_trust_permission_decision(&RequestPermissionOutcome::Selected(
            SelectedPermissionOutcome::new("allow_always")
        ))
        .is_err()
    );
}

#[test]
fn project_trust_elicitation_is_session_scoped_reversible_and_defaults_off() {
    let request = project_trust_elicitation_request(
        SessionId::new("session-1"),
        Path::new("/tmp/maple-project"),
    );
    let encoded = serde_json::to_value(request).unwrap();

    assert_eq!(encoded["mode"], "form");
    assert_eq!(encoded["sessionId"], "session-1");
    assert_eq!(
        encoded["requestedSchema"]["required"],
        json!(["trustProject"])
    );
    assert_eq!(
        encoded["requestedSchema"]["properties"]["trustProject"]["type"],
        "boolean"
    );
    assert_eq!(
        encoded["requestedSchema"]["properties"]["trustProject"]["default"],
        false
    );
    assert!(
        encoded["message"]
            .as_str()
            .unwrap()
            .contains("Maple runs every tool call without asking")
    );
}

#[test]
fn form_elicitation_is_used_only_when_the_client_advertises_it() {
    let plain = InitializeRequest::new(agent_client_protocol::schema::ProtocolVersion::V1);
    assert!(!client_supports_form_elicitation(&plain));

    let mut form = InitializeRequest::new(agent_client_protocol::schema::ProtocolVersion::V1);
    form.client_capabilities = ClientCapabilities::new()
        .elicitation(ElicitationCapabilities::new().form(ElicitationFormCapabilities::new()));
    assert!(client_supports_form_elicitation(&form));
}

#[cfg(unix)]
#[tokio::test]
async fn outbound_tracker_releases_credit_only_after_a_socket_write_acknowledgement() {
    use futures_util::SinkExt as _;
    use tokio::io::AsyncReadExt as _;

    let tracker = AcpOutboundTracker::with_limits(1, 1024);
    let cancellation = CancellationToken::new();
    let first = tracker.reserve(1, &cancellation).await.unwrap();
    tracker
        .pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push_back(first);

    let waiting_tracker = Arc::clone(&tracker);
    let waiting_cancellation = cancellation.clone();
    let waiting =
        tokio::spawn(async move { waiting_tracker.reserve(1, &waiting_cancellation).await });
    tokio::task::yield_now().await;
    assert!(!waiting.is_finished());

    let line = r#"{"jsonrpc":"2.0","method":"session/update","params":{}}"#;
    let (writer, mut reader) = tokio::io::duplex(1024);
    let mut sink = Box::pin(tracked_outgoing_lines(writer, Arc::clone(&tracker)));
    sink.send(line.to_string()).await.unwrap();
    let mut written = vec![0_u8; line.len() + 1];
    reader.read_exact(&mut written).await.unwrap();
    assert_eq!(written, format!("{line}\n").into_bytes());

    let second = waiting.await.unwrap().unwrap();
    drop(second);
}

#[tokio::test]
async fn cancelled_trust_chooser_retains_credit_until_the_orphan_request_settles() {
    let tracker = AcpOutboundTracker::with_limits(1, 1024);
    let cancellation = CancellationToken::new();
    let first = tracker.reserve(1, &cancellation).await.unwrap();
    let (settled_tx, settled_rx) = tokio::sync::oneshot::channel::<()>();
    retain_cancelled_caller_request(
        async move {
            let _ = settled_rx.await;
        },
        first,
    );

    assert!(
        tokio::time::timeout(Duration::from_millis(10), tracker.reserve(1, &cancellation))
            .await
            .is_err()
    );

    settled_tx.send(()).unwrap();
    let second = tokio::time::timeout(Duration::from_secs(1), tracker.reserve(1, &cancellation))
        .await
        .unwrap()
        .unwrap();
    drop(second);
}

#[test]
fn outbound_credit_acknowledges_only_session_updates() {
    assert!(is_session_update_line(
        r#"{"jsonrpc":"2.0","method":"session/update","params":{}}"#
    ));
    assert!(!is_session_update_line(
        r#"{"jsonrpc":"2.0","id":1,"result":{}}"#
    ));
}

#[test]
fn project_root_resolves_to_the_canonical_path() {
    let root = tempfile::tempdir().unwrap();
    let project = root.path().join("project");
    std::fs::create_dir(&project).unwrap();

    assert_eq!(
        resolve_project_root(&project).unwrap(),
        project.canonicalize().unwrap()
    );
}

#[test]
fn project_root_rejects_relative_and_missing_paths() {
    let root = tempfile::tempdir().unwrap();

    assert!(resolve_project_root(Path::new("relative/project")).is_err());
    assert!(resolve_project_root(&root.path().join("missing")).is_err());
}

#[test]
fn a_stdio_mcp_server_keeps_its_exact_words_and_environment() {
    let server = McpServer::Stdio(
        McpServerStdio::new("editor", "/bin/sh")
            .args(vec![
                "-c".to_string(),
                "echo \"it's\" ~/x".to_string(),
                String::new(),
            ])
            .env(vec![EnvVariable::new("EDITOR_TOKEN", "synthetic value")]),
    );

    let prepared = prepare_session_mcp(&[server]).unwrap();
    assert!(prepared.acp.is_empty());
    let servers = prepared.direct;
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].name, "editor");
    assert!(servers[0].enabled);
    match &servers[0].transport {
        crate::agent::AgentMcpTransport::Stdio {
            command,
            argv,
            environment,
        } => {
            assert_eq!(command, "/bin/sh", "arguments stay out of the shown line");
            assert_eq!(argv, &["/bin/sh", "-c", "echo \"it's\" ~/x", ""]);
            assert_eq!(environment.len(), 1);
            assert_eq!(environment[0].key, "EDITOR_TOKEN");
            assert_eq!(environment[0].value, "synthetic value");
        }
        other => panic!("a stdio server stays stdio, not {other:?}"),
    }
}

#[test]
fn an_http_mcp_server_runs_beside_the_tasks_own() {
    let server = McpServer::Http(McpServerHttp::new("remote", "https://remote.example/mcp"));
    let prepared = prepare_session_mcp(&[server]).unwrap();
    assert_eq!(prepared.direct.len(), 1);
    assert!(prepared.acp.is_empty());
    assert_eq!(prepared.direct[0].name, "remote");
    assert!(prepared.direct[0].enabled);
    assert!(matches!(
        &prepared.direct[0].transport,
        crate::agent::AgentMcpTransport::StreamableHttp { url, .. } if url == "https://remote.example/mcp"
    ));
}

#[test]
fn an_acp_mcp_server_is_prepared_for_the_connection_itself() {
    let server = McpServer::Acp(McpServerAcp::new("t3-code", "t3-code"));
    let prepared = prepare_session_mcp(&[server]).unwrap();
    assert!(prepared.direct.is_empty());
    assert_eq!(prepared.acp.len(), 1);
    assert_eq!(prepared.acp[0].name, "t3-code");
    assert_eq!(prepared.acp[0].server_id, "t3-code");
}

#[test]
fn prompt_blocks_keep_their_order() {
    let blocks = vec![
        ContentBlock::Text(TextContent::new("[Base]\nbase")),
        ContentBlock::Text(TextContent::new("[System]\nsystem")),
    ];
    assert_eq!(
        prompt_text(&blocks).unwrap(),
        "[Base]\nbase\n\n[System]\nsystem"
    );
}

#[test]
fn retained_terminal_results_preserve_all_stop_states() {
    let completed = prompt_result_from_terminal(AgentRunTerminal::Completed).unwrap();
    assert_eq!(
        serde_json::to_value(completed).unwrap()["stopReason"],
        "end_turn"
    );

    let cancelled = prompt_result_from_terminal(AgentRunTerminal::Cancelled).unwrap();
    assert_eq!(
        serde_json::to_value(cancelled).unwrap()["stopReason"],
        "cancelled"
    );

    let failed = prompt_result_from_terminal(AgentRunTerminal::Failed).unwrap();
    assert_eq!(
        serde_json::to_value(failed).unwrap()["stopReason"],
        "end_turn"
    );
}

#[tokio::test]
async fn eof_detaches_from_an_active_shared_run_and_another_client_can_cancel_it() {
    let harness = Harness::new().await;
    harness.faux.push_hang();
    let (mut first, first_serving) = connect(&harness.handle, no_answers());
    let initialize = first.initialize(json!({})).await;
    assert!(initialize["agentCapabilities"]["sessionCapabilities"]["close"].is_null());
    let task = first.new_session(harness.project.path()).await;
    first
        .request(
            "session/prompt",
            json!({"sessionId": task, "prompt": [{"type": "text", "text": "Wait"}]}),
        )
        .await;
    crate::agent::tests::eventually(|| !harness.faux.requests().is_empty()).await;
    drop(first);
    finish(first_serving).await;
    assert!(
        harness
            .handle
            .status()
            .await
            .unwrap()
            .active_runs
            .contains_key(&task)
    );

    let (mut second, second_serving) = connect(&harness.handle, no_answers());
    second.initialize(json!({})).await;
    second
        .call(
            "session/load",
            json!({"sessionId": task, "cwd": harness.project.path(), "mcpServers": []}),
        )
        .await;
    second
        .send_line(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": task}}),
        )
        .await;
    // A subsequent request is ordered after the cancellation notification.
    second.call("session/list", json!({})).await;
    assert!(
        !harness
            .handle
            .status()
            .await
            .unwrap()
            .active_runs
            .contains_key(&task)
    );
    drop(second);
    finish(second_serving).await;
}

#[tokio::test]
async fn steering_uses_the_shared_adapter_extension_and_preserves_idle_fallback() {
    let harness = Harness::new().await;
    let (mut client, serving) = connect(
        &harness.handle,
        Box::new(|method, _| {
            assert_eq!(method, "elicitation/create");
            json!({"action": "cancel"})
        }),
    );
    let initialize = client
        .initialize(json!({"elicitation": {"form": {}}}))
        .await;
    assert_eq!(initialize["_meta"]["steering"]["supported"], true);
    let task = client.new_session(harness.project.path()).await;
    let idle = client.call("_session/steering", json!({"sessionId": task, "prompt": [{"type":"text", "text":"not consumed"}], "_meta":{"steering":{"idleBehavior":"promptRequired"}}})).await;
    assert_eq!(idle["outcome"], "promptRequired");
    assert!(harness.faux.requests().is_empty());

    // Hold the turn at a question until steering is acknowledged. A shell sleep
    // can finish before a busy runner sends the request (or be unavailable).
    let _responder = harness.handle.question_responder();
    let mut events = harness.handle.subscribe();
    harness.faux.push_message(vec![faux_tool_call(
        "request_user_input",
        json!({"question": "Continue?", "options": [{"label": "Yes"}]}),
    )]);
    harness
        .faux
        .push_text("I followed the updated instruction.");
    let prompt_id = client
        .request(
            "session/prompt",
            json!({"sessionId": task, "prompt": [{"type": "text", "text": "Start"}]}),
        )
        .await;
    let question_id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let crate::agent::AgentServiceEvent::Question {
                session_id,
                request_id,
                ..
            } = events.recv().await.unwrap()
                && session_id == task
            {
                break request_id;
            }
        }
    })
    .await
    .expect("the turn waits for an answer before steering");
    let steered = client.call("_session/steering", json!({"sessionId": task, "prompt": [{"type": "text", "text": "Now use the updated instruction"}]})).await;
    assert_eq!(steered["outcome"], "injected");
    assert!(
        harness
            .handle
            .answer_question_via_handle(&question_id, "Yes".into())
            .await
            .unwrap()
    );
    assert_eq!(
        client.response(prompt_id).await["result"]["stopReason"],
        "end_turn"
    );
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        crate::agent::tests::last_user_text(&requests[1]),
        "Now use the updated instruction"
    );
    let detail = harness.handle.load_session(task).await.unwrap();
    assert!(detail.timeline.iter().any(|item| {
        item.role.as_deref() == Some("user")
            && item
                .text
                .as_deref()
                .is_some_and(|text| text.contains("updated instruction"))
    }));
    drop(client);
    finish(serving).await;
}

#[tokio::test]
async fn joining_a_stream_replays_partial_once_then_follows_live_text() {
    let harness = Harness::with_faux(
        pi_ai::faux::FauxProvider::new().with_chunk_delay(Duration::from_millis(25)),
    )
    .await;
    let reply = "A running desktop task can be joined from an editor while its response is streaming, without losing the prefix or duplicating any later chunks.";
    harness.faux.push_text(reply);
    let task = harness.create_task().await;
    let _run = harness.send(&task, "Explain shared tasks").await;
    let snapshot = loop {
        let detail = harness.handle.load_session(task.clone()).await.unwrap();
        if detail.timeline.iter().any(|row| {
            row.role.as_deref() == Some("assistant")
                && row.text.as_ref().is_some_and(|text| !text.is_empty())
        }) {
            break detail;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    };
    let partial = snapshot
        .timeline
        .iter()
        .find(|row| row.role.as_deref() == Some("assistant"))
        .unwrap();
    assert!(partial.revision > 0 && snapshot.timeline_revision >= partial.revision);
    assert!(reply.starts_with(partial.text.as_deref().unwrap()));
    assert!(partial.text.as_ref().unwrap().len() < reply.len());

    let (mut client, serving) = connect(&harness.handle, no_answers());
    client.initialize(json!({})).await;
    client
        .call(
            "session/load",
            json!({"sessionId": task, "cwd": harness.project.path(), "mcpServers": []}),
        )
        .await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            client.call("session/list", json!({})).await;
            if !harness
                .handle
                .status()
                .await
                .unwrap()
                .active_runs
                .contains_key(&task)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    // Flush observer notifications issued before the final request.
    tokio::time::sleep(Duration::from_millis(50)).await;
    client.call("session/list", json!({})).await;
    let texts = client.texts("agent_message_chunk");
    assert_eq!(
        texts
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<String>(),
        reply
    );
    client.shutdown().await;
    finish(serving).await;
}

#[tokio::test]
async fn shared_updates_during_long_prompts_preserve_shared_session_delivery() {
    let harness = Harness::with_faux(
        pi_ai::faux::FauxProvider::new().with_chunk_delay(Duration::from_millis(2)),
    )
    .await;
    // More chunks than the runtime's broadcast capacity, while the client
    // keeps reading. A metadata update must not stall the observer behind
    // the originating prompt's whole-turn history gate.
    let reply = "word".repeat(400);
    // Keep the prompt active until both observer updates are received.
    // Chunk delays alone do not guarantee overlap on a busy Windows runner.
    let _responder = harness.handle.question_responder();
    let mut events = harness.handle.subscribe();
    harness.faux.push_message(vec![faux_tool_call(
        "request_user_input",
        json!({"question": "Continue?", "options": [{"label": "Yes"}]}),
    )]);
    harness.faux.push_text(&reply);
    let (mut client, serving) = connect(
        &harness.handle,
        Box::new(|method, _| {
            assert_eq!(method, "elicitation/create");
            json!({"action": "cancel"})
        }),
    );
    client
        .initialize(json!({"elicitation": {"form": {}}}))
        .await;
    let task = client.new_session(harness.project.path()).await;
    let first = client
        .request(
            "session/prompt",
            json!({"sessionId": task, "prompt": [{"type": "text", "text": "First turn"}]}),
        )
        .await;
    let question_id = tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            if let crate::agent::AgentServiceEvent::Question {
                session_id,
                request_id,
                ..
            } = events.recv().await.unwrap()
                && session_id == task
            {
                break request_id;
            }
        }
    })
    .await
    .expect("the turn waits for an answer before observer updates");
    client
        .wait_for_updates("the prompt announces its tool call", |updates| {
            updates
                .iter()
                .any(|update| update["update"]["sessionUpdate"] == "tool_call")
        })
        .await;
    let call_id = client
        .updates
        .iter()
        .find(|update| update["update"]["sessionUpdate"] == "tool_call")
        .unwrap()["update"]["toolCallId"]
        .as_str()
        .unwrap()
        .to_string();
    // External-agent activity is published outside the originating run's
    // stream. It must reach this client without waiting for its prompt to end.
    let activity: AgentTimelineItem = serde_json::from_value(json!({
        "id": call_id, "itemType": "tool", "role": "assistant",
        "status": "running", "output": {"text": "External agent is working"},
        "createdMs": 0, "merge": "replace"
    }))
    .unwrap();
    harness.emit_timeline_item(&task, activity);
    let title = "A title arriving while the reply streams";
    // Repeating an unchanged title must also leave the observer draining.
    for _ in 0..2 {
        harness
            .handle
            .rename_session(
                crate::maple_api::test_maple_api_session("slice@example.com"),
                crate::agent::AgentRenameSessionRequest {
                    session_id: task.clone(),
                    title: title.into(),
                },
            )
            .await
            .unwrap();
    }
    client
        .wait_for_updates(
            "observer updates arrive before the prompt can finish",
            |updates| {
                updates
                    .iter()
                    .any(|update| update["update"]["title"] == title)
                    && updates.iter().any(|update| {
                        update["update"]["toolCallId"] == call_id
                            && update["update"]["content"][0]["content"]["text"]
                                == "External agent is working"
                    })
            },
        )
        .await;
    assert!(
        harness
            .handle
            .answer_question_via_handle(&question_id, "Yes".into())
            .await
            .unwrap()
    );
    assert_eq!(
        client.response(first).await["result"]["stopReason"],
        "end_turn"
    );
    let title_position = client
        .updates
        .iter()
        .position(|update| update["update"]["title"] == title)
        .expect("the new title is delivered during the reply");
    let last_text = client
        .updates
        .iter()
        .rposition(|update| update["update"]["sessionUpdate"] == "agent_message_chunk")
        .unwrap();
    assert!(title_position < last_text);
    let activity_position = client
        .updates
        .iter()
        .position(|update| {
            update["update"]["toolCallId"] == call_id
                && update["update"]["content"][0]["content"]["text"] == "External agent is working"
        })
        .expect("external-agent activity reaches the originating ACP client");
    assert!(activity_position < last_text);
    assert_eq!(
        client
            .updates
            .iter()
            .filter(|update| update["update"]["toolCallId"] == call_id
                && update["update"]["sessionUpdate"] == "tool_call")
            .count(),
        1,
        "run and external-agent updates share one tool announcement"
    );
    assert_eq!(client.texts("agent_message_chunk")[0].1, reply);

    // Continue through the desktop's runtime handle, then return to the
    // original ACP connection. Both the external exchange and next prompt
    // must be delivered without reopening or replaying the session.
    harness.faux.push_text("Desktop reply");
    let mut desktop = harness.send(&task, "Desktop message").await;
    crate::agent::tests::finished(&mut desktop).await;
    client
        .wait_for_updates("the desktop reply reaches the idle ACP client", |updates| {
            let received: String = updates
                .iter()
                .filter(|update| update["update"]["sessionUpdate"] == "agent_message_chunk")
                .filter_map(|update| update["update"]["content"]["text"].as_str())
                .collect();
            received == "Desktop reply"
        })
        .await;
    assert!(
        client
            .texts("user_message_chunk")
            .iter()
            .any(|(_, text)| text == "Desktop message")
    );
    harness.faux.push_text("ACP follow-up reply");
    assert_eq!(
        client.prompt(&task, "ACP follow-up").await["stopReason"],
        "end_turn"
    );
    assert!(
        client
            .texts("agent_message_chunk")
            .iter()
            .any(|(_, text)| text == "ACP follow-up reply")
    );
    client.shutdown().await;
    finish(serving).await;
}

#[tokio::test]
async fn acp_gates_request_user_input_on_form_elicitation_and_omits_todo_write() {
    let harness = Harness::new().await;

    // A client without form elicitation (such as Paseo's generic ACP provider)
    // sees neither `request_user_input` nor `todo_write`, while core tools stay active.
    let (mut plain, plain_serving) = connect(&harness.handle, no_answers());
    plain.initialize(json!({})).await;
    let task = plain.new_session(harness.project.path()).await;
    harness.faux.push_text("No elicitation UI.");
    assert_eq!(plain.prompt(&task, "Hello").await["stopReason"], "end_turn");
    let plain_tools: Vec<String> =
        pi_ai::transcript::current_tools(&harness.faux.requests().pop().unwrap().context.messages)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
    for expected in ["read", "edit", "write", "read_image", "web_search"] {
        assert!(
            plain_tools.iter().any(|name| name == expected),
            "expected core tool {expected} in {plain_tools:?}"
        );
    }
    assert!(
        plain_tools
            .iter()
            .any(|name| name == "bash" || name == "powershell"),
        "expected shell tool in {plain_tools:?}"
    );
    assert!(
        !plain_tools.iter().any(|name| name == "request_user_input"),
        "request_user_input must be omitted without elicitation.form: {plain_tools:?}"
    );
    assert!(
        !plain_tools.iter().any(|name| name == "todo_write"),
        "todo_write must be omitted in ACP: {plain_tools:?}"
    );
    plain.shutdown().await;
    finish(plain_serving).await;

    // A client advertising form elicitation (such as T3 Code) receives
    // `request_user_input`, while `todo_write` remains omitted.
    let (mut form, form_serving) = connect(&harness.handle, no_answers());
    form.initialize(json!({"elicitation": {"form": {}}})).await;
    let form_task = form.new_session(harness.project.path()).await;
    harness.faux.push_text("Form elicitation supported.");
    assert_eq!(
        form.prompt(&form_task, "Hello with elicitation").await["stopReason"],
        "end_turn"
    );
    let form_tools: Vec<String> =
        pi_ai::transcript::current_tools(&harness.faux.requests().pop().unwrap().context.messages)
            .into_iter()
            .map(|tool| tool.name)
            .collect();
    assert!(
        form_tools.iter().any(|name| name == "request_user_input"),
        "request_user_input should be active with elicitation.form: {form_tools:?}"
    );
    assert!(
        !form_tools.iter().any(|name| name == "todo_write"),
        "todo_write must stay omitted in ACP: {form_tools:?}"
    );
    form.shutdown().await;
    finish(form_serving).await;
}

#[path = "observer_tests.rs"]
mod observer;

#[path = "wire_tests.rs"]
mod wire;
