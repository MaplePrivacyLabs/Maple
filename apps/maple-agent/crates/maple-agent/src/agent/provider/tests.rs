use super::*;
use futures_util::FutureExt;
use pi_ai::{
    AssistantMessage, StopReason, SystemMessage, ThinkingContent, Tool, ToolResultMessage,
    UserMessage, is_context_overflow, is_retryable_error,
};
use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

/// One scripted reply of the fake transport.
enum Reply {
    Response {
        status: u16,
        headers: Vec<(&'static str, &'static str)>,
        chunks: Vec<Result<&'static str, maple_sdk::Error>>,
        /// Hold the body open after the chunks instead of ending it.
        stall_after: bool,
    },
    Fail(maple_sdk::Error),
    /// Never answer; settle only once the request is cancelled.
    Stall,
}

fn sse(status: u16, chunks: Vec<&'static str>) -> Reply {
    Reply::Response {
        status,
        headers: Vec::new(),
        chunks: chunks.into_iter().map(Ok).collect(),
        stall_after: false,
    }
}

#[derive(Debug)]
struct Captured {
    method: String,
    uri: String,
    accept: Option<String>,
    body: Value,
}

/// An inference transport that replays scripted replies and records what it
/// was sent and whether each send settled.
#[derive(Default)]
struct FakeTransport {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<Captured>>,
    saw_cancel: AtomicBool,
    settled: AtomicUsize,
}

impl FakeTransport {
    fn new(replies: Vec<Reply>) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            ..Self::default()
        })
    }
}

#[async_trait]
impl MapleInferenceTransport for FakeTransport {
    async fn send_inference_request(
        self: Arc<Self>,
        request: InferenceRequest,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<InferenceResponse> {
        self.requests.lock().unwrap().push(Captured {
            method: request.method().to_string(),
            uri: request.uri().to_string(),
            accept: request
                .headers()
                .get(http::header::ACCEPT)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string),
            body: serde_json::from_slice(request.body()).unwrap_or(Value::Null),
        });
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("a scripted reply");
        let result = match reply {
            Reply::Stall => {
                cancel_token.cancelled().await;
                self.saw_cancel.store(true, Ordering::SeqCst);
                // Like the real session, finish reconciling before returning.
                tokio::task::yield_now().await;
                Err(maple_sdk::Error::Other("cancelled".into()))
            }
            Reply::Fail(error) => Err(error),
            Reply::Response {
                status,
                headers,
                chunks,
                stall_after,
            } => {
                let chunks: Vec<maple_sdk::Result<Bytes>> = chunks
                    .into_iter()
                    .map(|chunk| chunk.map(|text| Bytes::from_static(text.as_bytes())))
                    .collect();
                let body = futures_util::stream::iter(chunks);
                let body: OpenSecretResponseBody = if stall_after {
                    Box::pin(body.chain(futures_util::stream::pending()))
                } else {
                    Box::pin(body)
                };
                let mut response = http::Response::new(body);
                *response.status_mut() = http::StatusCode::from_u16(status).unwrap();
                for (name, value) in headers {
                    response
                        .headers_mut()
                        .append(name, http::HeaderValue::from_static(value));
                }
                Ok(response)
            }
        };
        self.settled.fetch_add(1, Ordering::SeqCst);
        result
    }
}

fn model(id: &str) -> Model {
    maple_model(id, None, None)
}

fn context(text: &str) -> Context {
    Context::new(
        "You are Maple.",
        Vec::new(),
        vec![Message::User(UserMessage {
            content: vec![Content::text(text)],
            timestamp: 1,
        })],
    )
}

async fn respond(transport: Arc<FakeTransport>, model: &Model) -> AssistantMessage {
    MapleStreamFn::new(transport)
        .stream(model, context("hi"), StreamOptions::default())
        .result()
        .await
}

async fn failure(reply: Reply) -> AssistantMessage {
    let message = respond(FakeTransport::new(vec![reply]), &model("glm-5-3")).await;
    assert_eq!(message.stop_reason, StopReason::Error, "{message:?}");
    message
}

const TEXT_STREAM: [&str; 3] = [
    "data: {\"id\":\"r1\",\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n",
    "data: [DONE]\n\n",
];

#[tokio::test]
async fn requests_go_to_chat_completions_and_stream_back() {
    let transport = FakeTransport::new(vec![sse(200, TEXT_STREAM.to_vec())]);
    let message = respond(transport.clone(), &model("glm-5-3")).await;
    assert_eq!(message.stop_reason, StopReason::Stop);
    assert_eq!(message.text(), "Hello");
    assert_eq!(message.usage.input, 10);
    assert_eq!(message.model, "glm-5-3");

    let requests = transport.requests.lock().unwrap();
    let request = &requests[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.uri, CHAT_COMPLETIONS_PATH);
    assert_eq!(request.accept.as_deref(), Some("text/event-stream"));
    assert_eq!(request.body["model"], "glm-5-3");
    assert_eq!(request.body["stream"], true);
    // The first version sends no thinking control and no output cap.
    assert!(request.body.get("reasoning_effort").is_none());
    assert!(request.body.get("max_tokens").is_none());
    assert!(request.body.get("max_completion_tokens").is_none());
    assert!(request.body.get("prompt_cache_key").is_none());
}

#[tokio::test]
async fn requests_send_session_id_as_prompt_cache_key_for_maple_models() {
    let transport = FakeTransport::new(vec![
        sse(200, TEXT_STREAM.to_vec()),
        sse(200, TEXT_STREAM.to_vec()),
        sse(200, TEXT_STREAM.to_vec()),
        sse(200, TEXT_STREAM.to_vec()),
    ]);
    let stream_fn = MapleStreamFn::new(transport.clone());
    let model = model("deepseek-v4-1-flash-1214");

    // Stable session ID is serialized as `prompt_cache_key`, preserving any
    // caller-supplied `on_payload` adjustments (e.g. `/btw` `tool_choice`).
    let with_session_and_hook = StreamOptions {
        session_id: Some(" 019b1234-5678-7abc-8def-0123456789ab ".into()),
        on_payload: Some(Arc::new(|mut payload| {
            if let Some(body) = payload.as_object_mut() {
                body.insert("tool_choice".into(), json!("none"));
            }
            futures_util::future::ready(payload).boxed()
        })),
        ..StreamOptions::default()
    };
    let message = stream_fn
        .stream(&model, context("hi"), with_session_and_hook)
        .result()
        .await;
    assert_eq!(message.stop_reason, StopReason::Stop);

    // Oversized session IDs are truncated to the 64-char limit.
    let long_session = StreamOptions {
        session_id: Some("x".repeat(70)),
        ..StreamOptions::default()
    };
    let message = stream_fn
        .stream(&model, context("hi"), long_session)
        .result()
        .await;
    assert_eq!(message.stop_reason, StopReason::Stop);

    // Explicit `prompt_cache_key` set by an earlier hook is preserved.
    let explicit_key = StreamOptions {
        session_id: Some("session-fallback".into()),
        on_payload: Some(Arc::new(|mut payload| {
            if let Some(body) = payload.as_object_mut() {
                body.insert("prompt_cache_key".into(), json!("custom-key"));
            }
            futures_util::future::ready(payload).boxed()
        })),
        ..StreamOptions::default()
    };
    let message = stream_fn
        .stream(&model, context("hi"), explicit_key)
        .result()
        .await;
    assert_eq!(message.stop_reason, StopReason::Stop);

    // Empty or whitespace-only session IDs omit `prompt_cache_key`.
    let with_empty = StreamOptions {
        session_id: Some("   ".into()),
        ..StreamOptions::default()
    };
    let message = stream_fn
        .stream(&model, context("hi"), with_empty)
        .result()
        .await;
    assert_eq!(message.stop_reason, StopReason::Stop);

    let requests = transport.requests.lock().unwrap();
    assert_eq!(
        requests[0].body["prompt_cache_key"],
        "019b1234-5678-7abc-8def-0123456789ab"
    );
    assert_eq!(requests[0].body["tool_choice"], "none");
    assert_eq!(requests[1].body["prompt_cache_key"], "x".repeat(64));
    assert_eq!(requests[2].body["prompt_cache_key"], "custom-key");
    assert!(requests[3].body.get("prompt_cache_key").is_none());
}

