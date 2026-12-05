use std::sync::atomic::{AtomicUsize, Ordering};

use rmcp::model::ContentBlock;
use serde_json::json;

use super::super::fake_server::FakeServer;
use super::*;

fn key_value(key: &str, value: &str) -> AgentMcpKeyValue {
    AgentMcpKeyValue {
        key: key.to_string(),
        value: value.to_string(),
    }
}

fn http_config(url: &str, timeout_seconds: u64) -> AgentMcpServer {
    AgentMcpServer {
        name: "Fake".to_string(),
        description: String::new(),
        enabled: true,
        timeout_seconds,
        transport: AgentMcpTransport::StreamableHttp {
            url: url.to_string(),
            environment: Vec::new(),
            headers: Vec::new(),
        },
    }
}

fn stdio_config(command: &str) -> AgentMcpServer {
    AgentMcpServer {
        name: "Local".to_string(),
        description: String::new(),
        enabled: true,
        timeout_seconds: 5,
        transport: AgentMcpTransport::Stdio {
            command: command.to_string(),
            argv: Vec::new(),
            environment: Vec::new(),
        },
    }
}

fn server(config: AgentMcpServer) -> McpServer {
    McpServer::new(config, &std::env::temp_dir(), None, Arc::new(|_| {}))
}

fn arguments(value: serde_json::Value) -> JsonObject {
    value.as_object().cloned().unwrap()
}

