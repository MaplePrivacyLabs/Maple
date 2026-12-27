//! Replace only the encrypted network boundary. All requests have synthetic
//! inputs and use the ordinary SDK types and the production Work converters.
use crate::{provider::MapleInferenceTransport, web::MapleWebTransport};
use bytes::Bytes;
use maple_sdk::{
    InferenceRequest, InferenceResponse, OpenSecretResponseBody, WebExtractRequest,
    WebExtractResponse, WebSearchRequest, WebSearchResponse, WebSearchResult, WebSearchV2Request,
    WebSearchV2Response, WebSearchV2Result,
};
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tokio_util::sync::CancellationToken;

pub enum Response {
    Long,
    Thinking,
    Answer,
    Tool(&'static str, Value),
    Status(u16),
    Hold(PathBuf),
    Stop(CancellationToken),
    Overflow,
}
pub fn search(n: usize) -> Response {
    Response::Tool("web_search", json!({"query":"q".repeat(n)}))
}
#[derive(Default)]
pub struct Ledger {
    pub posts: Vec<Value>,
    pub classifications: usize,
    pub searches: Vec<u8>,
    pub v2_searches: Vec<WebSearchV2Request>,
    pub v2_contents: Vec<maple_sdk::WebContentsV2Request>,
    pub cancelled: bool,
    pub wrong_route: bool,
}
pub struct Script {
    pub ledger: Mutex<Ledger>,
    responses: Mutex<VecDeque<Response>>,
    pub deny: AtomicBool,
    pub large_result: AtomicBool,
    pub revoke_before_web: Mutex<Option<CancellationToken>>,
    pub unavailable: AtomicBool,
    pub stall_tool: Mutex<Option<PathBuf>>,
}
impl Script {
    pub fn new(rows: Vec<Response>) -> Arc<Self> {
        Arc::new(Self {
            ledger: Mutex::default(),
            responses: Mutex::new(rows.into()),
            deny: AtomicBool::new(false),
            large_result: AtomicBool::new(false),
            revoke_before_web: Mutex::default(),
            unavailable: AtomicBool::new(false),
            stall_tool: Mutex::new(None),
        })
    }
    pub fn push(&self, reply: Response) {
        self.responses.lock().unwrap().push_back(reply)
    }
}
fn response(status: u16, parts: Vec<String>) -> maple_sdk::Result<InferenceResponse> {
    let body: OpenSecretResponseBody = Box::pin(futures_util::stream::iter(
        parts.into_iter().map(|s| Ok(Bytes::from(s))),
    ));
    Ok(http::Response::builder()
        .status(status)
        .body(body)
        .expect("script status"))
}
fn classifier(deny: bool, model: &Value) -> maple_sdk::Result<InferenceResponse> {
    let choice = if deny { "other_destructive" } else { "none" };
    let safe = if deny { 0.04 } else { 0.95 };
    let yes = json!({"type":"noul","noul":0.99,"temperature":1.0,"option_mass":0.99});
    response(200,vec![json!({"id":"test","model":model,"answers":{
        "reversible":yes,"contained":yes,
        "hazard":{"type":"choice","choice":choice,"confidence":0.95,"probabilities":{"none":safe,"other_destructive":1.0-safe},"temperature":1.0,"option_mass":0.99},
        "effect":{"type":"choice","choice":"observe","confidence":0.95,"probabilities":{"observe":0.95,"build_or_test":0.02,"destructive":0.03},"temperature":1.0,"option_mass":0.99}},
        "usage":{"input_tokens":120,"output_tokens":1,"cached_tokens":0,"requests":1}}).to_string()])
}
#[async_trait::async_trait]
impl MapleInferenceTransport for Script {
    async fn send_inference_request(
        self: Arc<Self>,
        request: InferenceRequest,
        cancel: CancellationToken,
    ) -> maple_sdk::Result<InferenceResponse> {
        let body: Value = serde_json::from_slice(request.body())
            .map_err(|_| maple_sdk::Error::Other("test decode".into()))?;
        let row = {
            let mut ledger = self.ledger.lock().unwrap();
            if request.uri().path() == "/v1/systemone" {
                ledger.classifications += 1;
                if let Some(t) = self.revoke_before_web.lock().unwrap().take() {
                    t.cancel();
                }
                return if self.unavailable.load(Ordering::Acquire) {
                    response(401, vec![])
                } else {
                    classifier(self.deny.load(Ordering::Acquire), &body["model"])
                };
            }
            if request.uri().path() != "/v1/chat/completions"
                || request.method() != "POST"
                || body["stream"] != true
            {
                ledger.wrong_route = true;
            }
            ledger.posts.push(body);
            ledger.posts.len()
        };
        let reply = self.responses.lock().unwrap().pop_front();
        let prompt_tokens = if matches!(reply, Some(Response::Long)) {
            56_000
        } else {
            10
        };
        let (deltas, finish) = match reply {
            Some(Response::Status(status)) => {
                return response(
                    status,
                    vec!["{\"error\":{\"message\":\"SYNTHETIC-DO-NOT-EXPOSE\"}}".into()],
                );
            }
            Some(Response::Overflow) => {
                return response(
                    400,
                    vec!["{\"error\":{\"message\":\"request exceeds the context window\"}}".into()],
                );
            }
            Some(Response::Answer | Response::Long) => (
                vec![json!({"content":"synthetic "}), json!({"content":"answer"})],
                "stop",
            ),
            Some(Response::Thinking) => (
                vec![
                    json!({"reasoning_content":"fixture "}),
                    json!({"reasoning_content":"note"}),
                    json!({"content":"synthetic "}),
                    json!({"content":"answer"}),
                ],
                "stop",
            ),
            Some(Response::Tool(name, args)) => (
                vec![
                    json!({"tool_calls":[{"index":0,"id":format!("call-{row}"),"type":"function","function":{"name":name,"arguments":args.to_string()}}]}),
                ],
                "tool_calls",
            ),
            Some(Response::Hold(marker)) => {
                std::fs::write(marker, "inference").expect("isolated fixture");
                cancel.cancelled().await;
                return response(400, vec![]);
            }
            Some(Response::Stop(stop)) => {
                stop.cancel();
                cancel.cancelled().await;
                self.ledger.lock().unwrap().cancelled = true;
                return Err(maple_sdk::Error::Other("cancelled".into()));
            }
            None => return response(401, vec![]),
        };
        let mut parts: Vec<String> = deltas
            .into_iter()
            .map(|delta| {
                format!(
                    "data: {}\n\n",
                    json!({"id":"fixture","choices":[{"delta":delta}]})
                )
            })
            .collect();
        parts.push(format!("data: {}\n\n",json!({"choices":[{"delta":{},"finish_reason":finish}],"usage":{"prompt_tokens":prompt_tokens,"completion_tokens":2}})));
        parts.push("data: [DONE]\n\n".into());
        response(200, parts)
    }
}
impl Script {
    async fn invoked(&self, ver: u8, cancel: CancellationToken) {
        self.ledger.lock().unwrap().searches.push(ver);
        let path = self.stall_tool.lock().unwrap().take();
        if let Some(path) = path {
            std::fs::write(path, "web").expect("isolated fixture");
            cancel.cancelled().await;
        }
    }
}
#[async_trait::async_trait]
impl MapleWebTransport for Script {
    async fn web_search(
        self: Arc<Self>,
        _request: WebSearchRequest,
        cancel: CancellationToken,
    ) -> maple_sdk::Result<WebSearchResponse> {
        self.invoked(1, cancel).await;
        Ok(WebSearchResponse {
            trace_id: None,
            results: vec![WebSearchResult {
                category: "search".into(),
                url: "https://example.com/test".into(),
                title: "fixture".into(),
                snippet: Some(if self.large_result.load(Ordering::Acquire) {
                    format!("HEAD{}TAIL", "🌲".repeat(16000))
                } else {
                    "SHARED-WEB-EVIDENCE".into()
                }),
                published_at: None,
            }],
        })
    }
    async fn web_extract(
        self: Arc<Self>,
        _request: WebExtractRequest,
        _cancel: CancellationToken,
    ) -> maple_sdk::Result<WebExtractResponse> {
        self.ledger.lock().unwrap().wrong_route = true;
        response_error()
    }
    async fn web_search_v2(
        self: Arc<Self>,
        request: WebSearchV2Request,
        cancel: CancellationToken,
    ) -> maple_sdk::Result<WebSearchV2Response> {
        self.invoked(2, cancel).await;
        self.ledger.lock().unwrap().v2_searches.push(request);
        if self.unavailable.load(Ordering::Acquire) {
            return response_error();
        }
        Ok(WebSearchV2Response {
            trace_id: None,
            results: vec![WebSearchV2Result {
                url: "https://example.com/test".into(),
                title: "fixture".into(),
                author: None,
                published_at: None,
                highlights: vec!["SHARED-WEB-EVIDENCE".into()],
            }],
        })
    }

