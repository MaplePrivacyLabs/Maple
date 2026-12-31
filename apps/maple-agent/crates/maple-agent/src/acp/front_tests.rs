use super::*;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{DuplexStream, Lines, ReadHalf, WriteHalf};

/// What the fake host does with a connection.
#[derive(Clone, Copy)]
enum Host {
    SignedOut,
    /// Accepts, then closes: the saved sign-in did not pass its check.
    Closes,
    /// Answers every request with the method and id it received.
    Serves,
    Locked,
}

struct FakeHost {
    state: Mutex<Host>,
    /// The state after the first attachment, if it changes by itself.
    then: Option<Host>,
    browser: bool,
    /// Ends a sign-in that is waiting for the browser.
    callback: tokio::sync::Notify,
    cancelled: AtomicUsize,
}

impl FakeHost {
    fn new(state: Host) -> Self {
        Self {
            state: Mutex::new(state),
            then: None,
            browser: true,
            callback: tokio::sync::Notify::new(),
            cancelled: AtomicUsize::new(0),
        }
    }

    fn set(&self, state: Host) {
        *self.state.lock().unwrap() = state;
    }
}

impl AcpHost for FakeHost {
    type Stream = DuplexStream;

    fn browser_sign_in(&self) -> bool {
        self.browser
    }

    async fn attach(&self) -> Result<Option<DuplexStream>, String> {
        let state = *self.state.lock().unwrap();
        if let Some(then) = self.then {
            self.set(then);
        }
        let (client, server) = tokio::io::duplex(4096);
        match state {
            Host::SignedOut => return Ok(None),
            Host::Locked => return Err("Maple is locked.".to_string()),
            Host::Closes => {}
            Host::Serves => {
                tokio::spawn(async move {
                    let (read, mut write) = tokio::io::split(server);
                    let mut lines = BufReader::new(read).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: Value = serde_json::from_str(&line).unwrap();
                        let reply = json!({
                            "jsonrpc": "2.0",
                            "id": request["id"],
                            "result": {"host": request["method"]},
                        });
                        write
                            .write_all(format!("{reply}\n").as_bytes())
                            .await
                            .unwrap();
                    }
                });
            }
        }
        Ok(Some(client))
    }

    async fn sign_in(&self, _: BrowserSignIn) -> Result<(), String> {
        let attempt = Attempt(&self.cancelled);
        self.callback.notified().await;
        std::mem::forget(attempt);
        self.set(Host::Serves);
        Ok(())
    }
}

/// Counts a sign-in that is dropped before it finishes.
struct Attempt<'a>(&'a AtomicUsize);

impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct TestClient {
    write: WriteHalf<DuplexStream>,
    lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
}

impl TestClient {
    async fn send(&mut self, message: Value) {
        self.write
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
    }

    async fn request(&mut self, id: u64, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
    }

    async fn receive(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(10), self.lines.next_line())
            .await
            .expect("a reply should arrive")
            .unwrap()
            .expect("the connection should stay open");
        serde_json::from_str(&line).unwrap()
    }

    async fn call(&mut self, id: u64, method: &str, params: Value) -> Value {
        self.request(id, method, params).await;
        let reply = self.receive().await;
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    async fn initialize(&mut self) -> Value {
        // The request the ACP registry's `verify_agents.py --auth-check` sends.
        self.call(
            1,
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientInfo": {"name": "ACP Registry Validator", "version": "1.0.0"},
                "clientCapabilities": {
                    "terminal": true,
                    "auth": {"terminal": true},
                    "fs": {"readTextFile": true, "writeTextFile": true},
                    "_meta": {"terminal_output": true, "terminal-auth": true},
                },
            }),
        )
        .await
    }
}

fn serve(host: &Arc<FakeHost>) -> (TestClient, tokio::task::JoinHandle<Result<(), String>>) {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let host = Arc::clone(host);
    let serving = tokio::spawn(async move {
        let (input, output) = tokio::io::split(server);
        serve_client(&*host, input, output).await
    });
    let (read, write) = tokio::io::split(client);
    let lines = BufReader::new(read).lines();
    (TestClient { write, lines }, serving)
}

async fn finish(serving: tokio::task::JoinHandle<Result<(), String>>) -> Result<(), String> {
    tokio::time::timeout(Duration::from_secs(10), serving)
        .await
        .expect("serving should end")
        .unwrap()
}

#[tokio::test]
async fn a_signed_out_client_learns_how_to_sign_in() {
    let host = Arc::new(FakeHost::new(Host::SignedOut));
    let (mut client, serving) = serve(&host);
    let reply = client.initialize().await;
    assert_eq!(reply["result"]["agentInfo"]["name"], "maple", "{reply}");
    let methods = reply["result"]["authMethods"].as_array().unwrap();
    let ids: Vec<_> = methods.iter().map(|method| &method["id"]).collect();
    assert_eq!(ids, ["github", "google", "apple", "password"]);
    assert_eq!(methods[3]["type"], "terminal");
    assert_eq!(methods[3]["args"], json!([TERMINAL_LOGIN_ARG]));

    let refused = client.call(2, "session/new", json!({})).await;
    assert_eq!(refused["error"]["code"], -32000, "{refused}");
    let unknown = client
        .call(3, "authenticate", json!({"methodId": "password"}))
        .await;
    assert_eq!(unknown["error"]["code"], -32602, "{unknown}");
    client.write.shutdown().await.unwrap();
    assert_eq!(finish(serving).await, Ok(()));
}