fn json_reply(
    status: u16,
    headers: Vec<(&'static str, &'static str)>,
    body: &'static str,
) -> Reply {
    Reply::Response {
        status,
        headers,
        chunks: vec![Ok(body)],
        stall_after: false,
    }
}

#[tokio::test]
async fn a_response_carries_its_headers_to_pi() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let transport = FakeTransport::new(vec![Reply::Response {
        status: 200,
        headers: vec![("X-Request-Id", "r1")],
        chunks: TEXT_STREAM.iter().map(|chunk| Ok(*chunk)).collect(),
        stall_after: false,
    }]);
    let options = StreamOptions {
        on_response: Some(Arc::new(move |response| {
            sink.lock().unwrap().push(response);
            Box::pin(async {})
        })),
        ..StreamOptions::default()
    };
    let message = MapleStreamFn::new(transport)
        .stream(&model("glm-5-3"), context("hi"), options)
        .result()
        .await;
    assert_eq!(message.stop_reason, StopReason::Stop);
    let seen = seen.lock().unwrap();
    assert_eq!(seen[0].status, 200);
    assert_eq!(
        seen[0].headers.get("x-request-id").map(String::as_str),
        Some("r1")
    );
}

const SYSTEM_ONE_REPLY: &str = r#"{"id":"so_1","model":"glm-5-3-flash","answers":{"urgent":{"type":"noul","noul":0.9,"temperature":1.0,"option_mass":0.98}},"usage":{"input_tokens":120,"output_tokens":1,"cached_tokens":20,"requests":1}}"#;

fn urgent_ticket() -> pi_ai::ClassifierContext {
    pi_ai::ClassifierContext {
        state: json!({ "ticket": "Charged twice" }),
        images: Vec::new(),
        questions: [(
            "urgent".to_string(),
            pi_ai::ClassifierQuestion::bool("Is it urgent?"),
        )]
        .into_iter()
        .collect(),
    }
}

#[tokio::test]
async fn system_one_classifies_over_the_accounts_transport() {
    let transport = FakeTransport::new(vec![
        // A rate limit that names its wait is sent again after it.
        json_reply(
            429,
            vec![("retry-after-ms", "1")],
            r#"{"error":{"message":"slow down"}}"#,
        ),
        json_reply(200, Vec::new(), SYSTEM_ONE_REPLY),
    ]);
    let registry = maple_model_registry(transport.clone(), []);
    let model = registry
        .find_classifier(MAPLE_PROVIDER, SYSTEM_ONE_MODEL_ID)
        .expect("System One is registered");
    assert!(model.supports_images());
    let result = registry
        .classify(&model, urgent_ticket(), pi_ai::ClassifierOptions::default())
        .await;
    assert!(!result.is_failure(), "{result:?}");
    assert!(matches!(
        result.answers["urgent"],
        pi_ai::ClassifierAnswer::Bool { probability, .. } if probability == 0.9
    ));
    assert_eq!(result.response_id.as_deref(), Some("so_1"));
    let usage = result.usage.expect("usage");
    assert_eq!((usage.input, usage.cache_read, usage.output), (100, 20, 1));

    let requests = transport.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(request.method, "POST");
        assert_eq!(request.uri, SYSTEM_ONE_PATH);
        assert_eq!(request.accept.as_deref(), Some("application/json"));
    }
    assert_eq!(requests[1].body["model"], SYSTEM_ONE_MODEL_ID);
    assert_eq!(requests[1].body["questions"]["urgent"]["type"], "noul");
}

#[tokio::test]
async fn decision_models_classify_text_through_the_same_api() {
    let transport = FakeTransport::new(vec![json_reply(200, Vec::new(), SYSTEM_ONE_REPLY)]);
    let registry = maple_model_registry(transport.clone(), []);
    for id in ["decision-small", "decision-medium", "decision-large"] {
        let model = registry
            .find_classifier(MAPLE_PROVIDER, id)
            .expect("decision model is registered");
        assert!(!model.supports_images(), "{id}");
        assert_eq!(model.context_window, 32_768, "{id}");
    }
    let model = registry
        .find_classifier(MAPLE_PROVIDER, "decision-medium")
        .unwrap();
    let result = registry
        .classify(&model, urgent_ticket(), pi_ai::ClassifierOptions::default())
        .await;
    assert!(!result.is_failure(), "{result:?}");
    let requests = transport.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].uri, SYSTEM_ONE_PATH);
    assert_eq!(requests[0].body["model"], "decision-medium");
}

#[tokio::test]
async fn a_failed_system_one_request_keeps_its_body_out_of_the_error() {
    let transport = FakeTransport::new(vec![json_reply(
        422,
        Vec::new(),
        r#"{"error":{"message":"the state mentions a secret","code":"system_one_too_many_questions"}}"#,
    )]);
    let registry = maple_model_registry(transport, []);
    let model = registry
        .find_classifier(MAPLE_PROVIDER, SYSTEM_ONE_MODEL_ID)
        .unwrap();
    let result = registry
        .classify(&model, urgent_ticket(), pi_ai::ClassifierOptions::default())
        .await;
    assert!(result.is_failure());
    let error = result.error_message.unwrap();
    assert!(error.starts_with("System One API error (422)"), "{error}");
    assert!(
        error.contains("Maple rejected the inference request (status 422)"),
        "{error}"
    );
    assert!(!error.contains("secret"), "{error}");
}

#[tokio::test]
async fn http_errors_become_fixed_messages_pi_classifies() {
    struct Case {
        status: u16,
        body: &'static str,
        text: &'static str,
        retryable: bool,
        overflow: bool,
    }
    let cases = [
        Case {
            status: 401,
            body: "{\"error\":{\"message\":\"token expired for user@example.com\"}}",
            text: AUTHENTICATION_ERROR_MESSAGE,
            retryable: false,
            overflow: false,
        },
        Case {
            status: 402,
            body: "",
            text: CREDITS_EXHAUSTED_MESSAGE,
            retryable: false,
            overflow: false,
        },
        Case {
            status: 413,
            body: "",
            text: CONTEXT_OVERFLOW_MESSAGE,
            retryable: false,
            overflow: true,
        },
        Case {
            status: 400,
            body: "{\"error\":{\"message\":\"This model's maximum context length is 1000 tokens\"}}",
            text: CONTEXT_OVERFLOW_MESSAGE,
            retryable: false,
            overflow: true,
        },
        Case {
            status: 400,
            body: "{\"error\":{\"message\":\"bad tool schema\"}}",
            text: "Maple rejected the inference request (status 400)",
            retryable: false,
            overflow: false,
        },
        Case {
            status: 429,
            body: "{\"error\":{\"message\":\"slow down: too many tokens per minute\"}}",
            text: RATE_LIMIT_MESSAGE,
            retryable: true,
            overflow: false,
        },
        Case {
            status: 429,
            body: "{\"error\":{\"code\":\"inference_capacity\",\"message\":\"model busy\"}}",
            text: INFERENCE_CAPACITY_MESSAGE,
            retryable: true,
            overflow: false,
        },
        Case {
            status: 503,
            body: "upstream connect error",
            text: "Maple server error (status 503)",
            retryable: true,
            overflow: false,
        },
        Case {
            status: 507,
            body: "",
            text: "Maple server error (status 507)",
            retryable: true,
            overflow: false,
        },
        Case {
            status: 404,
            body: "",
            text: ENDPOINT_NOT_FOUND_MESSAGE,
            retryable: false,
            overflow: false,
        },
    ];
    for case in cases {
        let message = failure(Reply::Response {
            status: case.status,
            headers: Vec::new(),
            chunks: vec![Ok(case.body)],
            stall_after: false,
        })
        .await;
        let error = message.error_message.clone().unwrap();
        assert_eq!(
            error,
            format!("{}: {}", case.status, json!({"message": case.text}))
        );
        // The provider's own text never reaches the message.
        assert!(!error.contains("example.com") && !error.contains("schema"));
        assert_eq!(is_retryable_error(&message), case.retryable, "{error}");
        assert_eq!(
            is_context_overflow(&message, None),
            case.overflow,
            "{error}"
        );
    }
}