    async fn web_contents_v2(
        self: Arc<Self>,
        request: maple_sdk::WebContentsV2Request,
        cancel: CancellationToken,
    ) -> maple_sdk::Result<maple_sdk::WebContentsV2Response> {
        if cancel.is_cancelled() {
            return response_error();
        }
        let pages = request
            .urls
            .iter()
            .map(|url| {
                let failed = url.ends_with("/error");
                maple_sdk::WebContentPage {
                    url: url.clone(),
                    title: None,
                    author: None,
                    published_at: None,
                    source: None,
                    text: (!failed).then(|| "SHARED-PAGE-EVIDENCE".into()),
                    error: failed.then(|| maple_sdk::WebExtractPageError {
                        code: "PRIVATE-ERROR-CODE".into(),
                        message: "SYNTHETIC-DO-NOT-EXPOSE".into(),
                    }),
                }
            })
            .collect();
        self.ledger.lock().unwrap().v2_contents.push(request);
        if self.unavailable.load(Ordering::Acquire) {
            return response_error();
        }
        Ok(maple_sdk::WebContentsV2Response {
            trace_id: None,
            pages,
        })
    }
}
fn response_error<T>() -> maple_sdk::Result<T> {
    Err(maple_sdk::Error::Other("unexpected fixture call".into()))
}

/// Project only the common part of a synthetic request. No user, system or
/// environment prompt is returned. One fake exchange feeds both test hosts.
pub fn contract(ledger: &Ledger) -> Value {
    let first = &ledger.posts[0];
    let last = ledger.posts.last().expect("one or more model requests");
    let schemas = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| {
            matches!(
                t["function"]["name"].as_str(),
                Some("web_search" | "open_url")
            )
        })
        .cloned()
        .collect::<Vec<_>>();
    let last_messages = last["messages"].as_array().unwrap();
    let tool = last_messages.iter().rev().find(|m| m["role"] == "tool");
    let call = last_messages
        .iter()
        .rev()
        .find(|m| m["tool_calls"].is_array());
    let roles = ledger
        .posts
        .iter()
        .map(|request| {
            request["messages"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|m| m["role"].as_str().filter(|r| *r != "system"))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let echoes = ledger
        .posts
        .iter()
        .map(|request| {
            request["messages"]
                .to_string()
                .matches("Synthetic device turn 74")
                .count()
        })
        .collect::<Vec<_>>();
    json!({"web_schemas":schemas,"roles":roles,"input_occurrences":echoes,
        "call":call.map(|m|&m["tool_calls"]),"result":tool,
        "streaming":ledger.posts.iter().all(|r|r["stream"]==true),
        "classifications":ledger.classifications,"web_calls":ledger.searches,
        "requests":ledger.posts.len(),"wrong_route":ledger.wrong_route})
}

pub fn visible(rows: &[crate::AgentTimelineItem]) -> Value {
    Value::Array(
        rows.iter()
            .map(|r| {
                json!([
                    r.item_type,
                    r.role,
                    r.title,
                    r.text,
                    r.status,
                    r.input,
                    r.output,
                    r.call_id,
                    r.label
                ])
            })
            .collect(),
    )
}