#[test]
fn sign_in_methods_follow_the_client_and_the_build() {
    let methods = |capabilities: Value, browser| {
        let request = serde_json::from_value(
            json!({"protocolVersion": 1, "clientCapabilities": capabilities}),
        )
        .unwrap();
        auth_methods(&request, browser)
            .iter()
            .map(|method| method.id().to_string())
            .collect::<Vec<_>>()
    };
    let terminal = json!({"auth": {"terminal": true}});
    assert_eq!(methods(json!({}), true), ["github", "google", "apple"]);
    assert_eq!(methods(terminal, false), ["password"]);
    assert!(methods(json!({}), false).is_empty());
}

#[tokio::test]
async fn a_browser_sign_in_joins_the_host_on_the_same_connection() {
    let host = Arc::new(FakeHost::new(Host::SignedOut));
    let (mut client, serving) = serve(&host);
    client.initialize().await;
    client
        .request(2, "authenticate", json!({"methodId": "github"}))
        .await;
    // Other requests still answer while the browser is open.
    let refused = client.call(3, "session/list", json!({})).await;
    assert_eq!(refused["error"]["code"], -32000, "{refused}");
    host.callback.notify_one();
    let signed_in = client.receive().await;
    assert_eq!(signed_in["id"], 2);
    assert_eq!(signed_in["result"], json!({}));

    // The host gets the client's `initialize`; the client sees only the
    // answers it still waits for.
    let created = client.call(4, "session/new", json!({})).await;
    assert_eq!(created["result"]["host"], "session/new");
    let next = client.call(5, "session/prompt", json!({})).await;
    assert_eq!(next["result"]["host"], "session/prompt");
    client.write.shutdown().await.unwrap();
    assert_eq!(finish(serving).await, Ok(()));
}

#[tokio::test]
async fn a_terminal_sign_in_is_noticed_by_the_next_request() {
    let host = Arc::new(FakeHost::new(Host::SignedOut));
    let (mut client, _serving) = serve(&host);
    client.initialize().await;
    client.call(2, "session/new", json!({})).await;
    host.set(Host::Serves);
    let created = client.call(3, "session/new", json!({})).await;
    assert_eq!(created["result"]["host"], "session/new");
}

#[tokio::test]
async fn abandoned_browser_sign_ins_are_cancelled() {
    let host = Arc::new(FakeHost::new(Host::SignedOut));
    let (mut client, serving) = serve(&host);
    client.initialize().await;
    client
        .request(2, "authenticate", json!({"methodId": "github"}))
        .await;
    client
        .request(3, "authenticate", json!({"methodId": "google"}))
        .await;
    let replaced = client.receive().await;
    assert_eq!(replaced["id"], 2);
    assert_eq!(replaced["error"]["code"], -32800, "{replaced}");
    client
        .send(json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": 3}}))
        .await;
    let cancelled = client.receive().await;
    assert_eq!(cancelled["id"], 3);
    assert_eq!(cancelled["error"]["code"], -32800, "{cancelled}");
    client
        .request(4, "authenticate", json!({"methodId": "apple"}))
        .await;
    client.write.shutdown().await.unwrap();
    assert_eq!(finish(serving).await, Ok(()));
    assert_eq!(host.cancelled.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_refused_saved_sign_in_asks_to_sign_in_again() {
    let host = Arc::new(FakeHost {
        then: Some(Host::SignedOut),
        ..FakeHost::new(Host::Closes)
    });
    let (mut client, _serving) = serve(&host);
    let reply = client.initialize().await;
    assert_eq!(reply["result"]["authMethods"][0]["id"], "github", "{reply}");
}

#[tokio::test]
async fn host_failures_reach_the_client_before_the_exit() {
    for (state, message) in [
        (Host::Locked, "Maple is locked."),
        (Host::Closes, UNAVAILABLE),
    ] {
        let host = Arc::new(FakeHost::new(state));
        let (mut client, serving) = serve(&host);
        let reply = client.initialize().await;
        assert_eq!(reply["error"]["data"], message, "{reply}");
        assert_eq!(finish(serving).await, Err(message.to_string()));
    }
}

#[tokio::test]
async fn a_signed_in_client_talks_to_the_host_from_the_start() {
    let host = Arc::new(FakeHost::new(Host::Serves));
    let (mut client, _serving) = serve(&host);
    let reply = client.initialize().await;
    assert_eq!(reply["result"]["authMethods"][0]["id"], "github", "{reply}");
    let created = client.call(2, "session/new", json!({})).await;
    assert_eq!(created["result"]["host"], "session/new");
}

#[tokio::test]
async fn frames_are_bounded_and_unreadable_ones_are_answered() {
    let host = Arc::new(FakeHost::new(Host::SignedOut));
    let (mut client, serving) = serve(&host);
    client.write.write_all(b"\nnot json\n").await.unwrap();
    assert_eq!(client.receive().await["error"]["code"], -32700);
    client
        .write
        .write_all(&vec![b'x'; MAX_ACP_FRAME_BYTES + 1])
        .await
        .unwrap();
    assert!(finish(serving).await.unwrap_err().contains("10 MiB"));
}