/// The enclave's body when a provider rejects a request as too long.
const ENCLAVE_CONTEXT_REJECTION: &str = r#"{"status":400,"message":"Upstream provider rejected the request because it exceeds the context window. Reduce the input or requested output tokens.","error":{"message":"Upstream provider rejected the request because it exceeds the context window. Reduce the input or requested output tokens.","code":"context_length_exceeded","type":"invalid_request_error"}}"#;

#[tokio::test]
async fn the_enclave_context_rejection_is_an_overflow_on_both_paths() {
    let over_http = failure(Reply::Response {
        status: 400,
        headers: Vec::new(),
        chunks: vec![Ok(ENCLAVE_CONTEXT_REJECTION)],
        stall_after: false,
    })
    .await;
    let over_sdk = failure(Reply::Fail(maple_sdk::Error::Api {
        status: 400,
        message: ENCLAVE_CONTEXT_REJECTION.into(),
    }))
    .await;
    for message in [over_http, over_sdk] {
        let error = message.error_message.clone().unwrap();
        assert!(error.contains(CONTEXT_OVERFLOW_MESSAGE), "{error}");
        assert!(is_context_overflow(&message, None), "{error}");
    }
}

#[tokio::test]
async fn transport_failures_become_fixed_messages_pi_classifies() {
    let cases: Vec<(maple_sdk::Error, &str, bool)> = vec![
        (
            maple_sdk::Error::Authentication("expired".into()),
            AUTHENTICATION_ERROR_MESSAGE,
            false,
        ),
        (
            maple_sdk::Error::Api {
                status: 402,
                message: "no credits".into(),
            },
            CREDITS_EXHAUSTED_MESSAGE,
            false,
        ),
        (
            maple_sdk::Error::Api {
                status: 403,
                message: r#"{"status":403,"message":"Usage limit reached","error":{"message":"Usage limit reached","code":"usage_limit_reached"}}"#.into(),
            },
            USAGE_LIMIT_MESSAGE,
            false,
        ),
        (
            maple_sdk::Error::Api {
                status: 403,
                message: r#"{"status":403,"message":"Model not available on current plan","error":{"message":"Model not available on current plan","code":"model_not_available_on_plan"}}"#.into(),
            },
            "Maple rejected the inference request (status 403)",
            false,
        ),
        (
            maple_sdk::Error::Api {
                status: 429,
                message: String::new(),
            },
            RATE_LIMIT_MESSAGE,
            true,
        ),
        (
            maple_sdk::Error::Api {
                status: 502,
                message: String::new(),
            },
            "Maple server error (status 502)",
            true,
        ),
        (
            maple_sdk::Error::AttestationVerificationFailed(
                "This device's clock is about 2 hours behind the secure enclave".into(),
            ),
            DEVICE_CLOCK_ERROR_MESSAGE,
            false,
        ),
        (
            maple_sdk::Error::AttestationVerificationFailed("bad document".into()),
            ATTESTATION_VERIFICATION_ERROR_MESSAGE,
            false,
        ),
        (
            maple_sdk::Error::Decryption("tag mismatch".into()),
            SECURE_CONNECTION_ERROR_MESSAGE,
            false,
        ),
        (
            maple_sdk::Error::Configuration("no url".into()),
            PREPARE_ERROR_MESSAGE,
            false,
        ),
    ];
    for (error, text, retryable) in cases {
        let message = failure(Reply::Fail(error)).await;
        assert_eq!(message.error_message.as_deref(), Some(text));
        assert_eq!(is_retryable_error(&message), retryable, "{text}");
        assert!(!is_context_overflow(&message, None), "{text}");
    }
}

#[tokio::test]
async fn usage_limit_reached_is_the_only_403_with_a_billing_message() {
    const USAGE_BODY: &str = r#"{"status":403,"message":"Usage limit reached","error":{"message":"Usage limit reached","code":"usage_limit_reached"}}"#;
    const PLAN_BODY: &str = r#"{"status":403,"message":"Model not available on current plan","error":{"message":"Model not available on current plan","code":"model_not_available_on_plan"}}"#;
    const FREE_BODY: &str = r#"{"status":403,"message":"Free tier token limit exceeded","error":{"message":"Free tier token limit exceeded","code":"free_tier_token_limit_exceeded"}}"#;

    let usage = failure(json_reply(
        403,
        vec![
            ("x-opensecret-error-contract", "1"),
            ("x-opensecret-error-code", "usage_limit_reached"),
        ],
        USAGE_BODY,
    ))
    .await;
    let error = usage.error_message.as_deref().unwrap();
    assert!(error.contains(USAGE_LIMIT_MESSAGE), "{error}");
    assert!(!error.contains("Usage limit reached"), "{error}");
    assert!(!is_retryable_error(&usage), "{error}");
    assert!(!is_context_overflow(&usage, None), "{error}");

    let without_header = failure(json_reply(403, Vec::new(), USAGE_BODY)).await;
    assert!(
        without_header
            .error_message
            .as_deref()
            .unwrap()
            .contains(USAGE_LIMIT_MESSAGE)
    );

    let mismatched = [
        json_reply(
            403,
            vec![("x-opensecret-error-code", "model_not_available_on_plan")],
            USAGE_BODY,
        ),
        json_reply(
            403,
            vec![
                ("x-opensecret-error-code", "usage_limit_reached"),
                ("x-opensecret-error-code", "usage_limit_reached"),
            ],
            USAGE_BODY,
        ),
        json_reply(
            403,
            vec![("x-opensecret-error-code", "usage_limit_reached")],
            r#"{"status":403,"message":"Usage limit reached"}"#,
        ),
        json_reply(
            403,
            vec![("x-opensecret-error-code", "model_not_available_on_plan")],
            PLAN_BODY,
        ),
        json_reply(
            403,
            vec![("x-opensecret-error-code", "free_tier_token_limit_exceeded")],
            FREE_BODY,
        ),
        json_reply(403, Vec::new(), ""),
    ];
    for reply in mismatched {
        let message = failure(reply).await;
        let error = message.error_message.as_deref().unwrap();
        assert!(
            error.contains("Maple rejected the inference request (status 403)"),
            "{error}"
        );
        assert!(!error.contains(USAGE_LIMIT_MESSAGE), "{error}");
        assert!(!is_retryable_error(&message), "{error}");
    }
}

#[tokio::test]
async fn a_lost_secure_session_is_not_retried() {
    let message = failure(Reply::Response {
        status: 400,
        headers: vec![
            ("x-opensecret-error-contract", "1"),
            ("x-opensecret-error-code", "session_not_found"),
        ],
        chunks: vec![Ok("{}")],
        stall_after: false,
    })
    .await;
    assert_eq!(
        message.error_message.as_deref(),
        Some(SECURE_CONNECTION_ERROR_MESSAGE)
    );
    assert!(!is_retryable_error(&message));
}

