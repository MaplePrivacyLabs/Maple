use crate::aws_credentials::AwsCredentialManager;
use aws_sdk_sqs::{
    config::{retry::RetryConfig, timeout::TimeoutConfig, Credentials, Region},
    error::{ProvideErrorMetadata, SdkError},
    operation::send_message::SendMessageError,
    Client as SqsClient,
};
use bigdecimal::BigDecimal;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{OnceCell, RwLock, Semaphore};
use tracing::{debug, error, info, warn};
use uuid::Uuid;

const DEFAULT_REGION: &str = "us-east-2";
const INITIAL_INTERVAL_MS: u64 = 100;
const MAX_INTERVAL_MS: u64 = 10_000; // 10 seconds
const MAX_ELAPSED_TIME_SECS: u64 = 120; // 2 minutes
const CREDENTIAL_CACHE_MAX_AGE: Duration = Duration::from_secs(20 * 60); // 20 minutes (background refreshes every 15m)
const FORCE_REFRESH_MIN_INTERVAL: Duration = Duration::from_secs(5);
const SQS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SQS_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);
const SQS_OPERATION_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PENDING_SQS_EVENTS: usize = 4_096;
const MAX_IN_FLIGHT_SQS_SENDS: usize = 32;

#[derive(Clone)]
pub struct SqsEventPublisher {
    queue_url: String,
    aws_credential_manager: Arc<RwLock<Option<AwsCredentialManager>>>,
    region: String,
    client: Arc<OnceCell<SqsClient>>,
    pending_permits: Arc<Semaphore>,
    in_flight_permits: Arc<Semaphore>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageEvent {
    pub event_id: Uuid,
    pub user_id: Uuid,
    pub input_tokens: i32,
    pub output_tokens: i32,
    pub estimated_cost: BigDecimal,
    pub chat_time: DateTime<Utc>,
    #[serde(default)]
    pub is_api_request: bool,
    #[serde(default)]
    pub provider_name: String,
    #[serde(default)]
    pub model_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<i32>,
    /// Self-reported application attribution; independent of auth and funding pool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_app: Option<crate::client_app::ClientApp>,
    /// Non-secret OpenSecret API key `public_id` for API-key requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_id: Option<Uuid>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_sdk_sqs::{
        config::{retry::RetryConfig, Region},
        error::SdkError,
        operation::send_message::{SendMessageError, SendMessageOutput},
    };
    use axum::{http::header, routing::post, Router};
    use serde_json::json;
    use std::str::FromStr;