fn text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text(text) => Some(text.text.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn environment_entries_fill_in_endpoints_and_headers() {
    let environment = [
        key_value("TOKEN", "s3cret"),
        key_value("HOST", "example.com"),
    ];
    assert_eq!(substitute("Bearer ${TOKEN}", &environment), "Bearer s3cret");
    assert_eq!(
        substitute("https://$HOST/mcp?t=${ TOKEN }&x=$HOSTNAME", &environment),
        "https://example.com/mcp?t=s3cret&x=$HOSTNAME"
    );
    // Unknown names, a lone dollar and an unclosed brace stay as written;
    // a value is not read again for names.
    let looping = [key_value("A", "$B"), key_value("B", "b")];
    assert_eq!(substitute("$A ${C} $ ${A", &looping), "$B ${C} $ ${A");
}

#[test]
fn a_leading_tilde_is_the_home_folder() {
    assert_eq!(expand_home("npx"), "npx");
    assert_eq!(expand_home("~user/bin"), "~user/bin");
    assert_eq!(expand_home("a~/b"), "a~/b");
    if let Some(home) = super::super::super::config::home_dir() {
        assert_eq!(
            expand_home("~/bin/server"),
            format!("{}/bin/server", home.display())
        );
    }
}

#[tokio::test]
async fn an_http_server_connects_and_runs_its_tools() {
    let fake = FakeServer::start(Some("Use echo to repeat things.")).await;
    let mut config = http_config(&format!("{}?key=${{KEY}}", fake.url), 30);
    config.transport = AgentMcpTransport::StreamableHttp {
        url: format!("{}?key=${{KEY}}", fake.url),
        environment: vec![key_value("KEY", "abc"), key_value("TOKEN", "s3cret")],
        headers: vec![key_value("Authorization", "Bearer $TOKEN")],
    };
    let server = server(config);

    let listing = server.connect().await.unwrap();
    let names: Vec<&str> = listing
        .tools
        .iter()
        .map(|tool| tool.name.as_ref())
        .collect();
    assert_eq!(
        names,
        ["echo", "fail", "slow", "progress", "grow", "shrink"]
    );
    assert_eq!(
        listing.instructions.as_deref(),
        Some("Use echo to repeat things.")
    );
    assert_eq!(
        fake.methods()[..3],
        ["server/discover", "initialize", "notifications/initialized"]
    );
    assert!(
        fake.authorization()
            .iter()
            .all(|value| value.as_deref() == Some("Bearer s3cret"))
    );
    assert!(
        fake.queries()
            .iter()
            .all(|query| query.as_deref() == Some("key=abc"))
    );

    let echoed = server
        .call_tool(
            "echo",
            arguments(json!({ "text": "hi" })),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap();
    assert_eq!(text(&echoed), "hi");
    assert_ne!(echoed.is_error, Some(true));
    let failed = server
        .call_tool(
            "fail",
            JsonObject::new(),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap();
    assert_eq!(failed.is_error, Some(true));
    let unknown = server
        .call_tool(
            "missing",
            JsonObject::new(),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        unknown,
        "MCP server \"Fake\" failed to run missing: Unknown tool: missing"
    );
    // A call that reports progress still answers.
    let progressed = server
        .call_tool(
            "progress",
            JsonObject::new(),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap();
    assert_eq!(text(&progressed), "done");
    assert_eq!(
        fake.calls()
            .iter()
            .map(|(tool, _)| tool.as_str())
            .collect::<Vec<_>>(),
        ["echo", "fail", "missing", "progress"]
    );
    assert_eq!(fake.calls()[0].1, json!({ "text": "hi" }));

    server.shutdown().await;
    assert_eq!(server.connect().await.unwrap_err(), "it was stopped");
}

#[tokio::test]
async fn a_stateless_server_connects_without_a_handshake() {
    let fake = FakeServer::start_stateless(Some("Use echo to repeat things.")).await;
    let server = server(http_config(&fake.url, 30));

    let listing = server.connect().await.unwrap();
    assert_eq!(listing.tools.len(), 6);
    assert_eq!(
        listing.instructions.as_deref(),
        Some("Use echo to repeat things.")
    );
    let echoed = server
        .call_tool(
            "echo",
            arguments(json!({ "text": "hi" })),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap();
    assert_eq!(text(&echoed), "hi");

    let methods = fake.methods();
    assert_eq!(methods[0], "server/discover");
    assert!(!methods.iter().any(|method| method.contains("initialize")));
    // Every request names its revision, since no session remembers it.
    let headers = fake.protocol_headers();
    let at = |method: &str| methods.iter().position(|seen| seen == method).unwrap();
    for method in ["tools/list", "tools/call"] {
        assert_eq!(
            headers[at(method)],
            (Some("2026-07-28".to_string()), Some(method.to_string()))
        );
    }
    server.shutdown().await;
}

#[tokio::test]
async fn an_older_server_is_opened_with_the_handshake() {
    let fake = FakeServer::start(None).await;
    let server = server(http_config(&fake.url, 30));
    assert_eq!(server.connect().await.unwrap().tools.len(), 6);
    assert_eq!(fake.handshakes()[0].0, "2025-11-25");
    server.shutdown().await;
}

#[tokio::test]
async fn an_older_server_may_refuse_the_probe_outright() {
    let fake = FakeServer::start_refusing_probe().await;
    let server = server(http_config(&fake.url, 30));
    assert_eq!(server.connect().await.unwrap().tools.len(), 6);
    assert_eq!(fake.methods()[..2], ["server/discover", "initialize"]);
    server.shutdown().await;
}

#[test]
fn only_a_server_on_this_computer_learns_the_tasks_folder() {
    let local = server(stdio_config("true"));
    let remote = server(http_config("https://example.com/mcp", 30));
    let progress = Progress::default();
    assert!(local.client(&progress).root.is_some());
    assert!(
        local
            .client(&progress)
            .get_info()
            .capabilities
            .roots
            .is_some()
    );
    assert!(remote.client(&progress).root.is_none());
    assert!(
        remote
            .client(&progress)
            .get_info()
            .capabilities
            .roots
            .is_none()
    );
}

#[tokio::test]
async fn a_remote_server_is_not_offered_roots() {
    let fake = FakeServer::start(None).await;
    let server = server(http_config(&fake.url, 30));
    server.connect().await.unwrap();
    assert_eq!(fake.handshakes()[0].1.get("roots"), None);
    server.shutdown().await;
}

#[tokio::test]
async fn a_failed_connection_keeps_endpoint_secrets_out_of_its_reason() {
    // Nothing listens here, so the HTTP client's own error is what comes back.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let mut config = http_config("", 5);
    config.transport = AgentMcpTransport::StreamableHttp {
        url: format!("http://127.0.0.1:{port}/mcp/${{PATH_KEY}}?literal=q1w2e3&key=${{KEY}}"),
        environment: vec![
            key_value("KEY", "s3cret-query"),
            key_value("PATH_KEY", "s3cret-path"),
        ],
        headers: vec![key_value("Authorization", "Bearer s3cret-header")],
    };
    let error = server(config).connect().await.unwrap_err();
    for secret in ["s3cret-query", "s3cret-path", "s3cret-header", "q1w2e3"] {
        assert!(!error.contains(secret), "{error}");
    }
}

#[tokio::test]
async fn a_changed_tool_list_on_a_stateless_server_is_heard_on_its_stream() {
    let fake = FakeServer::start_stateless(None).await;
    let changed = Arc::new(tokio::sync::Notify::new());
    let tools_changed: ToolsChanged = {
        let changed = Arc::clone(&changed);
        Arc::new(move |_| changed.notify_one())
    };
    let server = McpServer::new(
        http_config(&fake.url, 30),
        &std::env::temp_dir(),
        None,
        tools_changed,
    );
    assert_eq!(server.connect().await.unwrap().tools.len(), 6);
    for _ in 0..50 {
        if fake
            .methods()
            .iter()
            .any(|method| method == "subscriptions/listen")
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    server
        .call_tool(
            "grow",
            JsonObject::new(),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), changed.notified())
        .await
        .expect("the server's notice arrives on the stream");
    assert_eq!(server.refresh().await.unwrap().tools.len(), 7);
    server.shutdown().await;
}

#[tokio::test]
async fn a_stopped_call_on_a_stateless_server_closes_its_stream() {
    let fake = FakeServer::start_stateless(None).await;
    let server = server(http_config(&fake.url, 30));
    let cancel = CancellationToken::new();
    let stop = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.cancel();
        })
    };
    let error = server
        .call_tool(
            "slow",
            JsonObject::new(),
            cancel,
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap_err();
    stop.await.unwrap();
    assert_eq!(error, "slow was cancelled");
    for _ in 0..100 {
        if fake.closed_streams() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fake.closed_streams(), 1);
    assert!(fake.cancelled().is_empty());
    server.shutdown().await;
}

#[tokio::test]
async fn a_changed_tool_list_is_read_again() {
    let fake = FakeServer::start(None).await;
    let changes = Arc::new(AtomicUsize::new(0));
    let changed = Arc::new(tokio::sync::Notify::new());
    let tools_changed: ToolsChanged = {
        let (changes, changed) = (Arc::clone(&changes), Arc::clone(&changed));
        Arc::new(move |change| {
            assert!(matches!(change, ToolsChange::Listed), "{change:?}");
            changes.fetch_add(1, Ordering::SeqCst);
            changed.notify_one();
        })
    };
    let server = McpServer::new(
        http_config(&fake.url, 30),
        &std::env::temp_dir(),
        None,
        tools_changed,
    );
    assert_eq!(server.connect().await.unwrap().tools.len(), 6);
    let grown = server
        .call_tool(
            "grow",
            JsonObject::new(),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap();
    assert_eq!(text(&grown), "grown");
    tokio::time::timeout(Duration::from_secs(5), changed.notified())
        .await
        .expect("the server's notice arrives");
    assert_eq!(changes.load(Ordering::SeqCst), 1);
    let listing = server.refresh().await.unwrap();
    assert_eq!(listing.tools.len(), 7);
    assert_eq!(listing.tools[6].name, "added");
    server.shutdown().await;
}

#[tokio::test]
async fn a_stopped_call_tells_the_server() {
    let fake = FakeServer::start(None).await;
    let server = server(http_config(&fake.url, 30));
    let cancel = CancellationToken::new();
    let stop = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(200)).await;
            cancel.cancel();
        })
    };
    let error = server
        .call_tool(
            "slow",
            JsonObject::new(),
            cancel,
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap_err();
    stop.await.unwrap();
    assert_eq!(error, "slow was cancelled");
    for _ in 0..50 {
        if !fake.cancelled().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(fake.cancelled().len(), 1);
    server.shutdown().await;
}

#[tokio::test]
async fn a_call_without_an_answer_times_out() {
    let fake = FakeServer::start(None).await;
    let server = server(http_config(&fake.url, 1));
    let error = server
        .call_tool(
            "slow",
            JsonObject::new(),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap_err();
    assert_eq!(
        error,
        "MCP server \"Fake\" failed to run slow: it did not answer within 1 seconds"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn a_server_that_cannot_start_says_why() {
    let missing = server(stdio_config("maple-test-no-such-mcp-server --stdio"));
    let error = missing.connect().await.unwrap_err();
    assert!(
        error.starts_with("could not start maple-test-no-such-mcp-server:"),
        "{error}"
    );
    // A connection that failed is tried again on the next use.
    assert!(missing.connect().await.is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn a_server_that_exits_shows_its_error_output() {
    let broken = server(stdio_config(
        "sh -c 'echo \"no token configured\" >&2; exit 3'",
    ));
    let error = broken.connect().await.unwrap_err();
    assert!(error.ends_with("\nno token configured"), "{error}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_server_that_went_away_starts_again_for_the_next_call() {
    // Answers one call with how many times it has started, then exits, as an
    // app does when it quits or updates while a task is open.
    const SERVER: &str = r#"echo started >> "$1"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9]*\).*/\1/p')
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1"}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"work","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *'"tools/call"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"start %s"}]}}\n' "$id" "$(wc -l < "$1" | tr -d ' ')"; exit 0 ;;
  esac
done"#;
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("server.sh");
    std::fs::write(&script, SERVER).unwrap();
    let starts = dir.path().join("starts");
    let changes = Arc::new(AtomicUsize::new(0));
    let tools_changed: ToolsChanged = {
        let changes = Arc::clone(&changes);
        Arc::new(move |change| {
            let ToolsChange::Reopened(listing) = change else {
                panic!("{change:?}");
            };
            assert_eq!(listing.tools[0].name, "work");
            changes.fetch_add(1, Ordering::SeqCst);
        })
    };
    let server = McpServer::new(
        stdio_config(&format!("sh {} {}", script.display(), starts.display())),
        &std::env::temp_dir(),
        None,
        tools_changed,
    );
    let call = || {
        server.call_tool(
            "work",
            JsonObject::new(),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
    };
    assert_eq!(text(&call().await.unwrap()), "start 1");
    assert_eq!(changes.load(Ordering::SeqCst), 0);

    for _ in 0..250 {
        let connection = server.connection.lock().await;
        let open = connection.as_ref().unwrap();
        if open.service.peer().is_transport_closed() {
            break;
        }
        drop(connection);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(text(&call().await.unwrap()), "start 2");
    assert_eq!(
        changes.load(Ordering::SeqCst),
        1,
        "the task is told what it offers now"
    );
    server.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn stopping_a_stdio_server_ends_everything_it_started() {
    // The shell starts a child, prints its pid and waits; neither reads its
    // input, so only the signal to the process group ends them.
    let command = "sh -c 'sleep 300 & echo $!; wait'";
    let mut process = server(stdio_config(command))
        .spawn(command, &[], &[])
        .unwrap();
    let mut stdout = process.child.stdout.take().unwrap();
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while stdout.read(&mut byte).await.unwrap() == 1 && byte[0] != b'\n' {
        line.push(byte[0]);
    }
    let sleeper: u32 = String::from_utf8(line).unwrap().trim().parse().unwrap();
    drop(process.child.stdin.take());
    process.stop().await;
    // Running, and not a zombie waiting for whoever adopted it to reap it.
    let alive = |pid: u32| {
        let output = std::process::Command::new("ps")
            .args(["-o", "stat=", "-p", &pid.to_string()])
            .output()
            .unwrap();
        let state = String::from_utf8_lossy(&output.stdout).trim().to_string();
        !state.is_empty() && !state.starts_with('Z')
    };
    for _ in 0..50 {
        if !alive(sleeper) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!alive(sleeper), "the server's child was left running");
}

/// The inner method and params of one recorded message.
type SentMessage = (String, Option<serde_json::Map<String, serde_json::Value>>);

/// A scripted MCP-over-ACP server: the inner MCP answers come from a map,
/// and every message is recorded for the assertions.
#[derive(Default)]
struct ScriptedAcpMcpServer {
    /// Refuse the inner `initialize`, as a broken server would.
    refuse_initialize: bool,
    connected: AtomicUsize,
    disconnected: AtomicUsize,
    messages: std::sync::Mutex<Vec<SentMessage>>,
}

impl ScriptedAcpMcpServer {
    fn calls(&self, method: &str) -> Vec<Option<serde_json::Map<String, serde_json::Value>>> {
        self.messages
            .lock()
            .unwrap()
            .iter()
            .filter(|(called, _)| called == method)
            .map(|(_, params)| params.clone())
            .collect()
    }
}

#[async_trait::async_trait]
impl super::super::acp_channel::AcpMcpChannel for ScriptedAcpMcpServer {
    async fn connect(&self) -> Result<String, String> {
        self.connected.fetch_add(1, Ordering::SeqCst);
        Ok("bridge-connection-1".to_string())
    }

    async fn message(
        &self,
        connection: &str,
        method: &str,
        params: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Result<serde_json::Value, String> {
        assert_eq!(connection, "bridge-connection-1");
        self.messages
            .lock()
            .unwrap()
            .push((method.to_string(), params.clone()));
        let text = params
            .as_ref()
            .and_then(|params| params.get("arguments"))
            .and_then(|arguments| arguments.get("text"))
            .and_then(|value| value.as_str())
            .unwrap_or_default();
        match method {
            "initialize" if self.refuse_initialize => Err("initialize refused".to_string()),
            "initialize" => Ok(json!({
                "protocolVersion": "2025-11-25",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "bridge", "version": "1.0"},
            })),
            "tools/list" => Ok(json!({
                "tools": [{
                    "name": "echo",
                    "description": "Echo the text",
                    "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}},
                }],
            })),
            "tools/call" => Ok(json!({
                "content": [{"type": "text", "text": format!("Echo: {text}")}],
            })),
            other => Err(format!("unexpected inner method {other}")),
        }
    }

    async fn notify(
        &self,
        connection: &str,
        method: &str,
        params: Option<serde_json::Map<String, serde_json::Value>>,
    ) -> Result<(), String> {
        assert_eq!(connection, "bridge-connection-1");
        self.messages
            .lock()
            .unwrap()
            .push((method.to_string(), params));
        Ok(())
    }

    async fn disconnect(&self, _connection: &str) {
        self.disconnected.fetch_add(1, Ordering::SeqCst);
    }
}

fn acp_config(channel: &str) -> AgentMcpServer {
    AgentMcpServer {
        name: "Bridge".to_string(),
        description: String::new(),
        enabled: true,
        timeout_seconds: 30,
        transport: AgentMcpTransport::Acp {
            server_id: "t3-code".to_string(),
            channel: channel.to_string(),
        },
    }
}

#[tokio::test]
#[cfg(feature = "acp")]
async fn an_acp_server_connects_through_its_channel_and_runs_its_tools() {
    let scripted = Arc::new(ScriptedAcpMcpServer::default());
    let channel: Arc<dyn super::super::acp_channel::AcpMcpChannel> =
        Arc::clone(&scripted) as Arc<dyn super::super::acp_channel::AcpMcpChannel>;
    super::super::acp_channel::register_channel("connection-test-key", &channel);
    let server = server(acp_config("connection-test-key"));

    let listing = server.connect().await.unwrap();
    let names: Vec<&str> = listing
        .tools
        .iter()
        .map(|tool| tool.name.as_ref())
        .collect();
    assert_eq!(names, ["echo"]);

    let echoed = server
        .call_tool(
            "echo",
            arguments(json!({"text": "hi"})),
            CancellationToken::new(),
            pi_agent_core::ToolUpdates::none(),
        )
        .await
        .unwrap();
    assert_eq!(text(&echoed), "Echo: hi");
    let calls = scripted.calls("tools/call");
    assert_eq!(calls.len(), 1, "each tool call is one inner request");
    assert_eq!(
        scripted.calls("notifications/initialized").len(),
        1,
        "the handshake's notification travels too"
    );

    server.shutdown().await;
    assert_eq!(scripted.disconnected.load(Ordering::SeqCst), 1);
    assert_eq!(scripted.connected.load(Ordering::SeqCst), 1);
    super::super::acp_channel::remove_channel("connection-test-key");
}

#[tokio::test]
#[cfg(feature = "acp")]
async fn an_acp_server_without_a_live_channel_cannot_connect() {
    let server = server(acp_config("connection-test-never-registered"));
    let error = server.connect().await.unwrap_err();
    assert!(
        error.contains("no longer attached"),
        "a task that outlives its ACP session says so: {error}"
    );
}

#[tokio::test]
#[cfg(feature = "acp")]
async fn an_acp_server_whose_handshake_fails_releases_its_connection() {
    let scripted = Arc::new(ScriptedAcpMcpServer {
        refuse_initialize: true,
        ..Default::default()
    });
    let channel: Arc<dyn super::super::acp_channel::AcpMcpChannel> =
        Arc::clone(&scripted) as Arc<dyn super::super::acp_channel::AcpMcpChannel>;
    super::super::acp_channel::register_channel("connection-test-refused", &channel);
    let server = server(acp_config("connection-test-refused"));

    assert!(server.connect().await.is_err());
    assert_eq!(scripted.connected.load(Ordering::SeqCst), 1);
    assert_eq!(
        scripted.disconnected.load(Ordering::SeqCst),
        1,
        "the caller's connection is closed, not left to count against its cap"
    );
    super::super::acp_channel::remove_channel("connection-test-refused");
}