#[tokio::test]
async fn an_error_frame_in_a_successful_response_fails_the_reply() {
    let message = failure(sse(
        200,
        vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"Par\"}}]}\n\n",
            "data: {\"error\":{\"message\":\"upstream overloaded\"}}\n\n",
        ],
    ))
    .await;
    assert_eq!(
        message.error_message.as_deref(),
        Some("upstream overloaded")
    );
    assert!(is_retryable_error(&message));
}

#[tokio::test]
async fn a_truncated_stream_is_a_retryable_failure() {
    let message = failure(sse(
        200,
        vec!["data: {\"choices\":[{\"delta\":{\"content\":\"Par\"}}]}\n\n"],
    ))
    .await;
    assert!(is_retryable_error(&message), "{message:?}");
}

#[tokio::test]
async fn a_broken_encrypted_stream_is_terminal_and_other_stream_errors_are_not() {
    let message = failure(Reply::Response {
        status: 200,
        headers: Vec::new(),
        chunks: vec![
            Ok("data: {\"choices\":[{\"delta\":{\"content\":\"Par\"}}]}\n\n"),
            Err(maple_sdk::Error::Decryption("tag mismatch".into())),
        ],
        stall_after: false,
    })
    .await;
    assert_eq!(
        message.error_message.as_deref(),
        Some(SECURE_CONNECTION_ERROR_MESSAGE)
    );
    assert!(!is_retryable_error(&message));

    let message = failure(Reply::Response {
        status: 200,
        headers: Vec::new(),
        chunks: vec![Err(maple_sdk::Error::Other("reset".into()))],
        stall_after: false,
    })
    .await;
    assert_eq!(message.error_message.as_deref(), Some(STREAM_ERROR_MESSAGE));
    assert!(is_retryable_error(&message));
}

#[tokio::test]
async fn a_server_that_never_answers_or_goes_quiet_times_out() {
    let transport = FakeTransport::new(vec![Reply::Stall]);
    let message = respond(transport.clone(), &model("glm-5-3")).await;
    assert_eq!(
        message.error_message.as_deref(),
        Some(REQUEST_TIMEOUT_MESSAGE)
    );
    assert!(is_retryable_error(&message));
    // The transport was told to stop and settled before the error came back.
    assert!(transport.saw_cancel.load(Ordering::SeqCst));
    assert_eq!(transport.settled.load(Ordering::SeqCst), 1);

    let message = failure(Reply::Response {
        status: 200,
        headers: Vec::new(),
        chunks: vec![Ok(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Par\"}}]}\n\n",
        )],
        stall_after: true,
    })
    .await;
    assert_eq!(
        message.error_message.as_deref(),
        Some(STREAM_TIMEOUT_MESSAGE)
    );
    assert!(is_retryable_error(&message));
}