    async fn send_message_with_nested_response(
        depth: usize,
    ) -> Result<SendMessageOutput, SdkError<SendMessageError>> {
        // Build raw JSON so serde_json's depth limit does not preempt the AWS parser.
        let response_body = format!(
            r#"{{"UnknownField":{}0{},"MessageId":"test-message","MD5OfMessageBody":"5d41402abc4b2a76b9719d911017c592"}}"#,
            "[".repeat(depth),
            "]".repeat(depth),
        );
        let app = Router::new().route(
            "/",
            post(move || {
                let response_body = response_body.clone();
                async move {
                    (
                        [(header::CONTENT_TYPE, "application/x-amz-json-1.0")],
                        response_body,
                    )
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake SQS server");
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        // Construct the service config directly: no environment, credentials chain, or IMDS.
        let config = aws_sdk_sqs::Config::builder()
            .behavior_version_latest()
            .region(Region::new(DEFAULT_REGION))
            .credentials_provider(Credentials::new(
                "test-key",
                "test-secret",
                None,
                None,
                "test",
            ))
            .endpoint_url(&endpoint)
            .retry_config(RetryConfig::disabled())
            .build();
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            SqsClient::from_conf(config)
                .send_message()
                .queue_url(format!("{endpoint}/test-queue"))
                .message_body("hello")
                .send(),
        )
        .await;
        server.abort();
        let _ = server.await;
        result.expect("SQS response parsing must finish within five seconds")
    }

    #[tokio::test]
    async fn sqs_send_message_accepts_normal_nested_response_fields() {
        let response = send_message_with_nested_response(8)
            .await
            .expect("ordinary unknown response fields must remain compatible");

        assert_eq!(response.message_id(), Some("test-message"));
        assert_eq!(
            response.md5_of_message_body(),
            Some("5d41402abc4b2a76b9719d911017c592")
        );
    }

    #[tokio::test]
    async fn sqs_send_message_rejects_excessively_nested_response_fields() {
        // Exceed the patched parser's 512-level limit without a stack-overflow payload.
        let error = send_message_with_nested_response(600)
            .await
            .expect_err("the SDK must reject response fields beyond its nesting limit");

        assert!(
            error
                .raw_response()
                .is_some_and(|response| response.status().is_success()),
            "the error must come from parsing a successful fake SQS response: {error:?}"
        );
    }

    #[test]
    fn usage_event_omits_missing_cached_input_tokens() {
        let event = UsageEvent {
            event_id: Uuid::parse_str("8c6c975a-1f33-439d-98f1-7dd26d4d3e89").unwrap(),
            user_id: Uuid::parse_str("6142db59-fc0c-413d-8792-579fc1457fe2").unwrap(),
            input_tokens: 100,
            output_tokens: 20,
            estimated_cost: BigDecimal::from_str("0.001").unwrap(),
            chat_time: Utc::now(),
            is_api_request: false,
            provider_name: "continuum".to_string(),
            model_name: "kimi-k2-6".to_string(),
            cached_input_tokens: None,
            client_app: None,
            api_key_id: None,
        };

        let serialized = serde_json::to_value(event).unwrap();

        assert!(serialized.get("cached_input_tokens").is_none());
        assert!(serialized.get("client_app").is_none());
        assert!(serialized.get("api_key_id").is_none());
    }

    #[test]
    fn usage_event_serializes_cached_input_tokens_when_present() {
        let key_id = Uuid::parse_str("0b9d6c3e-5f0a-4d43-9a39-2f7c41d1c0aa").unwrap();
        let event = UsageEvent {
            event_id: Uuid::parse_str("8c6c975a-1f33-439d-98f1-7dd26d4d3e89").unwrap(),
            user_id: Uuid::parse_str("6142db59-fc0c-413d-8792-579fc1457fe2").unwrap(),
            input_tokens: 100,
            output_tokens: 20,
            estimated_cost: BigDecimal::from_str("0.001").unwrap(),
            chat_time: Utc::now(),
            is_api_request: true,
            provider_name: "continuum".to_string(),
            model_name: "kimi-k2-6".to_string(),
            cached_input_tokens: Some(42),
            client_app: Some(crate::client_app::ClientApp::Chat),
            api_key_id: Some(key_id),
        };

        let serialized = serde_json::to_value(event).unwrap();

        assert_eq!(serialized.get("cached_input_tokens"), Some(&json!(42)));
        assert_eq!(serialized.get("client_app"), Some(&json!("chat")));
        assert_eq!(
            serialized.get("api_key_id"),
            Some(&json!(key_id.to_string()))
        );
    }

    #[test]
    fn usage_event_deserializes_missing_cached_input_tokens_as_none() {
        let event: UsageEvent = serde_json::from_value(json!({
            "event_id": "8c6c975a-1f33-439d-98f1-7dd26d4d3e89",
            "user_id": "6142db59-fc0c-413d-8792-579fc1457fe2",
            "input_tokens": 100,
            "output_tokens": 20,
            "estimated_cost": "0.001",
            "chat_time": Utc::now(),
            "is_api_request": false,
            "provider_name": "continuum",
            "model_name": "kimi-k2-6"
        }))
        .unwrap();

        assert_eq!(event.cached_input_tokens, None);
        assert_eq!(event.client_app, None);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SqsError {
    #[error("AWS SDK error: {0}")]
    AwsSdk(String),
    #[error("Serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    #[error("No credentials available")]
    NoCredentials,
    #[error("SQS publish queue is full")]
    QueueFull,
}

fn sqs_timeout_config() -> TimeoutConfig {
    TimeoutConfig::builder()
        .connect_timeout(SQS_CONNECT_TIMEOUT)
        .operation_attempt_timeout(SQS_ATTEMPT_TIMEOUT)
        .operation_timeout(SQS_OPERATION_TIMEOUT)
        .build()
}

fn is_credential_error(err: &SdkError<SendMessageError>) -> bool {
    match err {
        SdkError::ServiceError(ctx) => {
            let code = ctx.err().code().unwrap_or_default();
            matches!(
                code,
                "ExpiredToken"
                    | "ExpiredTokenException"
                    | "InvalidClientTokenId"
                    | "SignatureDoesNotMatch"
                    | "UnrecognizedClientException"
                    | "IncompleteSignature"
                    | "AuthFailure"
                    | "InvalidSecurity"
            ) || ctx.raw().status().as_u16() == 403
        }
        _ => false,
    }
}

impl SqsEventPublisher {
    pub async fn new(
        queue_url: String,
        region: Option<String>,
        aws_credential_manager: Arc<RwLock<Option<AwsCredentialManager>>>,
    ) -> Self {
        let region = region.unwrap_or_else(|| DEFAULT_REGION.to_string());
        Self {
            queue_url,
            aws_credential_manager,
            region,
            client: Arc::new(OnceCell::new()),
            pending_permits: Arc::new(Semaphore::new(MAX_PENDING_SQS_EVENTS)),
            in_flight_permits: Arc::new(Semaphore::new(MAX_IN_FLIGHT_SQS_SENDS)),
        }
    }

    async fn get_or_create_client(&self) -> Result<SqsClient, SqsError> {
        let client = self
            .client
            .get_or_init(|| async {
                info!("Creating SQS client with explicit timeouts");
                let timeout_config = sqs_timeout_config();
                let has_enclave_manager = self.aws_credential_manager.read().await.is_some();

                if has_enclave_manager {
                    // Build the reusable HTTP/TLS SQS client directly without probing
                    // IMDS/env; fresh enclave credentials are supplied per attempt via
                    // `config_override` so no lock is held across vsock I/O (M-18).
                    let config = aws_sdk_sqs::Config::builder()
                        .behavior_version_latest()
                        .region(Region::new(self.region.clone()))
                        .timeout_config(timeout_config)
                        .retry_config(RetryConfig::disabled())
                        .build();
                    SqsClient::from_conf(config)
                } else {
                    debug!("Using default AWS credential chain for SQS client");
                    let config = aws_config::defaults(aws_config::BehaviorVersion::latest())
                        .region(Region::new(self.region.clone()))
                        .timeout_config(timeout_config)
                        .retry_config(RetryConfig::disabled())
                        .load()
                        .await;
                    SqsClient::new(&config)
                }
            })
            .await;

        Ok(client.clone())
    }

    async fn resolve_enclave_credentials(&self) -> Result<Option<Credentials>, SqsError> {
        let maybe_manager = self.aws_credential_manager.read().await.clone();
        let Some(manager) = maybe_manager else {
            return Ok(None);
        };
        let creds = match manager
            .get_or_refresh_credentials(CREDENTIAL_CACHE_MAX_AGE)
            .await
        {
            Ok(creds) => creds,
            Err(err) => match manager.get_credentials().await {
                Some(cached) => {
                    warn!(
                        error_category = err.category(),
                        "Proactive AWS credential refresh failed; falling back to cached enclave credentials"
                    );
                    cached
                }
                None => return Err(SqsError::NoCredentials),
            },
        };
        Ok(Some(Credentials::new(
            creds.access_key_id,
            creds.secret_access_key,
            Some(creds.token),
            None,
            "enclave-vsock",
        )))
    }

    async fn latest_cached_enclave_credentials(&self) -> Option<Credentials> {
        let maybe_manager = self.aws_credential_manager.read().await.clone();
        let manager = maybe_manager?;
        let creds = manager.get_credentials().await?;
        Some(Credentials::new(
            creds.access_key_id,
            creds.secret_access_key,
            Some(creds.token),
            None,
            "enclave-vsock",
        ))
    }

    async fn invalidate_credentials_on_auth_error(&self) {
        let maybe_manager = self.aws_credential_manager.read().await.clone();
        if let Some(manager) = maybe_manager {
            warn!("SQS rejected request with auth/credential error; triggering credential refresh");
            if let Err(err) = manager
                .force_refresh_credentials(FORCE_REFRESH_MIN_INTERVAL)
                .await
            {
                warn!(
                    error_category = err.category(),
                    "Forced AWS credential refresh after SQS auth error failed"
                );
            }
        }
    }

    pub async fn publish_event(&self, event: UsageEvent) -> Result<(), SqsError> {
        self.publish_event_with_budget(event, Duration::from_secs(MAX_ELAPSED_TIME_SECS))
            .await
    }

    async fn publish_event_with_budget(
        &self,
        event: UsageEvent,
        max_elapsed: Duration,
    ) -> Result<(), SqsError> {
        let event_id = event.event_id;
        let user_id = event.user_id;

        // Bound total queued/retrying publish tasks so an extended SQS outage
        // cannot grow enclave memory unboundedly (M-18).
        let _pending_permit = self
            .pending_permits
            .clone()
            .try_acquire_owned()
            .map_err(|_| {
                error!(
                    event_id = %event_id,
                    queue_capacity = MAX_PENDING_SQS_EVENTS,
                    "Dropping SQS usage event: pending publish queue full"
                );
                SqsError::QueueFull
            })?;

        info!("Publishing event {} for user {}", event_id, user_id);

        let message_body = serde_json::to_string(&event)?;
        let started_at = Instant::now();
        let deadline = tokio::time::Instant::now() + max_elapsed;
        let mut current_interval_ms = INITIAL_INTERVAL_MS;

        // Enforce one absolute end-to-end deadline across client init,
        // credential resolution, send-permit wait, send, forced refresh, and
        // backoff so pending permits can never outlive `max_elapsed` (M-18).
        let publish_loop = async {
            loop {
                let attempt: Result<(), (SqsError, bool, bool)> = async {
                    let client = self
                        .get_or_create_client()
                        .await
                        .map_err(|e| (e, true, false))?;

                    // Resolve/refresh credentials outside `in_flight_permits` so
                    // vsock refreshes never occupy active SQS network slots.
                    let initial_creds = self
                        .resolve_enclave_credentials()
                        .await
                        .map_err(|e| (e, true, false))?;

                    // Acquire an in-flight network permit only during the actual
                    // send attempt, releasing it before forced refresh / backoff.
                    let _send_permit = self
                        .in_flight_permits
                        .clone()
                        .acquire_owned()
                        .await
                        .map_err(|_| {
                            (
                                SqsError::AwsSdk("SQS send semaphore closed".to_string()),
                                false,
                                false,
                            )
                        })?;

                    // Re-read the latest cached credential snapshot after send-slot
                    // admission so queued tasks pick up any concurrent refresh.
                    let dynamic_creds = match initial_creds {
                        Some(fallback) => Some(
                            self.latest_cached_enclave_credentials()
                                .await
                                .unwrap_or(fallback),
                        ),
                        None => None,
                    };

                    let req = client
                        .send_message()
                        .queue_url(&self.queue_url)
                        .message_body(&message_body);

                    let send_result = if let Some(creds) = dynamic_creds {
                        req.customize()
                            .config_override(
                                aws_sdk_sqs::Config::builder().credentials_provider(creds),
                            )
                            .send()
                            .await
                    } else {
                        req.send().await
                    };

                    send_result.map(|_| ()).map_err(|e| {
                        let auth_err = is_credential_error(&e);
                        (SqsError::AwsSdk(e.to_string()), true, auth_err)
                    })
                }
                .await;

                match attempt {
                    Ok(()) => break Ok(()),
                    Err((err, false, _)) => break Err(err),
                    Err((err, true, auth_err)) => {
                        if auth_err {
                            self.invalidate_credentials_on_auth_error().await;
                        }
                        // Apply +/-50% uniform jitter matching ExponentialBackoff::default(),
                        // and reject any wait that would exceed the total retry budget.
                        let rand_bits = u64::from_le_bytes(crate::encrypt::generate_random::<8>());
                        let unit = (rand_bits as f64) / (u64::MAX as f64);
                        let Some(delay) = next_retry_delay(
                            started_at.elapsed(),
                            max_elapsed,
                            current_interval_ms,
                            unit,
                        ) else {
                            break Err(err);
                        };
                        tokio::time::sleep(delay).await;
                        if started_at.elapsed() >= max_elapsed {
                            break Err(err);
                        }
                        current_interval_ms =
                            current_interval_ms.saturating_mul(2).min(MAX_INTERVAL_MS);
                    }
                }
            }
        };

        let result = tokio::time::timeout_at(deadline, publish_loop)
            .await
            .unwrap_or_else(|_| Err(SqsError::AwsSdk("Retry budget exhausted".to_string())));

        match result {
            Ok(_) => {
                info!(
                    "Successfully published event {} for user {} to SQS",
                    event_id, user_id
                );
                Ok(())
            }
            Err(e) => {
                error!(
                    "Failed to publish event {} for user {} after retries: {}",
                    event_id, user_id, e
                );
                Err(SqsError::AwsSdk(
                    "Failed to publish after retries".to_string(),
                ))
            }
        }
    }
}

fn next_retry_delay(
    elapsed: Duration,
    max_elapsed: Duration,
    current_interval_ms: u64,
    jitter_unit: f64,
) -> Option<Duration> {
    if elapsed >= max_elapsed {
        return None;
    }
    let jitter_factor = 0.5 + jitter_unit.clamp(0.0, 1.0);
    let delay_ms = ((current_interval_ms as f64) * jitter_factor).round() as u64;
    let delay = Duration::from_millis(delay_ms);
    if elapsed.saturating_add(delay) > max_elapsed {
        return None;
    }
    Some(delay)
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    use axum::{
        http::{header, StatusCode},
        routing::post,
        Router,
    };
    use std::str::FromStr;

    fn sample_event() -> UsageEvent {
        UsageEvent {
            event_id: Uuid::new_v4(),
            user_id: Uuid::new_v4(),
            input_tokens: 10,
            output_tokens: 5,
            estimated_cost: BigDecimal::from_str("0.0001").unwrap(),
            chat_time: Utc::now(),
            is_api_request: false,
            provider_name: "maple".to_string(),
            model_name: "deepseek-v4-1-flash-1214".to_string(),
            cached_input_tokens: None,
            client_app: None,
            api_key_id: None,
        }
    }

    #[test]
    fn retry_delay_respects_jitter_and_total_budget() {
        let budget = Duration::from_secs(MAX_ELAPSED_TIME_SECS);
        // Jitter bounds: 0.5x to 1.5x of interval.
        assert_eq!(
            next_retry_delay(Duration::ZERO, budget, 1_000, 0.0),
            Some(Duration::from_millis(500))
        );
        assert_eq!(
            next_retry_delay(Duration::ZERO, budget, 1_000, 1.0),
            Some(Duration::from_millis(1_500))
        );
        // A wait that fits inside the 120s budget is allowed.
        assert_eq!(
            next_retry_delay(Duration::from_secs(115), budget, 4_000, 0.5),
            Some(Duration::from_secs(4))
        );
        // A wait that would cross the 120s budget (e.g. 119s + 10s = 129s) is rejected.
        assert_eq!(
            next_retry_delay(Duration::from_secs(119), budget, 10_000, 0.5),
            None
        );
        // Already at or past budget always stops immediately.
        assert_eq!(next_retry_delay(budget, budget, 100, 0.0), None);
    }

    #[tokio::test]
    async fn publish_event_rejects_immediately_when_pending_queue_is_full() {
        let publisher = SqsEventPublisher {
            queue_url: "http://127.0.0.1:1/queue".to_string(),
            aws_credential_manager: Arc::new(RwLock::new(None)),
            region: DEFAULT_REGION.to_string(),
            client: Arc::new(OnceCell::new()),
            pending_permits: Arc::new(Semaphore::new(0)),
            in_flight_permits: Arc::new(Semaphore::new(1)),
        };

        let err = publisher
            .publish_event(sample_event())
            .await
            .expect_err("full queue must fail fast");
        assert!(matches!(err, SqsError::QueueFull));
    }

    async fn spawn_fake_sqs(
        status: StatusCode,
        body: &'static str,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let app = Router::new().route(
            "/",
            post(move || async move {
                (
                    status,
                    [(header::CONTENT_TYPE, "application/x-amz-json-1.0")],
                    body,
                )
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake sqs");
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let handle = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (endpoint, handle)
    }

    #[tokio::test]
    async fn is_credential_error_distinguishes_expired_token_from_server_error() {
        let (expired_url, expired_srv) = spawn_fake_sqs(
            StatusCode::BAD_REQUEST,
            r#"{"__type":"com.amazonaws.sqs#ExpiredTokenException","message":"The security token included in the request is expired"}"#,
        )
        .await;
        let (forbidden_url, forbidden_srv) = spawn_fake_sqs(
            StatusCode::FORBIDDEN,
            r#"{"__type":"InvalidClientTokenId","message":"The security token included in the request is invalid"}"#,
        )
        .await;
        let (server_err_url, server_err_srv) = spawn_fake_sqs(
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"__type":"InternalError","message":"transient failure"}"#,
        )
        .await;

        let make_client = |endpoint: &str| {
            let conf = aws_sdk_sqs::Config::builder()
                .behavior_version_latest()
                .region(Region::new(DEFAULT_REGION))
                .credentials_provider(Credentials::new("k", "s", None, None, "test"))
                .endpoint_url(endpoint)
                .timeout_config(sqs_timeout_config())
                .retry_config(RetryConfig::disabled())
                .build();
            SqsClient::from_conf(conf)
        };

        let expired_err = make_client(&expired_url)
            .send_message()
            .queue_url(format!("{expired_url}/q"))
            .message_body("{}")
            .send()
            .await
            .expect_err("expired token should fail");
        assert!(
            is_credential_error(&expired_err),
            "expected credential error for ExpiredTokenException, got: {expired_err:?}"
        );

        let forbidden_err = make_client(&forbidden_url)
            .send_message()
            .queue_url(format!("{forbidden_url}/q"))
            .message_body("{}")
            .send()
            .await
            .expect_err("invalid token should fail");
        assert!(
            is_credential_error(&forbidden_err),
            "expected credential error for InvalidClientTokenId, got: {forbidden_err:?}"
        );

        let server_err = make_client(&server_err_url)
            .send_message()
            .queue_url(format!("{server_err_url}/q"))
            .message_body("{}")
            .send()
            .await
            .expect_err("500 should fail");
        assert!(
            !is_credential_error(&server_err),
            "500 InternalError must not be classified as credential error: {server_err:?}"
        );

        // Verify per-attempt `config_override` signing works on a base client
        // built without static credentials (matching `get_or_create_client`).
        let (ok_url, ok_srv) = spawn_fake_sqs(
            StatusCode::OK,
            r#"{"MessageId":"ok-msg","MD5OfMessageBody":"5d41402abc4b2a76b9719d911017c592"}"#,
        )
        .await;
        let base_client = SqsClient::from_conf(
            aws_sdk_sqs::Config::builder()
                .behavior_version_latest()
                .region(Region::new(DEFAULT_REGION))
                .endpoint_url(&ok_url)
                .timeout_config(sqs_timeout_config())
                .retry_config(RetryConfig::disabled())
                .build(),
        );
        let resp = base_client
            .send_message()
            .queue_url(format!("{ok_url}/q"))
            .message_body("hello")
            .customize()
            .config_override(
                aws_sdk_sqs::Config::builder().credentials_provider(Credentials::new(
                    "dyn-key",
                    "dyn-secret",
                    Some("dyn-token".to_string()),
                    None,
                    "enclave-vsock",
                )),
            )
            .send()
            .await
            .expect("per-attempt config_override credentials must sign and succeed");
        assert_eq!(resp.message_id(), Some("ok-msg"));

        for srv in [expired_srv, forbidden_srv, server_err_srv, ok_srv] {
            srv.abort();
            let _ = srv.await;
        }
    }

    #[tokio::test]
    async fn publish_event_enforces_end_to_end_deadline_and_releases_permits() {
        let manager = AwsCredentialManager::new();
        manager
            .set_credentials(crate::aws_credentials::AwsCredentials {
                access_key_id: "k".to_string(),
                secret_access_key: "s".to_string(),
                token: "t".to_string(),
                region: DEFAULT_REGION.to_string(),
            })
            .await;

        let pending = Arc::new(Semaphore::new(1));
        let in_flight = Arc::new(Semaphore::new(1));
        // Hold the sole in-flight send permit so publish must wait and hit the deadline.
        let _held_send = in_flight.clone().acquire_owned().await.unwrap();

        let (ok_url, ok_srv) = spawn_fake_sqs(
            StatusCode::OK,
            r#"{"MessageId":"ok","MD5OfMessageBody":"5d41402abc4b2a76b9719d911017c592"}"#,
        )
        .await;
        let client_cell = Arc::new(OnceCell::new());
        let _ = client_cell.set(SqsClient::from_conf(
            aws_sdk_sqs::Config::builder()
                .behavior_version_latest()
                .region(Region::new(DEFAULT_REGION))
                .endpoint_url(&ok_url)
                .timeout_config(sqs_timeout_config())
                .retry_config(RetryConfig::disabled())
                .build(),
        ));

        let publisher = SqsEventPublisher {
            queue_url: format!("{ok_url}/q"),
            aws_credential_manager: Arc::new(RwLock::new(Some(manager))),
            region: DEFAULT_REGION.to_string(),
            client: client_cell,
            pending_permits: Arc::clone(&pending),
            in_flight_permits: Arc::clone(&in_flight),
        };

        let start = Instant::now();
        let err = publisher
            .publish_event_with_budget(sample_event(), Duration::from_millis(80))
            .await
            .expect_err("stalled send must respect end-to-end deadline");
        assert!(matches!(err, SqsError::AwsSdk(_)));
        assert!(start.elapsed() < Duration::from_secs(2));
        assert_eq!(
            pending.available_permits(),
            1,
            "pending permit must be released when deadline expires"
        );

        ok_srv.abort();
        let _ = ok_srv.await;
    }

    #[tokio::test]
    async fn publish_event_rotates_signed_credentials_between_attempts_on_same_client() {
        let manager = AwsCredentialManager::new();
        manager
            .set_credentials(crate::aws_credentials::AwsCredentials {
                access_key_id: "key-1".to_string(),
                secret_access_key: "secret-1".to_string(),
                token: "stale-session-token".to_string(),
                region: DEFAULT_REGION.to_string(),
            })
            .await;

        let seen_tokens = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_ref = Arc::clone(&seen_tokens);
        let mgr_for_server = manager.clone();

        let app = Router::new().route(
            "/",
            post(move |headers: axum::http::HeaderMap| {
                let seen_ref = Arc::clone(&seen_ref);
                let mgr_for_server = mgr_for_server.clone();
                async move {
                    let token = headers
                        .get("x-amz-security-token")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    seen_ref.lock().unwrap().push(token.clone());
                    if token == "stale-session-token" {
                        // Simulate fresh credentials becoming available in the
                        // manager before the retry attempt signs its request.
                        mgr_for_server
                            .set_credentials(crate::aws_credentials::AwsCredentials {
                                access_key_id: "key-2".to_string(),
                                secret_access_key: "secret-2".to_string(),
                                token: "fresh-session-token".to_string(),
                                region: DEFAULT_REGION.to_string(),
                            })
                            .await;
                        (
                            StatusCode::BAD_REQUEST,
                            [(header::CONTENT_TYPE, "application/x-amz-json-1.0")],
                            r#"{"__type":"com.amazonaws.sqs#ExpiredTokenException","message":"expired"}"#,
                        )
                    } else {
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "application/x-amz-json-1.0")],
                            r#"{"MessageId":"rotated-ok","MD5OfMessageBody":"5d41402abc4b2a76b9719d911017c592"}"#,
                        )
                    }
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind rotating sqs");
        let url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client_cell = Arc::new(OnceCell::new());
        let _ = client_cell.set(SqsClient::from_conf(
            aws_sdk_sqs::Config::builder()
                .behavior_version_latest()
                .region(Region::new(DEFAULT_REGION))
                .endpoint_url(&url)
                .timeout_config(sqs_timeout_config())
                .retry_config(RetryConfig::disabled())
                .build(),
        ));

        let publisher = SqsEventPublisher {
            queue_url: format!("{url}/q"),
            aws_credential_manager: Arc::new(RwLock::new(Some(manager))),
            region: DEFAULT_REGION.to_string(),
            client: client_cell,
            pending_permits: Arc::new(Semaphore::new(4)),
            in_flight_permits: Arc::new(Semaphore::new(4)),
        };

        publisher
            .publish_event_with_budget(sample_event(), Duration::from_secs(5))
            .await
            .expect("retry after credential rotation must succeed");

        let tokens = seen_tokens.lock().unwrap().clone();
        assert_eq!(
            tokens,
            vec![
                "stale-session-token".to_string(),
                "fresh-session-token".to_string()
            ],
            "reused SqsClient must sign attempt 2 with the rotated credentials"
        );

        server.abort();
        let _ = server.await;
    }

    #[tokio::test]
    async fn resolve_enclave_credentials_falls_back_to_cached_creds_when_proactive_refresh_fails() {
        // Cached credentials past CREDENTIAL_CACHE_MAX_AGE remain usable when
        // proactive vsock refresh fails (e.g., parent outage / failure cooldown).
        let manager = AwsCredentialManager::new();
        manager
            .set_credentials(crate::aws_credentials::AwsCredentials {
                access_key_id: "cached-key".to_string(),
                secret_access_key: "cached-secret".to_string(),
                token: "cached-still-valid-token".to_string(),
                region: DEFAULT_REGION.to_string(),
            })
            .await;
        manager
            .backdate_credentials_for_test(CREDENTIAL_CACHE_MAX_AGE + Duration::from_secs(300))
            .await;
        manager.record_refresh_failure_for_test().await;

        let publisher = SqsEventPublisher::new(
            "http://127.0.0.1:1/q".to_string(),
            Some(DEFAULT_REGION.to_string()),
            Arc::new(RwLock::new(Some(manager))),
        )
        .await;

        let resolved = publisher
            .resolve_enclave_credentials()
            .await
            .expect("proactive refresh failure with cached creds must fall back")
            .expect("enclave mode should return credentials");
        assert_eq!(resolved.access_key_id(), "cached-key");
        assert_eq!(resolved.session_token(), Some("cached-still-valid-token"));

        // When no cached credentials exist at all, refresh failure still returns NoCredentials.
        let empty_manager = AwsCredentialManager::new();
        empty_manager.record_refresh_failure_for_test().await;
        let empty_publisher = SqsEventPublisher::new(
            "http://127.0.0.1:1/q".to_string(),
            Some(DEFAULT_REGION.to_string()),
            Arc::new(RwLock::new(Some(empty_manager))),
        )
        .await;
        let err = empty_publisher
            .resolve_enclave_credentials()
            .await
            .expect_err("empty cache with failed refresh must return NoCredentials");
        assert!(matches!(err, SqsError::NoCredentials));
    }
}