#[tokio::test]
async fn stopping_a_run_cancels_the_send_and_lets_it_settle() {
    let transport = FakeTransport::new(vec![Reply::Stall]);
    let cancel = CancellationToken::new();
    let options = StreamOptions {
        cancel: cancel.clone(),
        ..StreamOptions::default()
    };
    let stream =
        MapleStreamFn::new(transport.clone()).stream(&model("glm-5-3"), context("hi"), options);
    while transport.requests.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    cancel.cancel();
    let message = stream.result().await;
    assert_eq!(message.stop_reason, StopReason::Aborted);
    for _ in 0..100 {
        if transport.settled.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(transport.saw_cancel.load(Ordering::SeqCst));
    assert_eq!(transport.settled.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_dropped_stream_still_lets_the_send_settle() {
    let transport = FakeTransport::new(vec![Reply::Stall]);
    let cancel = CancellationToken::new();
    let options = StreamOptions {
        cancel: cancel.clone(),
        ..StreamOptions::default()
    };
    let stream =
        MapleStreamFn::new(transport.clone()).stream(&model("glm-5-3"), context("hi"), options);
    while transport.requests.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    drop(stream);
    // A run that ends cancels its token; the send then settles on its own.
    cancel.cancel();
    for _ in 0..100 {
        if transport.settled.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(transport.settled.load(Ordering::SeqCst), 1);
}

fn screenshot_result(id: &str, data: &str) -> Message {
    Message::ToolResult(ToolResultMessage {
        tool_call_id: id.into(),
        tool_name: "computer".into(),
        content: vec![
            Content::text("screen"),
            Content::Image(pi_ai::ImageContent {
                data: data.into(),
                mime_type: "image/png".into(),
            }),
        ],
        details: None,
        usage: None,
        is_error: false,
        timestamp: 0,
    })
}

#[test]
fn only_the_newest_tool_result_images_stay_in_a_request() {
    let user_image = Message::User(UserMessage {
        content: vec![Content::Image(pi_ai::ImageContent {
            data: "user".into(),
            mime_type: "image/png".into(),
        })],
        timestamp: 0,
    });
    let mut messages = vec![user_image.clone()];
    for index in 0..5 {
        messages.push(screenshot_result(
            &format!("c{index}"),
            &format!("shot{index}"),
        ));
    }
    bound_tool_result_images(&mut messages);
    assert_eq!(messages[0], user_image);
    let images: Vec<bool> = messages[1..]
        .iter()
        .map(|message| match message {
            Message::ToolResult(result) => matches!(result.content[1], Content::Image(_)),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(images, vec![false, false, true, true, true]);
    let Message::ToolResult(oldest) = &messages[1] else {
        unreachable!()
    };
    assert_eq!(oldest.content[1], Content::text(SUPERSEDED_IMAGE_MARKER));
}

#[tokio::test]
async fn selected_images_materialize_after_screenshot_filtering_and_keep_source_references() {
    use crate::agent::attachments::{AgentImageUpload, fixture_attachment_store};
    const TASK: &str = "018ddbcc-b80b-7c20-8123-000000000001";
    const OTHER: &str = "018ddbcc-b80b-7c20-8123-000000000002";
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";
    let root = tempfile::tempdir().unwrap();
    let attachments = fixture_attachment_store(root.path(), &[TASK, OTHER]);
    let upload = AgentImageUpload {
        name: "shot.png".into(),
        data_url: format!("data:image/png;base64,{PNG}"),
    };
    let foreign = attachments
        .store_uploads(OTHER, std::slice::from_ref(&upload))
        .unwrap()
        .remove(0);
    let retained = attachments
        .store_uploads(TASK, &[upload])
        .unwrap()
        .remove(0);
    let faux = pi_ai::faux::FauxProvider::new();
    faux.push_text("seen");
    let stream = AttachmentStreamFn {
        inner: Arc::new(faux.clone()),
        attachments,
        session_id: TASK.into(),
    };
    // Reading the oldest reference would fail task ownership. It must be
    // removed before any materialization, while the retained image is real.
    let original = vec![
        screenshot_result("old", &foreign.source),
        screenshot_result("one", &retained.source),
        screenshot_result("two", &retained.source),
        screenshot_result("three", &retained.source),
    ];
    let result = stream
        .stream(
            &model("glm-5-3"),
            Context::from_messages(original.clone()),
            StreamOptions::default(),
        )
        .result()
        .await;
    assert_eq!(result.stop_reason, StopReason::Stop);
    let request = faux.requests().pop().unwrap();
    let Message::ToolResult(old) = &request.context.messages[0] else {
        panic!("tool result")
    };
    assert_eq!(old.content[1], Content::text(SUPERSEDED_IMAGE_MARKER));
    assert!(!old.is_error);
    for message in &request.context.messages[1..] {
        let Message::ToolResult(tool) = message else {
            panic!("tool result")
        };
        assert!(matches!(&tool.content[1], Content::Image(image) if image.data == PNG));
    }
    assert!(
        matches!(&original[1], Message::ToolResult(tool) if matches!(&tool.content[1], Content::Image(image) if image.data == retained.source))
    );

    // Missing retained pixels are harmless text; tool identity and success
    // survive. A wrong-task retained reference still fails before inference.
    std::fs::remove_file(&retained.execution_path).unwrap();
    faux.push_text("unavailable");
    let result = stream
        .stream(
            &model("glm-5-3"),
            Context::from_messages(vec![screenshot_result("missing", &retained.source)]),
            StreamOptions::default(),
        )
        .result()
        .await;
    assert_eq!(result.stop_reason, StopReason::Stop);
    let request = faux.requests().pop().unwrap();
    let Message::ToolResult(tool) = &request.context.messages[0] else {
        panic!("tool result")
    };
    assert_eq!(tool.tool_call_id, "missing");
    assert!(!tool.is_error);
    assert_eq!(tool.content[1], Content::text("Image no longer available."));
    let result = stream
        .stream(
            &model("glm-5-3"),
            Context::from_messages(vec![screenshot_result("foreign", &foreign.source)]),
            StreamOptions::default(),
        )
        .result()
        .await;
    assert_eq!(result.stop_reason, StopReason::Error);
    assert_eq!(faux.requests().len(), 2);
}

const KIMI_TOOL_STREAM: [&str; 4] = [
    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"shell:0\",\"function\":{\"name\":\"shell\",\"arguments\":\"{}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"chatcmpl-tool-abc\",\"function\":{\"name\":\"read\",\"arguments\":\"{}\"}}]}}]}\n\n",
    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
    "data: [DONE]\n\n",
];

#[tokio::test]
async fn kimi_k3_legacy_tool_ids_get_unique_ids() {
    let transport = FakeTransport::new(vec![sse(200, KIMI_TOOL_STREAM.to_vec())]);
    let mut stream = MapleStreamFn::new(transport).stream(
        &model("kimi-k3"),
        context("hi"),
        StreamOptions::default(),
    );
    let mut started = Vec::new();
    let mut final_ids = Vec::new();
    while let Some(event) = stream.next().await {
        match event {
            AssistantMessageEvent::ToolCallStart { id, .. } => started.push(id),
            AssistantMessageEvent::Done { message } => {
                final_ids = message.tool_calls().map(|call| call.id.clone()).collect();
            }
            _ => {}
        }
    }
    assert_eq!(final_ids.len(), 2);
    assert!(final_ids[0].starts_with("chatcmpl-tool-") && final_ids[0] != "shell:0");
    assert_eq!(final_ids[1], "chatcmpl-tool-abc");
    assert_eq!(started, final_ids);

    // Other models keep the ids they were sent.
    let transport = FakeTransport::new(vec![sse(200, KIMI_TOOL_STREAM.to_vec())]);
    let message = respond(transport, &model("glm-5-3")).await;
    assert_eq!(message.tool_calls().next().unwrap().id, "shell:0");
}

#[test]
fn legacy_kimi_ids_name_their_tool() {
    assert!(is_legacy_kimi_tool_id("shell", "shell"));
    assert!(is_legacy_kimi_tool_id("shell:12", "shell"));
    assert!(!is_legacy_kimi_tool_id("shell:", "shell"));
    assert!(!is_legacy_kimi_tool_id("chatcmpl-tool-1", "shell"));
    assert!(!is_legacy_kimi_tool_id("call_abc", "shell"));
}

fn catalog() -> maple_sdk::ModelCatalogResponse {
    serde_json::from_value(json!({
        "object": "list",
        "data": [
            {"id": "glm-5-3", "context_window": 200000, "max_context_tokens": 200000,
             "capabilities": {"chat": true, "vision": false}},
            {"id": "kimi-k3", "context_window": 256000, "capabilities": {"vision": true}},
            {"id": "odd", "context_window": 1000, "max_context_tokens": 2000},
        ],
        "aliases": [
            {"id": "auto:powerful", "target_model": "kimi-k3"},
            {"id": "auto:text", "target_model": "kimi-k3", "capabilities": {"vision": false}},
        ],
    }))
    .unwrap()
}

#[test]
fn catalog_entries_resolve_aliases_and_reconcile_limits() {
    let catalog = catalog();
    assert_eq!(
        catalog_entry(&catalog, "glm-5-3"),
        Some(CatalogEntry {
            context_window: Some(200_000),
            vision: Some(false),
            ..CatalogEntry::default()
        })
    );
    assert_eq!(
        catalog_entry(&catalog, "auto:powerful"),
        Some(CatalogEntry {
            context_window: Some(256_000),
            vision: Some(true),
            ..CatalogEntry::default()
        })
    );
    // An explicit alias capability, false included, overrides the target's.
    assert_eq!(
        catalog_entry(&catalog, "auto:text").unwrap().vision,
        Some(false)
    );
    // Disagreeing limits are unknown.
    assert_eq!(catalog_entry(&catalog, "odd").unwrap().context_window, None);
    assert_eq!(catalog_entry(&catalog, "missing"), None);
}

#[test]
fn maple_models_carry_the_catalog_and_send_no_thinking_control() {
    let catalog = catalog();
    let entry = catalog_entry(&catalog, "kimi-k3");
    let model = maple_model("kimi-k3", entry.as_ref(), None);
    assert_eq!(model.provider, MAPLE_PROVIDER);
    assert_eq!(model.api, MAPLE_API);
    assert_eq!(model.context_window, 256_000);
    assert!(model.supports_images());
    assert!(!model.reasoning);
    assert_eq!(model.thinking_levels(), vec![pi_ai::ThinkingLevel::Off]);
    assert_eq!(model.max_tokens, 0);

    let unknown = maple_model("new-model", None, None);
    assert_eq!(unknown.context_window, DEFAULT_CONTEXT_WINDOW);
    assert!(!unknown.supports_images());
    // MAPLE_CONTEXT_LIMIT wins over the catalog.
    assert_eq!(
        maple_model("kimi-k3", entry.as_ref(), Some(64_000)).context_window,
        64_000
    );
}

#[tokio::test]
async fn an_alias_gets_its_own_reasoning_back_even_when_another_model_answered() {
    // The alias answers from another model family; the reply is recorded
    // under the requested id, so its reasoning goes back on the next turn.
    let transport = FakeTransport::new(vec![
        sse(
            200,
            vec![
                "data: {\"model\":\"kimi-k3-0905\",\"choices\":[{\"delta\":{\"reasoning_content\":\"plan\"}}]}\n\n",
                "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
            ],
        ),
        sse(200, TEXT_STREAM.to_vec()),
    ]);
    let alias = model("auto:powerful");
    let stream_fn = MapleStreamFn::new(transport.clone());
    let first = stream_fn
        .stream(&alias, context("hi"), StreamOptions::default())
        .result()
        .await;
    assert_eq!(first.model, "auto:powerful");
    assert!(matches!(
        first.content.first(),
        Some(AssistantContent::Thinking(ThinkingContent { .. }))
    ));

    let mut next = context("hi");
    next.messages.push(Message::Assistant(first));
    next.messages.push(Message::User(UserMessage {
        content: vec![Content::text("more")],
        timestamp: 2,
    }));
    stream_fn
        .stream(&alias, next, StreamOptions::default())
        .result()
        .await;
    let requests = transport.requests.lock().unwrap();
    let assistant = requests[1].body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .cloned()
        .unwrap();
    assert_eq!(assistant["reasoning_content"], "plan");
    assert_eq!(assistant["content"], "answer");
}

#[test]
fn the_tool_declarations_ride_the_system_message() {
    // Maple's tools reach the request through Pi's transcript, unchanged.
    let tool = Tool::new("read", "Read a file", json!({"type": "object"}));
    let context = Context::new("You are Maple.", vec![tool], Vec::new());
    let Message::System(SystemMessage { tools_added, .. }) = &context.messages[0] else {
        panic!("a system message");
    };
    assert_eq!(tools_added[0].name, "read");
}

#[test]
fn context_length_texts_are_recognized() {
    for text in [
        "This model's maximum context length is 131072 tokens",
        "Input is too long for requested model",
        "request payload is too large: 20000000 bytes exceeds the limit",
        "prompt tokens exceed the model limit",
    ] {
        assert!(is_context_length_exceeded_message(text), "{text}");
    }
    for text in ["bad request", "rate limit exceeded", "too many requests"] {
        assert!(!is_context_length_exceeded_message(text), "{text}");
    }
}

#[test]
fn reasoning_catalog_shapes_define_levels_and_clamp_the_default() {
    use ThinkingLevel::{High, Low, Max, Medium, Minimal, Off, Xhigh};
    let cases = [
        (
            "glm-5-3",
            json!({"mandatory":true,"supported_efforts":["max","high","low"]}),
            vec![Low, High, Max],
            High,
        ),
        (
            "kimi-k3",
            json!({"mandatory":false,"supported_efforts":["max","high","low"]}),
            vec![Low, High, Max],
            High,
        ),
        (
            "deepseek-v4-1-flash",
            json!({"supported_efforts":["max","xhigh","high","low"]}),
            vec![Off, Low, High, Xhigh, Max],
            High,
        ),
        (
            "gpt-oss-120b",
            json!({"mandatory":true,"supported_efforts":["high","medium","low"]}),
            vec![Low, Medium, High],
            Medium,
        ),
        (
            "gemma4-31b",
            json!({"mandatory":false}),
            vec![Off, Minimal, Low, Medium, High],
            Medium,
        ),
        (
            "untiered-required",
            json!({"mandatory":true}),
            vec![Minimal, Low, Medium, High],
            Medium,
        ),
        ("llama3-3-70b", Value::Null, vec![Off], Off),
    ];
    for (id, reasoning, levels, default) in cases {
        let entry = CatalogEntry {
            reasoning: serde_json::from_value(reasoning).unwrap(),
            ..Default::default()
        };
        let model = maple_model(id, Some(&entry), None);
        assert_eq!(model.thinking_levels(), levels, "{id}");
        assert_eq!(model.clamp_thinking_level(Medium), default, "{id}");
        assert_eq!(model.reasoning, entry.reasoning.is_some());
        assert_eq!(model.compat.supports_reasoning_effort, model.reasoning);
        for level in levels {
            let expected = model
                .reasoning
                .then(|| if level == Off { "none" } else { level.as_str() }.to_string());
            assert_eq!(
                model.provider_thinking_value(level),
                expected,
                "{id}/{level:?}"
            );
        }
    }
}

/// A model starts at the catalog's `default_effort`; without one it can
/// take, at Pi's Medium clamped to the model.
#[test]
fn the_recommended_level_is_the_catalogs_default_effort() {
    use ThinkingLevel::{High, Max, Medium, Off};
    let cases = [
        // Kimi K3.1 Pro, Kimi K3 and GLM 5.3.
        (
            "kimi-k3-1-pro",
            json!({"supported_efforts":["max","high","low"],"default_effort":"max"}),
            Max,
        ),
        // DeepSeek V4.1 Flash.
        (
            "deepseek-v4-1-flash",
            json!({"supported_efforts":["max","xhigh","high","low"],"default_effort":"high"}),
            High,
        ),
        // Off is a default like any other.
        (
            "deepseek-v4-1-flash",
            json!({"supported_efforts":["high","low"],"default_effort":"none"}),
            Off,
        ),
        // A model without tiers takes any effort's name.
        (
            "gemma4-31b",
            json!({"mandatory":false,"default_effort":"high"}),
            High,
        ),
        // No default, or one the model does not accept: Medium, clamped.
        (
            "glm-5-3",
            json!({"mandatory":true,"supported_efforts":["max","high","low"]}),
            High,
        ),
        (
            "glm-5-3",
            json!({"mandatory":true,"supported_efforts":["max","high","low"],"default_effort":"none"}),
            High,
        ),
        ("gemma4-31b", json!({"mandatory":false}), Medium),
        ("llama3-3-70b", Value::Null, Off),
    ];
    for (id, reasoning, recommended) in cases {
        let entry = CatalogEntry {
            reasoning: serde_json::from_value(reasoning).unwrap(),
            ..Default::default()
        };
        let model = maple_model(id, Some(&entry), None);
        assert_eq!(
            recommended_thinking_level(&model, Some(&entry)),
            recommended,
            "{id}: {:?}",
            entry.reasoning
        );
    }
    let model = maple_model("glm-5-3", None, None);
    assert_eq!(recommended_thinking_level(&model, None), Off);
}

#[test]
fn aliases_keep_their_reasoning_overrides_and_the_target_restrictions() {
    let catalog = serde_json::from_value(json!({
        "object":"list", "data":[
            {"id":"target", "reasoning":{"mandatory":true,"supported_efforts":["high","low"]}},
            {"id":"kimi-k3", "reasoning":{"supported_efforts":["max","high","low"]}}
        ], "aliases":[
            {"id":"auto:inherit","target_model":"target"},
            {"id":"auto:override","target_model":"target","reasoning":{"supported_efforts":["medium"]}},
            {"id":"auto:kimi","target_model":"kimi-k3"}
        ]
    })).unwrap();
    for (id, levels) in [
        (
            "auto:inherit",
            vec![ThinkingLevel::Low, ThinkingLevel::High],
        ),
        (
            "auto:override",
            vec![ThinkingLevel::Off, ThinkingLevel::Medium],
        ),
        (
            "auto:kimi",
            vec![ThinkingLevel::Low, ThinkingLevel::High, ThinkingLevel::Max],
        ),
    ] {
        let entry = catalog_entry(&catalog, id).unwrap();
        assert_eq!(
            maple_model(id, Some(&entry), None).thinking_levels(),
            levels
        );
    }
}

/// A surface that holds the catalog shows a model's levels, and a level it
/// knows clamped to them, as the runtime derives them.
#[test]
fn the_catalog_alone_gives_a_models_thinking_state() {
    use crate::agent::AgentThinkingState;
    use ThinkingLevel::{High, Low, Max, Medium, Off};
    let catalog = serde_json::from_value(json!({
        "object":"list", "data":[
            {"id":"glm-5-3", "reasoning":{"mandatory":true,"supported_efforts":["max","high","low"],"default_effort":"max"}},
            {"id":"plain"}
        ], "aliases":[{"id":"auto:glm","target_model":"glm-5-3"}]
    }))
    .unwrap();
    let state = |model, level| catalog_thinking_state(&catalog, model, level);
    assert_eq!(
        state("glm-5-3", None),
        Some(AgentThinkingState {
            levels: vec![Low, High, Max],
            current: Max,
            recommended: Some(Max),
        })
    );
    assert_eq!(state("glm-5-3", Some(Low)).unwrap().current, Low);
    assert_eq!(
        state("glm-5-3", Some(Medium)).unwrap().current,
        High,
        "a level the model lacks is clamped as the runtime clamps it"
    );
    assert_eq!(
        state("auto:glm", None).unwrap().levels,
        vec![Low, High, Max]
    );
    assert_eq!(
        state("plain", Some(High)),
        Some(AgentThinkingState {
            levels: vec![Off],
            current: Off,
            recommended: Some(Off),
        })
    );
    assert_eq!(state("unlisted", None), None);
}

#[tokio::test]
async fn thinking_choices_reach_the_wire_and_side_calls_omit_them() {
    let entry = CatalogEntry {
        reasoning: Some(maple_sdk::ModelReasoning {
            supported_efforts: Some(vec!["low".into(), "high".into(), "max".into()]),
            ..Default::default()
        }),
        ..Default::default()
    };
    let model = maple_model("reasoning-model", Some(&entry), None);
    for level in model.thinking_levels() {
        let transport = FakeTransport::new(vec![sse(200, TEXT_STREAM.to_vec())]);
        let mut stream = MapleStreamFn::new(transport.clone()).stream(
            &model,
            context("Hello"),
            StreamOptions {
                reasoning: Some(level),
                ..Default::default()
            },
        );
        while stream.next().await.is_some() {}
        assert_eq!(
            transport.requests.lock().unwrap()[0].body["reasoning_effort"],
            model.provider_thinking_value(level).unwrap()
        );
    }
    let transport = FakeTransport::new(vec![sse(200, TEXT_STREAM.to_vec())]);
    respond(
        transport.clone(),
        &maple_model("reasoning-model", None, None),
    )
    .await;
    assert!(
        transport.requests.lock().unwrap()[0]
            .body
            .get("reasoning_effort")
            .is_none()
    );
}

struct BlockingTransport {
    in_flight: std::sync::atomic::AtomicUsize,
    max_in_flight: std::sync::atomic::AtomicUsize,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl BlockingTransport {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            in_flight: std::sync::atomic::AtomicUsize::new(0),
            max_in_flight: std::sync::atomic::AtomicUsize::new(0),
            started: tokio::sync::Notify::new(),
            release: tokio::sync::Notify::new(),
        })
    }

    fn current(&self) -> usize {
        self.in_flight.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn peak(&self) -> usize {
        self.max_in_flight.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[async_trait]
impl MapleInferenceTransport for BlockingTransport {
    async fn send_inference_request(
        self: Arc<Self>,
        _request: InferenceRequest,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<InferenceResponse> {
        let now = self
            .in_flight
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        self.max_in_flight
            .fetch_max(now, std::sync::atomic::Ordering::SeqCst);
        self.started.notify_waiters();
        tokio::select! {
            _ = self.release.notified() => {}
            _ = cancel_token.cancelled() => {}
        }
        self.in_flight
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        let body: OpenSecretResponseBody = Box::pin(futures_util::stream::once(async {
            Ok::<_, maple_sdk::Error>(Bytes::from_static(SYSTEM_ONE_REPLY.as_bytes()))
        }));
        Ok(http::Response::builder().status(200).body(body).unwrap())
    }
}

#[tokio::test]
async fn maple_transport_does_not_throttle_concurrent_requests_without_429() {
    let blocking = BlockingTransport::new();
    let http = Arc::new(MapleTransport::new(blocking.clone()));

    // Start 4 concurrent chat completions; all 4 proceed concurrently.
    let mut completions = Vec::new();
    for _ in 0..4 {
        let http = Arc::clone(&http);
        completions.push(tokio::spawn(async move {
            let mut response = http
                .post(
                    HttpRequest {
                        url: CHAT_COMPLETIONS_PATH.to_string(),
                        headers: Vec::new(),
                        body: b"{}".to_vec(),
                    },
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            while response.body.next().await.is_some() {}
        }));
    }
    while blocking.current() < 4 {
        blocking.started.notified().await;
    }
    assert_eq!(blocking.peak(), 4);
    blocking.release.notify_waiters();
    for task in completions {
        blocking.release.notify_waiters();
        task.await.unwrap();
    }

    // Start 2 concurrent System One requests; both proceed concurrently.
    let blocking_so = BlockingTransport::new();
    let http_so = Arc::new(MapleTransport::new(blocking_so.clone()));
    let mut classifiers = Vec::new();
    for _ in 0..2 {
        let http = Arc::clone(&http_so);
        classifiers.push(tokio::spawn(async move {
            let mut response = http
                .post(
                    HttpRequest {
                        url: SYSTEM_ONE_PATH.to_string(),
                        headers: Vec::new(),
                        body: b"{}".to_vec(),
                    },
                    CancellationToken::new(),
                )
                .await
                .unwrap();
            while response.body.next().await.is_some() {}
        }));
    }
    while blocking_so.current() < 2 {
        blocking_so.started.notified().await;
    }
    assert_eq!(blocking_so.peak(), 2);
    blocking_so.release.notify_waiters();
    for task in classifiers {
        blocking_so.release.notify_waiters();
        task.await.unwrap();
    }
}

#[tokio::test]
async fn rate_limit_on_one_request_cools_down_sibling_requests() {
    let transport = FakeTransport::new(vec![
        json_reply(
            429,
            vec![
                (ERROR_CODE_HEADER, "rate_limit_exceeded"),
                ("retry-after-ms", "80"),
            ],
            r#"{"error":{"message":"slow down"}}"#,
        ),
        json_reply(200, Vec::new(), SYSTEM_ONE_REPLY),
    ]);
    let http = MapleTransport::new(transport.clone());

    let first = http
        .post(
            HttpRequest {
                url: CHAT_COMPLETIONS_PATH.to_string(),
                headers: Vec::new(),
                body: b"{\"model\":\"kimi-k3\"}".to_vec(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(first.status, 429);

    let before = Instant::now();
    let second = http
        .post(
            HttpRequest {
                url: SYSTEM_ONE_PATH.to_string(),
                headers: Vec::new(),
                body: b"{\"model\":\"decision-small\"}".to_vec(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(second.status, 200);
    assert!(
        before.elapsed() >= Duration::from_millis(60),
        "sibling request did not wait for shared cooldown: {:?}",
        before.elapsed()
    );
}

#[tokio::test]
async fn inference_capacity_429_does_not_block_system_one_or_other_models() {
    let transport = FakeTransport::new(vec![
        json_reply(
            429,
            vec![
                (ERROR_CODE_HEADER, INFERENCE_CAPACITY_ERROR_CODE),
                ("retry-after-ms", "120"),
            ],
            r#"{"error":{"code":"inference_capacity","message":"busy"}}"#,
        ),
        json_reply(200, Vec::new(), SYSTEM_ONE_REPLY),
        json_reply(200, Vec::new(), SYSTEM_ONE_REPLY),
        json_reply(200, Vec::new(), SYSTEM_ONE_REPLY),
    ]);
    let http = MapleTransport::new(transport.clone());

    let first = http
        .post(
            HttpRequest {
                url: CHAT_COMPLETIONS_PATH.to_string(),
                headers: Vec::new(),
                body: br#"{"model":"kimi-k3"}"#.to_vec(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(first.status, 429);

    // System One and other models proceed immediately without waiting.
    let before = Instant::now();
    let classifier = http
        .post(
            HttpRequest {
                url: SYSTEM_ONE_PATH.to_string(),
                headers: Vec::new(),
                body: br#"{"model":"decision-small"}"#.to_vec(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(classifier.status, 200);
    let other_model = http
        .post(
            HttpRequest {
                url: CHAT_COMPLETIONS_PATH.to_string(),
                headers: Vec::new(),
                body: br#"{"model":"glm-5-3-flash"}"#.to_vec(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(other_model.status, 200);
    assert!(
        before.elapsed() < Duration::from_millis(80),
        "inference_capacity on kimi-k3 blocked sibling traffic: {:?}",
        before.elapsed()
    );

    // Retrying the same capacity-limited model honors its Retry-After.
    let same_model = http
        .post(
            HttpRequest {
                url: CHAT_COMPLETIONS_PATH.to_string(),
                headers: Vec::new(),
                body: br#"{"model":"kimi-k3"}"#.to_vec(),
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
    assert_eq!(same_model.status, 200);
    assert!(
        before.elapsed() >= Duration::from_millis(100),
        "same model did not wait for inference_capacity cooldown: {:?}",
        before.elapsed()
    );
}

#[test]
fn parse_rate_limit_delay_handles_floats_integers_and_http_date() {
    let ms_float = parse_rate_limit_delay(&[("retry-after-ms".into(), "125.5".into())]).unwrap();
    assert_eq!(ms_float, Duration::from_micros(125_500));

    let secs_float = parse_rate_limit_delay(&[("retry-after".into(), "1.5".into())]).unwrap();
    assert_eq!(secs_float, Duration::from_millis(1_500));

    let secs_int = parse_rate_limit_delay(&[("retry-after".into(), "60".into())]).unwrap();
    assert_eq!(secs_int, Duration::from_secs(60));

    let future = (chrono::Utc::now() + chrono::Duration::seconds(30))
        .format("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let from_date = parse_rate_limit_delay(&[("retry-after".into(), future)]).unwrap();
    assert!(
        from_date >= Duration::from_secs(20) && from_date <= Duration::from_secs(31),
        "unexpected http-date delay: {from_date:?}"
    );
    // Pre-1601 dates must clamp to zero without panicking on Windows FILETIME bounds.
    assert_eq!(
        parse_rate_limit_delay(&[("retry-after".into(), "Sat, 01 Jan 1600 00:00:00 GMT".into())]),
        Some(Duration::ZERO)
    );
    assert_eq!(
        error_presentation(INFERENCE_CAPACITY_MESSAGE),
        Some("rate-limit")
    );

    assert_eq!(
        parse_rate_limit_delay(&[("retry-after".into(), "-5".into())]),
        None
    );
    assert_eq!(
        parse_rate_limit_delay(&[("retry-after".into(), "NaN".into())]),
        None
    );
}

#[tokio::test]
async fn system_one_attempt_timeout_does_not_fire_during_reactive_cooldown() {
    let transport = FakeTransport::new(vec![
        json_reply(
            429,
            vec![
                (ERROR_CODE_HEADER, "rate_limit_exceeded"),
                ("retry-after-ms", "120"),
            ],
            r#"{"error":{"message":"slow down"}}"#,
        ),
        json_reply(200, Vec::new(), SYSTEM_ONE_REPLY),
    ]);
    let model = maple_model("kimi-k3", None, None);
    let registry = maple_model_registry(transport.clone(), [model.clone()]);

    // Trigger a 120 ms account cooldown via a chat completion 429.
    let stream_result = registry
        .stream_fn()
        .stream(&model, context("hi"), StreamOptions::default())
        .result()
        .await;
    assert_eq!(stream_result.stop_reason, pi_ai::StopReason::Error);

    // Now classify with an 80 ms per-attempt timeout (shorter than the 120 ms
    // cooldown). Because MapleSystemOne waits out the cooldown before entering
    // SystemOne's attempt timeout, the request succeeds instead of timing out.
    let classifier = registry
        .find_classifier(MAPLE_PROVIDER, "decision-small")
        .unwrap();
    let before = Instant::now();
    let result = registry
        .classify(
            &classifier,
            urgent_ticket(),
            ClassifierOptions {
                timeout_ms: Some(80),
                max_retries: Some(0),
                ..ClassifierOptions::default()
            },
        )
        .await;
    assert_eq!(
        result.stop_reason,
        ClassifierStopReason::Stop,
        "classifier failed: {:?}",
        result.error_message
    );
    assert!(
        before.elapsed() >= Duration::from_millis(100),
        "classifier did not wait for reactive cooldown: {:?}",
        before.elapsed()
    );
}

#[tokio::test]
async fn inference_capacity_429_on_primary_classifier_falls_back_to_glm() {
    let allow_reply = r#"{"id":"so_2","model":"glm-5-3-flash","answers":{"reversible":{"type":"noul","noul":0.99,"temperature":1.0,"option_mass":0.99},"contained":{"type":"noul","noul":0.99,"temperature":1.0,"option_mass":0.99},"hazard":{"type":"choice","choice":"none","confidence":0.95,"probabilities":{"none":0.95,"other_destructive":0.05},"temperature":1.0,"option_mass":0.99},"effect":{"type":"choice","choice":"observe","confidence":0.95,"probabilities":{"observe":0.95,"destructive":0.05},"temperature":1.0,"option_mass":0.99}},"usage":{"input_tokens":120,"output_tokens":1,"cached_tokens":0,"requests":1}}"#;
    let transport = FakeTransport::new(vec![
        json_reply(
            429,
            vec![
                (ERROR_CODE_HEADER, INFERENCE_CAPACITY_ERROR_CODE),
                ("retry-after-ms", "5000"),
            ],
            r#"{"error":{"code":"inference_capacity","message":"busy"}}"#,
        ),
        json_reply(200, Vec::new(), allow_reply),
    ]);
    let registry = maple_model_registry(transport.clone(), []);
    let context = crate::agent::permissions::classifier_context(
        "read",
        None,
        &json!({"path": "README.md"}),
        "/work",
    )
    .unwrap();
    let before = Instant::now();
    let verdict = crate::agent::permissions::classify(
        &registry,
        crate::agent::AgentPermissionMode::Auto,
        &context,
        false,
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(verdict, Some(crate::agent::permissions::Verdict::Allow));
    // Fell straight back to glm-5-3-flash without waiting on decision-small's 5s capacity cooldown.
    assert!(
        before.elapsed() < Duration::from_secs(2),
        "fallback stalled on decision-small's capacity cooldown: {:?}",
        before.elapsed()
    );
    let models_sent: Vec<String> = transport
        .requests
        .lock()
        .unwrap()
        .iter()
        .filter_map(|req| {
            req.body
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    assert_eq!(models_sent, vec!["decision-small", SYSTEM_ONE_MODEL_ID]);
}

#[test]
fn request_model_skips_other_fields_and_trims() {
    assert_eq!(
        request_model(
            br#"{"messages":[{"role":"user","content":"huge"}],"model":" kimi-k3 ","stream":true}"#
        ),
        Some("kimi-k3".to_string())
    );
    assert_eq!(request_model(br#"{"model":"   "}"#), None);
    assert_eq!(request_model(br#"{"messages":[]}"#), None);
    assert_eq!(request_model(b"not-json"), None);
}

#[tokio::test]
async fn rate_limit_cooldown_waits_through_extended_deadline() {
    let cooldown = Arc::new(RateLimitCooldown::with_default(Duration::from_millis(40)));
    cooldown.note_rate_limit(
        Some("kimi-k3"),
        &[
            (ERROR_CODE_HEADER.into(), "rate_limit_exceeded".into()),
            ("retry-after-ms".into(), "60".into()),
        ],
        b"{}",
    );
    let extender = Arc::clone(&cooldown);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        extender.note_rate_limit(
            Some("kimi-k3"),
            &[
                (ERROR_CODE_HEADER.into(), "rate_limit_exceeded".into()),
                ("retry-after-ms".into(), "90".into()),
            ],
            b"{}",
        );
    });
    let before = Instant::now();
    cooldown
        .wait(Some("kimi-k3"), &CancellationToken::new())
        .await
        .unwrap();
    assert!(
        before.elapsed() >= Duration::from_millis(110),
        "waiter did not honor extended deadline: {:?}",
        before.elapsed()
    );
}
