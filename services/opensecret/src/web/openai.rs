use crate::inference::auto_model::{
    auto_model_candidates, select_auto_model, AutoModelDecision, AutoModelError, AutoModelReason,
    AutoModelRequirements, AutoModelSelectionInput, ExcludedAutoCandidate, ModelAvailability,
    PromptTokenEstimate, AUTO_MODEL_POLICY_VERSION, PAID_QUICK_THINKING_OFF_MODEL_IDS,
};
use crate::inference::health::{ProbeClaimResult, ProbeLease, ShadowObservationMode};
use crate::inference::{
    AttemptFailure, AttemptFailureKind, AttemptOutcome, AttemptStage, AttemptTerminal,
    CompletionEvidence, InferenceAttempt, InferenceExecution, InferenceIntent, InferenceSurface,
    ModelSelectionMode, ReplaySafety, WorkloadClass,
};
use crate::inference_planning::{RoutePlan, RoutePlanningError};
use crate::model_config::{
    model_catalog_response_with_flags, openai_models_response_with_flags, ModelAliasTargets,
    ModelPlan, ReasoningEffort,
};
use crate::models::token_usage::NewTokenUsage;
use crate::models::users::User;
use crate::provider_cache::{
    derive_provider_cache_namespaces, CacheNamespaceRoot, DerivedCacheNamespaces,
};
use crate::provider_client::{
    ProviderClient, ProviderRequest, ProviderRequestError, ProviderResponse, ProviderSendTrace,
    UpstreamProviderError,
};
use crate::provider_registry::{
    ProviderId, RouteSelectionSource, MAPLE_ROUTING_POLICY_VERSION, PROVIDER_REGISTRY,
    SHADOW_ROUTING_POLICY_VERSION,
};
use crate::provider_routing::{
    compare_shadow_route, ProviderRouter, ProviderRoutingError, SelectedProviderRoute,
    ShadowRouteComparison,
};
use crate::proxy_config::{ProxyConfig, ProxyRouter};
use crate::sqs::UsageEvent;
use crate::tokens::count_tokens;
use crate::web::encryption_middleware::{
    decrypt_request, encrypt_response, Decrypted, TransportSession,
};
use crate::web::model_request_policy::{
    apply_model_request_policy, resolve_reasoning_effort, ModelSelection,
    CHAT_REASONING_EFFORT_PARAM,
};
use crate::web::openai_auth::AuthMethod;
use crate::web::responses::context_builder::tool_call_ids_are_kimi_compatible;
use crate::web::responses::{ResponseExecution, ResponseExecutionTaskGuard};
use crate::web::transcription::{self, TranscriptionError, TranscriptionRequest};
use crate::{ApiError, AppState};
use axum::http::{header, HeaderMap, HeaderName, StatusCode};
use axum::{
    body::Body,
    extract::State,
    response::sse::{Event, KeepAlive, Sse},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use bigdecimal::BigDecimal;
use chrono::Utc;
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::str::FromStr;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::timeout;
use tracing::{debug, error, info, warn};
use uuid::Uuid;

#[cfg(test)]
mod maple_tests;
pub(crate) mod request_policy;

pub use request_policy::ChatRequestPolicyError;

// Timeout constants for provider requests
// Response-start timeout for models, embeddings, and streaming chat completions.
const PROVIDER_RESPONSE_START_TIMEOUT_SECS: u64 = 120;
// Non-streaming chat completions do not return headers until generation is
// complete, so long-reasoning responses need a larger response-start budget.
const NON_STREAMING_CHAT_COMPLETION_RESPONSE_START_TIMEOUT_SECS: u64 = 300;
// Providers may buffer a complete tool call before emitting its arguments.
// This is an idle read limit for every provider/model, not a total generation deadline.
const STREAM_CHUNK_TIMEOUT_SECS: u64 = 300;
// Keep the downstream connection active during silent provider reads, including
// buffered tool calls. Only provider data advances the upstream idle timer.
const CHAT_SSE_KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);

fn chat_completion_response_start_timeout(is_streaming: bool) -> Duration {
    Duration::from_secs(if is_streaming {
        PROVIDER_RESPONSE_START_TIMEOUT_SECS
    } else {
        NON_STREAMING_CHAT_COMPLETION_RESPONSE_START_TIMEOUT_SECS
    })
}

const TTS_BILLING_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const TTS_PROVIDER_TIMEOUT: Duration = Duration::from_secs(120);
// Preserve the existing ceiling. Both shipped clients split by word count,
// which does not bound the length of a paragraph without whitespace.
const MAX_TTS_INPUT_CHARS: usize = 100_000;
const MAX_TTS_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_NON_STREAMING_COMPLETION_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_DEFAULT_SSE_FRAME_BYTES: usize = 4 * 1024 * 1024;
const MAX_MODELS_RESPONSE_BYTES: usize = 4 * 1024 * 1024;
const MAX_EMBEDDINGS_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
const MAX_EMBEDDING_INPUT_ITEMS: usize = 2_048;
const MAX_EMBEDDING_TOTAL_INPUT_BYTES: usize = 1024 * 1024;
const MAX_EMBEDDING_TOTAL_TOKENS: usize = 262_144;
const MAX_EMBEDDING_DIMENSIONS: i32 = 8_192;
const MAX_BOUNDED_PROVIDER_RESPONSE_BYTES: usize = 256 * 1024;
/// Byte budget up to which fallback prompt token estimation uses exact BPE
/// tokenization; larger prompts fall back to a fast O(n) byte heuristic so
/// massive prompts never stall streaming setup.
const FALLBACK_EXACT_PROMPT_BYTE_BUDGET: usize = 256 * 1024;
const FALLBACK_IMAGE_TOKEN_ESTIMATE: usize = 256;
const FALLBACK_EXACT_DELTA_BYTE_BUDGET: usize = 4 * 1024;

const PROVIDER_MANAGED_CACHE_SALT_FIELD: &str = "cache_salt";
const PROVIDER_MANAGED_USER_CACHE_SECRET_FIELD: &str = "user_cache_secret";

/// The provider cache namespace is an explicit input to every completion,
/// derived from the caller's private cache root and verified user. A request
/// without a root is refused, so no completion can fall back to an
/// operator-computable namespace.
#[derive(Clone)]
pub(crate) struct CompletionCachePolicy(DerivedCacheNamespaces);

impl CompletionCachePolicy {
    pub(crate) fn for_request(
        cache_namespace_root: Option<CacheNamespaceRoot>,
        verified_user_id: Uuid,
    ) -> Result<Self, ApiError> {
        let root = cache_namespace_root.ok_or(ApiError::BadRequest)?;
        Ok(Self(derive_provider_cache_namespaces(
            &root,
            verified_user_id,
        )))
    }
}

/// What a completion surface needs to know about its caller before it spends anything.
pub(crate) struct CompletionCaller {
    pub(crate) model_plan: ModelPlan,
    pub(crate) cache_policy: CompletionCachePolicy,
    /// `None` when billing is not configured or did not answer in time.
    pub(crate) billing_access: Option<crate::billing::ChatBillingAccess>,
}

/// The entitlement rules every completion surface shares: paid guests are allowed, free
/// guests are not, and a caller over their usage limit is refused. `surface` only names the
/// endpoint in the log line.
pub(crate) fn completion_entitlement(
    _user_uuid: Uuid,
    is_guest: bool,
    billing_access: Option<crate::billing::ChatBillingAccess>,
    surface: &str,
) -> Result<ModelPlan, ApiError> {
    if let Some(message) =
        billing_access.and_then(crate::billing::ChatBillingAccess::api_key_budget_denial)
    {
        error!("API key spend cap reached");
        return Err(ApiError::ApiKeyBudgetExceeded { message });
    }
    let model_plan = ModelPlan::from_is_paid(
        billing_access.is_some_and(crate::billing::ChatBillingAccess::is_paid),
    );
    if is_guest && !model_plan.is_paid() {
        error!(
            "Guest user without a paid plan attempted to use {}",
            surface
        );
        return Err(ApiError::Unauthorized);
    }
    if billing_access.is_some_and(|access| !access.can_use()) {
        error!("Usage limit reached");
        return Err(ApiError::UsageLimitReached);
    }
    Ok(model_plan)
}

/// Derives the cache policy for the transport session, looks the caller up in billing,
/// and applies `completion_entitlement`. Shared by chat and System One so the rules cannot
/// drift between them.
/// Chat Completions is a paid surface on every client and auth method. A caller whose plan
/// billing cannot confirm gets a retryable 503 rather than an upgrade prompt, and never
/// free access.
fn ensure_chat_completions_access(
    _user_uuid: Uuid,
    billing_access: Option<crate::billing::ChatBillingAccess>,
) -> Result<(), ApiError> {
    match billing_access {
        Some(access) if access.is_paid() => Ok(()),
        Some(_) => {
            error!("Free plan attempted to use Chat Completions");
            Err(ApiError::ModelNotAvailableOnPlan)
        }
        None => {
            error!("Chat Completions plan could not be confirmed by billing");
            Err(ApiError::ServiceUnavailable)
        }
    }
}

pub(crate) async fn authorize_completion_caller(
    state: &AppState,
    user: &User,
    auth_method: AuthMethod,
    cache_namespace_root: Option<CacheNamespaceRoot>,
    surface: &str,
) -> Result<CompletionCaller, ApiError> {
    let cache_policy = CompletionCachePolicy::for_request(cache_namespace_root, user.uuid)?;
    let billing_access = state
        .chat_billing_access(
            user.uuid,
            auth_method.is_api_key(),
            auth_method.api_key_id(),
        )
        .await;
    let model_plan = completion_entitlement(user.uuid, user.is_guest(), billing_access, surface)?;
    Ok(CompletionCaller {
        model_plan,
        cache_policy,
        billing_access,
    })
}

#[derive(Clone, Default)]
struct CompletionRequestLogMetadata {
    body_bytes: usize,
    top_level_keys: usize,
    stream: Option<bool>,
    stream_options_include_usage: Option<bool>,
    max_tokens_present: bool,
    max_tokens_is_null: bool,
    max_tokens: Option<i64>,
    temperature: Option<f64>,
    top_p: Option<f64>,
    tool_choice_kind: Option<&'static str>,
    parallel_tool_calls: Option<bool>,
    tools_count: usize,
    tools_json_bytes: usize,
    include_reasoning: Option<bool>,
    chat_template_enable_thinking: Option<bool>,
    /// The caller's `reasoning_effort`, reduced to the known enum (or
    /// `invalid`) so the log never carries free text.
    reasoning_effort: Option<&'static str>,
    messages_json_bytes: usize,
    messages: MessageLogMetadata,
}

impl std::fmt::Debug for CompletionRequestLogMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompletionRequestLogMetadata")
            .field("body_bytes", &self.body_bytes)
            .field("top_level_keys", &self.top_level_keys)
            .field("stream", &self.stream)
            .field(
                "stream_options_include_usage",
                &self.stream_options_include_usage,
            )
            .field("max_tokens_present", &self.max_tokens_present)
            .field("max_tokens_is_null", &self.max_tokens_is_null)
            .field("max_tokens", &self.max_tokens)
            .field("temperature", &self.temperature)
            .field("top_p", &self.top_p)
            .field("tool_choice_kind", &self.tool_choice_kind)
            .field("parallel_tool_calls", &self.parallel_tool_calls)
            .field("tools_count", &self.tools_count)
            .field("tools_json_bytes", &self.tools_json_bytes)
            .field("include_reasoning", &self.include_reasoning)
            .field("reasoning_effort", &self.reasoning_effort)
            .field(
                "chat_template_enable_thinking",
                &self.chat_template_enable_thinking,
            )
            .field("messages_json_bytes", &self.messages_json_bytes)
            .field("messages", &self.messages)
            .finish()
    }
}

#[derive(Debug, Clone, Default)]
struct MessageLogMetadata {
    total: usize,
    role_system: usize,
    role_user: usize,
    role_assistant: usize,
    role_tool: usize,
    role_other: usize,
    missing_role: usize,
    content_string: usize,
    content_array: usize,
    content_null: usize,
    content_missing: usize,
    content_other: usize,
    empty_string_content: usize,
    text_parts: usize,
    image_parts: usize,
    image_data_url_parts: usize,
    image_remote_url_parts: usize,
    image_other_url_parts: usize,
    file_parts: usize,
    unknown_parts: usize,
    assistant_tool_call_messages: usize,
    assistant_tool_calls: usize,
    tool_call_args_total_bytes: usize,
    tool_call_args_max_bytes: usize,
    tool_calls_missing_id: usize,
    tool_calls_duplicate_id: usize,
    tool_calls_missing_function: usize,
    tool_calls_missing_arguments: usize,
    tool_messages_missing_tool_call_id: usize,
    tool_messages_matched_tool_call_id: usize,
    tool_messages_unmatched_tool_call_id: usize,
    total_message_json_bytes: usize,
    max_message_json_bytes: usize,
    total_content_json_bytes: usize,
    max_content_json_bytes: usize,
}

impl CompletionRequestLogMetadata {
    fn from_body(body: &Value, body_bytes: usize) -> Self {
        let tools = body.get("tools");
        let messages = body.get("messages");

        Self {
            body_bytes,
            top_level_keys: body.as_object().map(|obj| obj.len()).unwrap_or_default(),
            stream: body.get("stream").and_then(Value::as_bool),
            stream_options_include_usage: body
                .get("stream_options")
                .and_then(|opts| opts.get("include_usage"))
                .and_then(Value::as_bool),
            max_tokens_present: body.get("max_tokens").is_some(),
            max_tokens_is_null: body.get("max_tokens").is_some_and(Value::is_null),
            max_tokens: body.get("max_tokens").and_then(Value::as_i64),
            temperature: body.get("temperature").and_then(Value::as_f64),
            top_p: body.get("top_p").and_then(Value::as_f64),
            tool_choice_kind: body.get("tool_choice").map(value_kind),
            parallel_tool_calls: body.get("parallel_tool_calls").and_then(Value::as_bool),
            tools_count: tools
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or_default(),
            tools_json_bytes: tools.map(json_value_len).unwrap_or_default(),
            include_reasoning: body.get("include_reasoning").and_then(Value::as_bool),
            chat_template_enable_thinking: body
                .get("chat_template_kwargs")
                .and_then(|kwargs| kwargs.get("enable_thinking"))
                .and_then(Value::as_bool),
            reasoning_effort: body
                .get(CHAT_REASONING_EFFORT_PARAM)
                .filter(|value| !value.is_null())
                .map(|value| {
                    value
                        .as_str()
                        .and_then(ReasoningEffort::parse)
                        .map_or("invalid", ReasoningEffort::as_str)
                }),
            messages_json_bytes: messages.map(json_value_len).unwrap_or_default(),
            messages: MessageLogMetadata::from_messages(messages.and_then(Value::as_array)),
        }
    }
}

impl MessageLogMetadata {
    fn from_messages(messages: Option<&Vec<Value>>) -> Self {
        let mut metadata = Self::default();
        let mut tool_call_ids = HashSet::new();
        let mut tool_message_ids = Vec::new();

        let Some(messages) = messages else {
            return metadata;
        };

        metadata.total = messages.len();

        for message in messages {
            let message_json_bytes = json_value_len(message);
            metadata.total_message_json_bytes += message_json_bytes;
            metadata.max_message_json_bytes =
                metadata.max_message_json_bytes.max(message_json_bytes);

            match message.get("role").and_then(Value::as_str) {
                Some("system") => metadata.role_system += 1,
                Some("user") => metadata.role_user += 1,
                Some("assistant") => metadata.role_assistant += 1,
                Some("tool") => metadata.role_tool += 1,
                Some(_) => metadata.role_other += 1,
                None => metadata.missing_role += 1,
            }

            metadata.record_content(message.get("content"));
            metadata.record_assistant_tool_calls(message.get("tool_calls"), &mut tool_call_ids);

            if message.get("role").and_then(Value::as_str) == Some("tool") {
                if let Some(tool_call_id) = message.get("tool_call_id").and_then(Value::as_str) {
                    tool_message_ids.push(tool_call_id);
                } else {
                    metadata.tool_messages_missing_tool_call_id += 1;
                }
            }
        }

        for tool_message_id in tool_message_ids {
            if tool_call_ids.contains(tool_message_id) {
                metadata.tool_messages_matched_tool_call_id += 1;
            } else {
                metadata.tool_messages_unmatched_tool_call_id += 1;
            }
        }

        metadata
    }

    fn record_content(&mut self, content: Option<&Value>) {
        let Some(content) = content else {
            self.content_missing += 1;
            return;
        };

        let content_json_bytes = json_value_len(content);
        self.total_content_json_bytes += content_json_bytes;
        self.max_content_json_bytes = self.max_content_json_bytes.max(content_json_bytes);

        match content {
            Value::Null => self.content_null += 1,
            Value::String(text) => {
                self.content_string += 1;
                if text.is_empty() {
                    self.empty_string_content += 1;
                }
            }
            Value::Array(parts) => {
                self.content_array += 1;
                for part in parts {
                    self.record_content_part(part);
                }
            }
            _ => self.content_other += 1,
        }
    }

    fn record_content_part(&mut self, part: &Value) {
        match part.get("type").and_then(Value::as_str) {
            Some("text") | Some("input_text") => self.text_parts += 1,
            _ if is_image_part(part) => {
                self.image_parts += 1;
                match image_part_url(part) {
                    Some(url) if url.starts_with("data:") => self.image_data_url_parts += 1,
                    Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                        self.image_remote_url_parts += 1;
                    }
                    Some(_) => self.image_other_url_parts += 1,
                    None => self.image_other_url_parts += 1,
                }
            }
            Some("file") | Some("input_file") => self.file_parts += 1,
            _ => self.unknown_parts += 1,
        }
    }

    fn record_assistant_tool_calls<'a>(
        &mut self,
        tool_calls: Option<&'a Value>,
        tool_call_ids: &mut HashSet<&'a str>,
    ) {
        let Some(tool_calls) = tool_calls.and_then(Value::as_array) else {
            return;
        };

        if !tool_calls.is_empty() {
            self.assistant_tool_call_messages += 1;
        }

        for tool_call in tool_calls {
            self.assistant_tool_calls += 1;

            match tool_call.get("id").and_then(Value::as_str) {
                Some(id) => {
                    if !tool_call_ids.insert(id) {
                        self.tool_calls_duplicate_id += 1;
                    }
                }
                None => self.tool_calls_missing_id += 1,
            }

            let Some(function) = tool_call.get("function") else {
                self.tool_calls_missing_function += 1;
                self.tool_calls_missing_arguments += 1;
                continue;
            };

            match function.get("arguments") {
                Some(Value::String(arguments)) => {
                    let argument_bytes = arguments.len();
                    self.tool_call_args_total_bytes += argument_bytes;
                    self.tool_call_args_max_bytes =
                        self.tool_call_args_max_bytes.max(argument_bytes);
                }
                Some(arguments) => {
                    let argument_bytes = json_value_len(arguments);
                    self.tool_call_args_total_bytes += argument_bytes;
                    self.tool_call_args_max_bytes =
                        self.tool_call_args_max_bytes.max(argument_bytes);
                }
                None => self.tool_calls_missing_arguments += 1,
            }
        }
    }
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

pub(crate) fn json_value_len(value: &Value) -> usize {
    // Count encoded bytes without allocating another copy of messages or images.
    #[derive(Default)]
    struct Size(usize);

    impl std::io::Write for Size {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut size = Size::default();
    serde_json::to_writer(&mut size, value).map_or(0, |_| size.0)
}

fn image_part_url(part: &Value) -> Option<&str> {
    part.get("image_url")
        .and_then(|image| {
            image
                .get("url")
                .and_then(Value::as_str)
                .or_else(|| image.as_str())
        })
        .or_else(|| part.get("image").and_then(Value::as_str))
}

const VOXTRAL_TTS_MODEL: &str = "voxtral-tts";
const DEFAULT_VOXTRAL_TTS_VOICE: &str = "neutral_female";

// Re-serialize only these fields. In particular, provider-specific conditioning,
// reference audio, generation controls and streaming overrides are not app inputs.
#[derive(Clone, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct TTSRequest {
    input: String,
    #[serde(default = "default_tts_model")]
    model: String,
    #[serde(default = "default_tts_voice")]
    voice: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    speed: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<String>,
}

fn default_tts_model() -> String {
    VOXTRAL_TTS_MODEL.into()
}

fn default_tts_voice() -> String {
    DEFAULT_VOXTRAL_TTS_VOICE.into()
}

impl TTSRequest {
    fn validate(&self) -> Result<(), ApiError> {
        if self.input.chars().nth(MAX_TTS_INPUT_CHARS).is_some() {
            return Err(ApiError::PayloadTooLarge);
        }
        // A short preset identifier, never a URI, data URL or reference sample.
        if self.input.trim().is_empty()
            || self.model != VOXTRAL_TTS_MODEL
            || self.voice.is_empty()
            || self.voice.len() > 64
            || !self
                .voice
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || self.speed.is_some_and(|s| !(0.5..=2.0).contains(&s))
            || !matches!(
                self.response_format.as_deref(),
                None | Some("wav" | "mp3" | "opus" | "aac" | "flac" | "pcm")
            )
        {
            return Err(ApiError::BadRequest);
        }
        Ok(())
    }
}

/// Request structure for embeddings endpoints
#[derive(Debug, Clone, serde::Deserialize, serde::Serialize)]
struct EmbeddingRequest {
    input: serde_json::Value, // string or array of strings
    #[serde(default = "default_embedding_model")]
    model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    dimensions: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<String>,
}

/// Embedding models this endpoint forwards to the provider. Tinfoil retires
/// Nomic on 2026-12-15; both are served until then so callers can re-embed.
const EMBEDDING_MODELS: [&str; 2] = ["qwen-embed-text", "nomic-embed-text"];

/// A request without a model keeps getting Nomic while it is served: vectors
/// from different models cannot be compared, so the default must not change
/// under a caller's stored index.
const DEFAULT_EMBEDDING_MODEL: &str = "nomic-embed-text";

fn default_embedding_model() -> String {
    DEFAULT_EMBEDDING_MODEL.to_string()
}

/// Rejects anything the endpoint does not serve before billing or the provider is
/// contacted. Bounds input count/size, dimensions, and encoding format (M-14).
fn validate_embedding_request(request: &EmbeddingRequest) -> Result<(), ApiError> {
    if !EMBEDDING_MODELS.contains(&request.model.as_str()) {
        error!("Unsupported embeddings model requested");
        return Err(ApiError::BadRequest);
    }
    if let Some(dimensions) = request.dimensions {
        if !(1..=MAX_EMBEDDING_DIMENSIONS).contains(&dimensions) {
            error!("Invalid embeddings dimensions requested");
            return Err(ApiError::BadRequest);
        }
    }
    if let Some(ref encoding_format) = request.encoding_format {
        if !matches!(encoding_format.as_str(), "float" | "base64") {
            error!("Unsupported embeddings encoding_format requested");
            return Err(ApiError::BadRequest);
        }
    }
    match &request.input {
        Value::String(s) => {
            if s.trim().is_empty() {
                error!("Input is empty or invalid");
                return Err(ApiError::BadRequest);
            }
            if s.len() > MAX_EMBEDDING_TOTAL_INPUT_BYTES {
                return Err(ApiError::PayloadTooLarge);
            }
        }
        Value::Array(arr) => {
            if arr.is_empty() {
                error!("Input is empty or invalid");
                return Err(ApiError::BadRequest);
            }
            // Preserve the full OpenAI Embeddings input contract (string[],
            // number[] token IDs, and number[][] batches of token IDs) while
            // bounding item count and total input size against enclave OOM.
            if arr[0].is_string() {
                if arr.len() > MAX_EMBEDDING_INPUT_ITEMS {
                    return Err(ApiError::PayloadTooLarge);
                }
                let mut total_bytes = 0usize;
                for item in arr {
                    let Some(s) = item.as_str() else {
                        error!("Embeddings input array mixes incompatible element types");
                        return Err(ApiError::BadRequest);
                    };
                    total_bytes = total_bytes.saturating_add(s.len());
                    if total_bytes > MAX_EMBEDDING_TOTAL_INPUT_BYTES {
                        return Err(ApiError::PayloadTooLarge);
                    }
                }
            } else if arr[0].is_u64() {
                if arr.len() > MAX_EMBEDDING_TOTAL_TOKENS {
                    return Err(ApiError::PayloadTooLarge);
                }
                if !arr.iter().all(Value::is_u64) {
                    error!("Embeddings token array contains invalid element");
                    return Err(ApiError::BadRequest);
                }
            } else if arr[0].is_array() {
                if arr.len() > MAX_EMBEDDING_INPUT_ITEMS {
                    return Err(ApiError::PayloadTooLarge);
                }
                let mut total_tokens = 0usize;
                for item in arr {
                    let Some(tokens) = item.as_array() else {
                        error!("Embeddings nested token array contains non-array element");
                        return Err(ApiError::BadRequest);
                    };
                    if tokens.is_empty() || !tokens.iter().all(Value::is_u64) {
                        error!("Embeddings nested token array contains invalid element");
                        return Err(ApiError::BadRequest);
                    }
                    total_tokens = total_tokens.saturating_add(tokens.len());
                    if total_tokens > MAX_EMBEDDING_TOTAL_TOKENS {
                        return Err(ApiError::PayloadTooLarge);
                    }
                }
            } else {
                error!("Embeddings input array contains unsupported element type");
                return Err(ApiError::BadRequest);
            }
        }
        _ => {
            error!("Input is empty or invalid");
            return Err(ApiError::BadRequest);
        }
    }
    Ok(())
}

/// Embeddings are a metered paid surface for every caller and auth method: a paid plan
/// with usage remaining in the pool the call is billed to. A caller whose plan billing
/// cannot confirm gets a retryable 503, never free access.
fn ensure_embeddings_access(
    user_uuid: Uuid,
    is_guest: bool,
    billing_access: Option<crate::billing::ChatBillingAccess>,
) -> Result<(), ApiError> {
    let Some(access) = billing_access else {
        error!("Embeddings plan could not be confirmed by billing");
        return Err(ApiError::ServiceUnavailable);
    };
    completion_entitlement(user_uuid, is_guest, Some(access), "embeddings")?;
    if !access.is_paid() {
        error!("Free plan attempted to use embeddings");
        return Err(ApiError::ModelNotAvailableOnPlan);
    }
    Ok(())
}

// ============================================================================
// Centralized Billing Architecture - New Types
// ============================================================================

/// Context needed for billing/usage tracking
#[derive(Debug, Clone)]
pub struct BillingContext {
    pub auth_method: AuthMethod,
    pub model_name: String,
    pub client_app: Option<crate::client_app::ClientApp>,
}

/// Application policy carried with an internal completion request.
///
/// Keeping these values together makes it difficult for nested inference paths
/// to forget the transport-specific cache boundary while retaining the shared
/// completion implementation used by Chat and Responses.
pub(crate) struct CompletionExecutionContext<'a> {
    billing: BillingContext,
    routing: InferenceRoutingContext,
    cache: &'a CompletionCachePolicy,
    dp_conversation_id: Option<Uuid>,
    response_execution: Option<ResponseExecution>,
    response_execution_guard: Option<ResponseExecutionTaskGuard>,
}

impl<'a> CompletionExecutionContext<'a> {
    pub(crate) const fn new(
        billing: BillingContext,
        routing: InferenceRoutingContext,
        cache: &'a CompletionCachePolicy,
    ) -> Self {
        Self {
            billing,
            routing,
            cache,
            dp_conversation_id: None,
            response_execution: None,
            response_execution_guard: None,
        }
    }

    pub(crate) fn for_pinned(
        billing: BillingContext,
        pinned: &PinnedCompletionRequest,
        cache: &'a CompletionCachePolicy,
    ) -> Self {
        Self::new(
            billing,
            InferenceRoutingContext::new(pinned.intent.model_plan),
            cache,
        )
    }

    pub(crate) const fn with_dp_conversation_id(mut self, conversation_id: Option<Uuid>) -> Self {
        self.dp_conversation_id = conversation_id;
        self
    }

    fn with_response_execution(
        mut self,
        response_execution: ResponseExecution,
    ) -> Result<Self, ApiError> {
        let response_execution_guard = response_execution.begin_task().map_err(|_| {
            debug!("Response execution was cancelled before a provider turn could start");
            ApiError::ServiceUnavailable
        })?;
        self.response_execution = Some(response_execution);
        self.response_execution_guard = Some(response_execution_guard);
        Ok(self)
    }
}

impl BillingContext {
    pub fn new(
        auth_method: AuthMethod,
        model_name: String,
        client_app: Option<crate::client_app::ClientApp>,
    ) -> Self {
        Self {
            auth_method,
            model_name,
            client_app,
        }
    }
}

/// Immutable request plan policy captured at an authenticated inference entrypoint.
/// Internal child requests may use a different entitlement plan. Authenticated
/// account identity is checked separately when preparing the completion.
#[derive(Debug, Clone, Copy)]
pub(crate) struct InferenceRoutingContext {
    model_plan: ModelPlan,
}

impl InferenceRoutingContext {
    pub(crate) const fn new(model_plan: ModelPlan) -> Self {
        Self { model_plan }
    }

    pub(crate) const fn with_model_plan(self, model_plan: ModelPlan) -> Self {
        Self { model_plan }
    }

    pub(crate) const fn model_plan(self) -> ModelPlan {
        self.model_plan
    }
}

/// Usage statistics extracted from a completion
#[derive(Debug, Clone)]
pub struct CompletionUsage {
    pub prompt_tokens: i32,
    pub completion_tokens: i32,
    pub cached_prompt_tokens: Option<i32>,
}

#[derive(Debug, Default)]
struct CompletionUsageObservation {
    prompt_tokens: Option<i32>,
    completion_tokens: Option<i32>,
    cached_prompt_tokens: Option<i32>,
}

impl CompletionUsageObservation {
    fn is_empty(&self) -> bool {
        self.prompt_tokens.is_none()
            && self.completion_tokens.is_none()
            && self.cached_prompt_tokens.is_none()
    }
}

/// Maximum distinct choice indices tracked per streaming request (matches
/// `MAX_CHAT_COMPLETION_CHOICES = 8` with headroom for upstream index quirks).
const MAX_TRACKED_STREAM_CHOICES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StreamUsageFinalization {
    ProviderDone,
    EndOfStream,
    ProviderError,
    TransportError,
    Timeout,
    ConsumerDropped,
    ExplicitCancellation,
    InvalidData,
}

impl StreamUsageFinalization {
    fn is_provider_done(self) -> bool {
        self == Self::ProviderDone
    }

    fn is_consumer_termination(self) -> bool {
        matches!(self, Self::ConsumerDropped | Self::ExplicitCancellation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublicStreamUsageMode {
    /// Caller omitted `stream_options.include_usage` (or set it to `false`)
    /// and did not request `continuous_usage_stats`: strip usage from every
    /// choice chunk and suppress synthetic `choices: []` usage-only frames.
    SuppressAll,
    /// Caller opted into `include_usage: true` (standard OpenAI contract):
    /// strip usage from all non-empty choice chunks (including `finish_reason`)
    /// and forward the single `choices: []` aggregate usage frame.
    FinalAggregateOnly,
    /// Caller explicitly opted into `continuous_usage_stats: true`: preserve
    /// upstream intermediate and final usage fields untouched.
    Continuous,
}

impl PublicStreamUsageMode {
    fn from_request_body(body: &serde_json::Map<String, Value>) -> Self {
        let Some(opts) = body.get("stream_options").and_then(Value::as_object) else {
            return Self::SuppressAll;
        };
        if opts
            .get("continuous_usage_stats")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Self::Continuous;
        }
        if opts
            .get("include_usage")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Self::FinalAggregateOnly;
        }
        Self::SuppressAll
    }
}

#[derive(Debug, Default)]
struct PendingChoiceText {
    content: String,
    reasoning: String,
    refusal: String,
    tool_names: String,
    tool_arguments: String,
    flushed_tokens: i32,
}

impl PendingChoiceText {
    fn push_field(buf: &mut String, flushed: &mut i32, text: &str) -> bool {
        if text.is_empty() {
            return false;
        }
        if buf.len().saturating_add(text.len()) <= FALLBACK_EXACT_DELTA_BYTE_BUDGET {
            buf.push_str(text);
        } else {
            if !buf.is_empty() {
                *flushed = flushed.saturating_add(estimate_bounded_text_tokens(buf));
                buf.clear();
            }
            if text.len() <= FALLBACK_EXACT_DELTA_BYTE_BUDGET {
                buf.push_str(text);
            } else {
                *flushed = flushed.saturating_add(estimate_bounded_text_tokens(text));
            }
        }
        true
    }

    fn observe_choice_delta(&mut self, choice: &Value) -> bool {
        let Some(delta) = choice.get("delta").and_then(Value::as_object) else {
            return false;
        };
        let mut saw_text = false;
        if let Some(content) = delta.get("content").and_then(Value::as_str) {
            saw_text |= Self::push_field(&mut self.content, &mut self.flushed_tokens, content);
        }
        // Prefer `reasoning` over legacy `reasoning_content` so providers that
        // emit both fields in the same frame are never double-counted.
        if let Some(reasoning) = delta
            .get("reasoning")
            .and_then(Value::as_str)
            .or_else(|| delta.get("reasoning_content").and_then(Value::as_str))
        {
            saw_text |= Self::push_field(&mut self.reasoning, &mut self.flushed_tokens, reasoning);
        }
        if let Some(refusal) = delta.get("refusal").and_then(Value::as_str) {
            saw_text |= Self::push_field(&mut self.refusal, &mut self.flushed_tokens, refusal);
        }
        if let Some(tool_calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in tool_calls {
                if let Some(function) = call.get("function").and_then(Value::as_object) {
                    if let Some(name) = function.get("name").and_then(Value::as_str) {
                        if !self.tool_names.is_empty() && !name.is_empty() {
                            Self::push_field(&mut self.tool_names, &mut self.flushed_tokens, " ");
                        }
                        saw_text |=
                            Self::push_field(&mut self.tool_names, &mut self.flushed_tokens, name);
                    }
                    if let Some(arguments) = function.get("arguments").and_then(Value::as_str) {
                        saw_text |= Self::push_field(
                            &mut self.tool_arguments,
                            &mut self.flushed_tokens,
                            arguments,
                        );
                    }
                }
            }
        }
        saw_text
    }

    fn clear(&mut self) {
        self.content.clear();
        self.reasoning.clear();
        self.refusal.clear();
        self.tool_names.clear();
        self.tool_arguments.clear();
        self.flushed_tokens = 0;
    }

    fn estimate_tokens(&self) -> i32 {
        self.flushed_tokens
            .saturating_add(estimate_bounded_text_tokens(&self.content))
            .saturating_add(estimate_bounded_text_tokens(&self.reasoning))
            .saturating_add(estimate_bounded_text_tokens(&self.refusal))
            .saturating_add(estimate_bounded_text_tokens(&self.tool_names))
            .saturating_add(estimate_bounded_text_tokens(&self.tool_arguments))
    }
}

#[derive(Debug, Default)]
struct ChoiceStreamState {
    reported_completion_tokens: i32,
    pending: PendingChoiceText,
}

#[derive(Debug, Default)]
struct StreamUsageAccumulator {
    prompt_tokens: i32,
    cached_prompt_tokens: Option<i32>,
    /// Authoritative aggregate completion count from a `choices: []` (or
    /// multi-choice aggregate) usage frame.
    aggregate_completion_tokens: Option<i32>,
    /// True only when a non-zero authoritative aggregate frame arrived after
    /// all observed content deltas (cleared whenever a later delta arrives).
    aggregate_covers_all_deltas: bool,
    /// Per-choice completion accounting so vLLM's per-choice continuous usage
    /// frames (`choices: [{index: i, ...}]`) sum cleanly across `n > 1` choices
    /// on early disconnect instead of taking a single scalar max.
    choices: BTreeMap<usize, ChoiceStreamState>,
    saw_any_usage_frame: bool,
    saw_terminal_signal: bool,
    finalized: bool,
    fallback_prompt_tokens: i32,
    observed_stream_chunks: usize,
}

impl StreamUsageAccumulator {
    fn with_fallback_prompt_tokens(fallback_prompt_tokens: i32) -> Self {
        Self {
            fallback_prompt_tokens: fallback_prompt_tokens.max(0),
            ..Self::default()
        }
    }

    fn observe(&mut self, json: &Value) {
        self.saw_terminal_signal |= has_terminal_stream_signal(json);
        let non_empty_choices = json
            .get("choices")
            .and_then(Value::as_array)
            .filter(|choices| !choices.is_empty());

        if let Some(choice_arr) = non_empty_choices {
            self.observed_stream_chunks = self.observed_stream_chunks.saturating_add(1);
            for (pos, choice) in choice_arr.iter().enumerate() {
                let choice_index = choice
                    .get("index")
                    .and_then(Value::as_u64)
                    .and_then(|idx| usize::try_from(idx).ok())
                    .unwrap_or(pos);
                let bucket = if choice_index < MAX_TRACKED_STREAM_CHOICES {
                    choice_index
                } else {
                    MAX_TRACKED_STREAM_CHOICES - 1
                };
                let state = self.choices.entry(bucket).or_default();
                if state.pending.observe_choice_delta(choice) {
                    self.aggregate_covers_all_deltas = false;
                }
            }
        }

        let Some(observed) = extract_usage_observation(json) else {
            return;
        };
        if observed.is_empty() {
            return;
        }
        self.saw_any_usage_frame = true;

        if let Some(pt) = observed.prompt_tokens {
            if pt < self.prompt_tokens {
                warn!(
                    "Streaming usage prompt_tokens regressed: previous_prompt_tokens={}, observed_prompt_tokens={}; preserving the highest cumulative total",
                    self.prompt_tokens, pt
                );
            } else {
                self.prompt_tokens = pt;
            }
        }
        if let Some(cached) = observed.cached_prompt_tokens {
            // A later explicit cached_prompt_tokens report (including explicit 0)
            // is authoritative over earlier provisional values.
            self.cached_prompt_tokens = Some(cached);
        }

        let Some(ct) = observed.completion_tokens else {
            return;
        };

        if let Some([single_choice]) = non_empty_choices.map(Vec::as_slice) {
            // Single-choice frame: vLLM v0.35 continuous usage reports
            // `previous_num_tokens[i]` for this choice only.
            let choice_index = single_choice
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|idx| usize::try_from(idx).ok())
                .unwrap_or(0);
            let bucket = if choice_index < MAX_TRACKED_STREAM_CHOICES {
                choice_index
            } else {
                MAX_TRACKED_STREAM_CHOICES - 1
            };
            let state = self.choices.entry(bucket).or_default();
            if ct < state.reported_completion_tokens {
                warn!(
                    "Streaming usage completion_tokens regressed for choice {}: previous={}, observed={}; preserving highest cumulative total and unreported delta",
                    bucket, state.reported_completion_tokens, ct
                );
            } else if ct > state.reported_completion_tokens {
                state.reported_completion_tokens = ct;
                state.pending.clear();
            }
            // Note: when `ct == state.reported_completion_tokens` (including
            // `ct == 0` with non-empty delta text or stale repeated totals),
            // preserve `state.pending` so unreported deltas are not erased.
        } else {
            // Authoritative aggregate usage frame (`choices: []`, missing
            // `choices`, or multi-choice aggregate chunk).
            if self
                .aggregate_completion_tokens
                .is_some_and(|prev| ct < prev)
            {
                warn!(
                    "Streaming aggregate completion_tokens regressed: previous={:?}, observed={}; preserving highest cumulative total",
                    self.aggregate_completion_tokens, ct
                );
                return;
            }
            let reported_sum: i32 = self.choices.values().fold(0i32, |acc, c| {
                acc.saturating_add(c.reported_completion_tokens)
            });
            self.aggregate_completion_tokens = Some(
                self.aggregate_completion_tokens
                    .map_or(ct, |prev| prev.max(ct)),
            );
            if ct > 0 && ct >= reported_sum {
                for state in self.choices.values_mut() {
                    state.pending.clear();
                }
                self.aggregate_covers_all_deltas = true;
            }
        }
    }

    fn take_final_usage(
        &mut self,
        finalization: StreamUsageFinalization,
    ) -> Option<CompletionUsage> {
        let can_finalize = match finalization {
            StreamUsageFinalization::ProviderDone | StreamUsageFinalization::ConsumerDropped => {
                true
            }
            // Explicit Responses cancellation before any provider frame or usage
            // arrives yields no charge (consistent both at worker entry and
            // in-loop before the first chunk); once streaming begins, bill
            // consumed prompt + generated output.
            StreamUsageFinalization::ExplicitCancellation => {
                self.observed_stream_chunks > 0 || self.saw_any_usage_frame
            }
            _ => self.saw_terminal_signal,
        };
        if self.finalized || !can_finalize {
            return None;
        }

        self.finalized = true;
        let provisional_completion: i32 = self.choices.values().fold(0i32, |acc, choice| {
            acc.saturating_add(
                choice
                    .reported_completion_tokens
                    .saturating_add(choice.pending.estimate_tokens()),
            )
        });
        let completion_tokens = if self.aggregate_covers_all_deltas {
            self.aggregate_completion_tokens.unwrap_or(0)
        } else {
            self.aggregate_completion_tokens
                .unwrap_or(0)
                .max(provisional_completion)
        };
        let allow_prompt_fallback = matches!(
            finalization,
            StreamUsageFinalization::ConsumerDropped
                | StreamUsageFinalization::ExplicitCancellation
        ) || (finalization.is_provider_done()
            && (self.observed_stream_chunks > 0 || self.saw_any_usage_frame));
        let prompt_tokens = if self.prompt_tokens > 0 {
            self.prompt_tokens
        } else if allow_prompt_fallback {
            self.fallback_prompt_tokens
        } else {
            0
        };
        let cached_prompt_tokens = self
            .cached_prompt_tokens
            .map(|cached| cached.min(prompt_tokens));
        (prompt_tokens > 0 || completion_tokens > 0).then_some(CompletionUsage {
            prompt_tokens,
            completion_tokens,
            cached_prompt_tokens,
        })
    }
}

fn estimate_bounded_text_tokens(text: &str) -> i32 {
    if text.is_empty() {
        return 0;
    }
    let tokens = if text.len() <= FALLBACK_EXACT_DELTA_BYTE_BUDGET {
        count_tokens(text).max(1)
    } else {
        (text.len() / 4).max(1)
    };
    tokens.min(i32::MAX as usize) as i32
}

fn is_usage_only_stream_frame(json: &Value) -> bool {
    let has_empty_or_missing_choices = match json.get("choices") {
        None => true,
        Some(Value::Array(choices)) => choices.is_empty(),
        Some(_) => false,
    };
    has_empty_or_missing_choices && json.get("usage").is_some_and(|usage| !usage.is_null())
}

/// Filters upstream SSE usage framing to preserve the caller's original
/// `stream_options` contract after internal billing has observed `json`.
/// Returns `false` if this synthetic usage-only frame should be dropped from
/// the public SSE stream.
fn filter_public_stream_chunk(json: &mut Value, mode: PublicStreamUsageMode) -> bool {
    match mode {
        PublicStreamUsageMode::Continuous => true,
        PublicStreamUsageMode::FinalAggregateOnly => {
            if is_usage_only_stream_frame(json) {
                return true;
            }
            // Strip usage from every non-empty choice chunk (including
            // `finish_reason` chunks) so clients like LangChain never receive
            // duplicate cumulative totals across finish + usage-only frames.
            if let Some(obj) = json.as_object_mut() {
                if obj.get("usage").is_some_and(|usage| !usage.is_null()) {
                    obj.remove("usage");
                }
            }
            true
        }
        PublicStreamUsageMode::SuppressAll => {
            if is_usage_only_stream_frame(json) {
                return false;
            }
            if let Some(obj) = json.as_object_mut() {
                if obj.get("usage").is_some_and(|usage| !usage.is_null()) {
                    obj.remove("usage");
                }
            }
            true
        }
    }
}

/// A chunk from the completion stream
#[derive(Clone, Debug)]
pub enum CompletionChunk {
    /// Streaming chunk with full JSON from upstream (includes all metadata)
    StreamChunk(Value),
    /// Complete response for non-streaming
    FullResponse(Value),
    /// Usage information (for streaming with include_usage)
    Usage(CompletionUsage),
    /// Exactly one typed terminal outcome for the upstream attempt.
    Terminal(AttemptTerminal),
}

/// Metadata about the completion
#[derive(Clone, Debug)]
pub struct CompletionMetadata {
    pub provider_name: String,
    pub model_name: String,
    pub is_streaming: bool,
    pub(crate) attempt: InferenceAttempt,
}

/// Processed completion stream - billing happens automatically
pub struct CompletionStream {
    /// The actual data stream for consumers
    pub stream: mpsc::Receiver<CompletionChunk>,
    /// Metadata about the completion
    pub metadata: CompletionMetadata,
}

#[derive(Debug, Clone)]
pub(crate) struct PinnedCompletionRequest {
    intent: InferenceIntent,
    /// The route selected during request preparation. It remains provisional
    /// until the first provider turn atomically claims any half-open gates.
    route: SelectedProviderRoute,
    finalized_route: Arc<OnceLock<SelectedProviderRoute>>,
}

impl PinnedCompletionRequest {
    fn new(intent: InferenceIntent, route: SelectedProviderRoute) -> Self {
        Self {
            intent,
            route,
            finalized_route: Arc::new(OnceLock::new()),
        }
    }

    pub(crate) fn intent(&self) -> &InferenceIntent {
        &self.intent
    }

    pub(crate) fn public_model_id(&self) -> &str {
        &self.selected_route().public_model_id
    }

    fn begin_execution(&self) -> InferenceExecution {
        self.intent.begin_execution()
    }

    fn selected_route(&self) -> &SelectedProviderRoute {
        self.finalized_route.get().unwrap_or(&self.route)
    }

    fn finalize_route(&self, route: SelectedProviderRoute) -> bool {
        self.finalized_route.set(route).is_ok()
    }
}

#[derive(Debug)]
pub(crate) enum CompletionExecutionError {
    Request(ApiError),
    Attempt {
        terminal: AttemptTerminal,
        public_error: ApiError,
    },
}

impl CompletionExecutionError {
    pub(crate) fn terminal(&self) -> Option<&AttemptTerminal> {
        match self {
            Self::Request(_) => None,
            Self::Attempt { terminal, .. } => Some(terminal),
        }
    }

    pub(crate) fn into_api_error(self) -> ApiError {
        let has_terminal = self.terminal().is_some();
        match self {
            Self::Request(error) => {
                debug_assert!(!has_terminal);
                error
            }
            Self::Attempt { public_error, .. } => {
                debug_assert!(has_terminal);
                public_error
            }
        }
    }

    pub(crate) fn into_pre_persistence_api_error(self) -> ApiError {
        let replay_safe = match &self {
            Self::Request(_) => true,
            Self::Attempt {
                terminal: AttemptTerminal::Failed { failure, .. },
                ..
            } => failure.replay_safety == ReplaySafety::ProvenPreAcceptance,
            Self::Attempt { .. } => false,
        };
        let error = self.into_api_error();
        if replay_safe {
            error.with_client_replay_safe()
        } else {
            error
        }
    }
}

impl From<ApiError> for CompletionExecutionError {
    fn from(error: ApiError) -> Self {
        Self::Request(error)
    }
}

#[cfg(test)]
fn failed_completion_execution(
    provider_router: &ProviderRouter,
    attempt: InferenceAttempt,
    failure: AttemptFailure,
    public_error: ApiError,
) -> CompletionExecutionError {
    let terminal = AttemptTerminal::Failed { attempt, failure };
    record_attempt_outcome(
        provider_router,
        &AttemptOutcome::Terminal(terminal.clone()),
        ShadowObservationMode::Update,
    );
    CompletionExecutionError::Attempt {
        terminal,
        public_error,
    }
}

fn classify_completion_provider_error(
    error: &ProviderRequestError,
    is_streaming: bool,
    surface: InferenceSurface,
) -> AttemptFailure {
    let failure = attempt_failure_from_provider_error(error);
    if !is_streaming
        && surface == InferenceSurface::ChatCompletions
        && failure.kind == AttemptFailureKind::ResponseStartTimeout
    {
        // Non-streaming Chat Completions wait up to 300s for full generation
        // before headers arrive; a timeout reflects request size and must not
        // trip the shared route breaker.
        failure.with_route_health_neutral()
    } else {
        failure
    }
}

pub(crate) fn attempt_failure_from_provider_error(error: &ProviderRequestError) -> AttemptFailure {
    match error {
        ProviderRequestError::TinfoilUnavailable | ProviderRequestError::MapleUnavailable => {
            AttemptFailure::new(
                AttemptFailureKind::ProviderUnavailable,
                AttemptStage::BeforeSend,
                ReplaySafety::ProvenPreAcceptance,
            )
        }
        ProviderRequestError::Build(_) => AttemptFailure::new(
            AttemptFailureKind::RequestBuild,
            AttemptStage::BeforeSend,
            ReplaySafety::ProvenPreAcceptance,
        ),
        ProviderRequestError::Connect(_) => AttemptFailure::new(
            AttemptFailureKind::Connect,
            AttemptStage::BeforeSend,
            ReplaySafety::ProvenPreAcceptance,
        ),
        ProviderRequestError::Timeout(_) => AttemptFailure::new(
            AttemptFailureKind::ResponseStartTimeout,
            AttemptStage::AwaitingResponse,
            ReplaySafety::NotProvenPreAcceptance,
        ),
        ProviderRequestError::Send(_) => AttemptFailure::new(
            AttemptFailureKind::Transport,
            AttemptStage::AwaitingResponse,
            ReplaySafety::NotProvenPreAcceptance,
        ),
        ProviderRequestError::Upstream(upstream) => {
            let is_capacity_rejection = public_capacity_status(upstream.status).is_some();
            AttemptFailure::new(
                if is_capacity_rejection {
                    AttemptFailureKind::CapacityRejected
                } else {
                    AttemptFailureKind::HttpStatus
                },
                AttemptStage::AwaitingResponse,
                ReplaySafety::NotProvenPreAcceptance,
            )
            .with_upstream_response(
                upstream.status,
                upstream.retry_after,
                upstream.upstream_request_id.clone(),
            )
            .with_upstream_diagnostic(upstream.diagnostic.clone())
        }
    }
}

fn public_capacity_status(upstream_status: u16) -> Option<StatusCode> {
    match upstream_status {
        429 => Some(StatusCode::TOO_MANY_REQUESTS),
        503 | 529 => Some(StatusCode::SERVICE_UNAVAILABLE),
        _ => None,
    }
}

pub(crate) fn public_completion_error(
    error: &ProviderRequestError,
    failure: &AttemptFailure,
) -> ApiError {
    if failure.kind == AttemptFailureKind::CapacityRejected {
        let status = failure
            .status
            .and_then(public_capacity_status)
            .expect("capacity failure must carry a supported upstream status");
        return ApiError::InferenceCapacity {
            status,
            retry_after: failure.retry_after,
            client_replay_safe: false,
        };
    }

    super::provider_error::PublicProviderError::from_failure(failure)
        .map(ApiError::InferenceProvider)
        .unwrap_or_else(|| ApiError::from(error.clone()))
}

fn terminalize_recovered_provider_failures(
    provider_router: &ProviderRouter,
    execution: InferenceExecution,
    route: &crate::inference::RouteIdentity,
    prior_failures: Vec<ProviderRequestError>,
) -> Vec<AttemptTerminal> {
    prior_failures
        .into_iter()
        .map(|prior_error| {
            let attempt = execution.begin_attempt(route.clone());
            let failure = attempt_failure_from_provider_error(&prior_error);
            let terminal = AttemptTerminal::Failed {
                attempt: attempt.clone(),
                failure: failure.clone(),
            };
            record_attempt_outcome(
                provider_router,
                &AttemptOutcome::Terminal(terminal.clone()),
                ShadowObservationMode::TelemetryOnly,
            );
            warn!(
                "Inference transport recovered a failed attempt: request_id={}, execution_id={}, attempt_id={}, kind={:?}, replay_safety={:?}",
                attempt.request_id,
                attempt.execution_id,
                attempt.attempt_id,
                failure.kind,
                failure.replay_safety
            );
            terminal
        })
        .collect()
}

fn record_attempt_outcome(
    provider_router: &ProviderRouter,
    outcome: &AttemptOutcome,
    shadow_mode: ShadowObservationMode,
) {
    match outcome {
        AttemptOutcome::ResponseStarted { attempt, status } => {
            let route_key = attempt.route.route_key();
            info!(
                "Inference attempt response started: request_id={}, execution_id={}, attempt_id={}, provider={}, public_model={}, provider_model={}, response_model={}, route_provider={}, route_model={}, source={:?}, bucket={:?}, status={}",
                attempt.request_id,
                attempt.execution_id,
                attempt.attempt_id,
                attempt.route.provider.as_str(),
                attempt.route.public_model_id,
                attempt.route.provider_model_id,
                attempt.route.response_model_id,
                route_key.provider.as_str(),
                route_key.provider_model_id,
                attempt.route.selection_source,
                attempt.route.bucket,
                status
            );
        }
        AttemptOutcome::Terminal(terminal) => {
            let shadow_report = provider_router.observe_attempt_terminal(terminal, shadow_mode);
            log_attempt_terminal(terminal, &shadow_report);
        }
    }
}

fn record_attempt_terminal_with_probe(
    provider_router: &ProviderRouter,
    terminal: &AttemptTerminal,
    shadow_mode: ShadowObservationMode,
    probe: Option<ProbeLease>,
) {
    let shadow_report =
        provider_router.observe_attempt_terminal_with_probe(terminal, shadow_mode, probe);
    log_attempt_terminal(terminal, &shadow_report);
}

fn log_attempt_terminal(
    terminal: &AttemptTerminal,
    shadow_report: &crate::inference::health::ShadowObservationReport,
) {
    let attempt = terminal.attempt();
    debug!(
        "Inference shadow health observation: policy_version={}, mode={:?}, route_provider={}, route_model={}, signal={:?}, capacity_pool={:?}, snapshot={:?}, mutated={}",
        shadow_report.policy_version,
        shadow_report.mode,
        shadow_report.route.provider.as_str(),
        shadow_report.route.provider_model_id,
        shadow_report.signal,
        shadow_report.capacity_pool,
        shadow_report.snapshot,
        shadow_report.mutated
    );
    match terminal {
        AttemptTerminal::Completed { evidence, .. } => info!(
            "Inference attempt completed: request_id={}, execution_id={}, attempt_id={}, provider={}, public_model={}, provider_model={}, evidence={:?}",
            attempt.request_id,
            attempt.execution_id,
            attempt.attempt_id,
            attempt.route.provider.as_str(),
            attempt.route.public_model_id,
            attempt.route.provider_model_id,
            evidence
        ),
        AttemptTerminal::Failed { failure, .. } => warn!(
            "Inference attempt failed: request_id={}, execution_id={}, attempt_id={}, provider={}, public_model={}, provider_model={}, kind={:?}, stage={:?}, replay_safety={:?}, status={:?}, retry_after_ms={:?}, upstream_request_id={:?}, upstream_code={:?}, upstream_diagnostic={:?}",
            attempt.request_id,
            attempt.execution_id,
            attempt.attempt_id,
            attempt.route.provider.as_str(),
            attempt.route.public_model_id,
            attempt.route.provider_model_id,
            failure.kind,
            failure.stage,
            failure.replay_safety,
            failure.status,
            failure.retry_after.map(|duration| duration.as_millis()),
            failure.upstream_request_id,
            failure.upstream_code,
            failure.upstream_diagnostic
        ),
    }
}

#[cfg(test)]
async fn send_attempt_terminal(
    provider_router: &ProviderRouter,
    sender: &mpsc::Sender<CompletionChunk>,
    terminal: AttemptTerminal,
) {
    record_attempt_outcome(
        provider_router,
        &AttemptOutcome::Terminal(terminal.clone()),
        ShadowObservationMode::Update,
    );
    let _ = sender.send(CompletionChunk::Terminal(terminal)).await;
}

/// A provider stream that ends without `[DONE]` is incomplete, whatever finish
/// evidence preceded the end of the stream.
fn stream_end_terminal(attempt: InferenceAttempt) -> AttemptTerminal {
    AttemptTerminal::Failed {
        attempt,
        failure: AttemptFailure::new(
            AttemptFailureKind::UnexpectedEof,
            AttemptStage::Stream,
            ReplaySafety::NotProvenPreAcceptance,
        ),
    }
}

struct StreamProcessResult {
    terminal: AttemptTerminal,
    finalization: StreamUsageFinalization,
    usage: Option<CompletionUsage>,
}

fn finish_stream_processing(
    accumulator: &mut StreamUsageAccumulator,
    finalization: StreamUsageFinalization,
    terminal: AttemptTerminal,
) -> StreamProcessResult {
    StreamProcessResult {
        terminal,
        finalization,
        usage: accumulator.take_final_usage(finalization),
    }
}

fn bounded_upstream_error_code(error: &Value) -> Option<String> {
    let code = error.get("code")?;
    let code = match code {
        Value::String(code) => code.clone(),
        Value::Number(code) => code.to_string(),
        _ => return None,
    };
    let code = code.trim();
    (!code.is_empty() && code.len() <= 64 && code.chars().all(is_safe_identifier_char))
        .then(|| code.to_string())
}

fn upstream_payload_failure(
    json: &Value,
    kind: AttemptFailureKind,
    stage: AttemptStage,
) -> Option<AttemptFailure> {
    let error = json.get("error").filter(|error| !error.is_null())?;
    Some(
        AttemptFailure::new(kind, stage, ReplaySafety::NotProvenPreAcceptance)
            .with_upstream_code(bounded_upstream_error_code(error)),
    )
}

fn upstream_stream_failure(json: &Value) -> Option<AttemptFailure> {
    upstream_payload_failure(
        json,
        AttemptFailureKind::UpstreamStreamError,
        AttemptStage::Stream,
    )
}

async fn read_non_streaming_completion_response(
    response: ProviderResponse,
    response_model_id: &str,
    attempt: &InferenceAttempt,
    body_limit: Option<usize>,
) -> Result<Value, AttemptFailure> {
    let limit_bytes = body_limit.unwrap_or(MAX_NON_STREAMING_COMPLETION_RESPONSE_BYTES);
    let body_bytes = bytes::Bytes::from(
        collect_bounded_provider_response_body(response.bytes_stream(), limit_bytes)
            .await
            .map_err(|error| {
                error!(
                    "Failed to read bounded inference response body: request_id={}, execution_id={}, attempt_id={}, error={}",
                    attempt.request_id, attempt.execution_id, attempt.attempt_id, error
                );
                let kind = match error {
                    BoundedProviderResponseBodyError::Read => AttemptFailureKind::ResponseBody,
                    BoundedProviderResponseBodyError::TooLarge { .. } => {
                        AttemptFailureKind::InvalidResponse
                    }
                };
                AttemptFailure::new(
                    kind,
                    AttemptStage::ResponseBody,
                    ReplaySafety::NotProvenPreAcceptance,
                )
            })?,
    );

    let mut response_json: Value = serde_json::from_slice(&body_bytes).map_err(|error| {
        error!(
            "Failed to parse inference response JSON: request_id={}, execution_id={}, attempt_id={}, error={}",
            attempt.request_id, attempt.execution_id, attempt.attempt_id, crate::log_redaction::JsonErrorSummary(&error)
        );
        AttemptFailure::new(
            AttemptFailureKind::InvalidResponse,
            AttemptStage::ResponseBody,
            ReplaySafety::NotProvenPreAcceptance,
        )
    })?;

    if let Some(failure) = upstream_payload_failure(
        &response_json,
        AttemptFailureKind::UpstreamResponseError,
        AttemptStage::ResponseBody,
    ) {
        warn!(
            "Inference provider emitted a non-streaming error payload: request_id={}, execution_id={}, attempt_id={}, upstream_code={:?}",
            attempt.request_id,
            attempt.execution_id,
            attempt.attempt_id,
            failure.upstream_code
        );
        return Err(failure);
    }

    canonicalize_completion_response(&mut response_json, response_model_id);
    Ok(response_json)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConsumerStopReason {
    ExplicitCancellation,
    ConsumerDropped,
}

impl ConsumerStopReason {
    fn finalization(self) -> StreamUsageFinalization {
        match self {
            Self::ExplicitCancellation => StreamUsageFinalization::ExplicitCancellation,
            Self::ConsumerDropped => StreamUsageFinalization::ConsumerDropped,
        }
    }
}

async fn completion_consumer_cancelled(
    tx_consumer: &mpsc::Sender<CompletionChunk>,
    response_execution: Option<&ResponseExecution>,
) -> ConsumerStopReason {
    if let Some(execution) = response_execution {
        tokio::select! {
            biased;
            _ = execution.cancelled() => ConsumerStopReason::ExplicitCancellation,
            _ = tx_consumer.closed() => ConsumerStopReason::ConsumerDropped,
        }
    } else {
        tx_consumer.closed().await;
        ConsumerStopReason::ConsumerDropped
    }
}

#[cfg(test)]
async fn process_completion_stream(
    response: ProviderResponse,
    response_model_id: &str,
    attempt: InferenceAttempt,
    tx_consumer: &mpsc::Sender<CompletionChunk>,
    chunk_timeout: Duration,
    response_execution: Option<&ResponseExecution>,
) -> StreamProcessResult {
    process_completion_stream_with_options(
        response,
        response_model_id,
        attempt,
        tx_consumer,
        chunk_timeout,
        response_execution,
        None,
        0,
        PublicStreamUsageMode::FinalAggregateOnly,
    )
    .await
}

#[cfg(test)]
async fn process_completion_stream_with_frame_limit(
    response: ProviderResponse,
    response_model_id: &str,
    attempt: InferenceAttempt,
    tx_consumer: &mpsc::Sender<CompletionChunk>,
    chunk_timeout: Duration,
    response_execution: Option<&ResponseExecution>,
    frame_limit: Option<usize>,
) -> StreamProcessResult {
    process_completion_stream_with_options(
        response,
        response_model_id,
        attempt,
        tx_consumer,
        chunk_timeout,
        response_execution,
        frame_limit,
        0,
        PublicStreamUsageMode::FinalAggregateOnly,
    )
    .await
}

/// Internal bounded helpers use the ordinary stream/usage machinery, while
/// preventing one untrusted SSE frame from growing without a delimiter. Normal
/// client streaming behavior is unchanged (`frame_limit = None`).
#[allow(clippy::too_many_arguments)]
async fn process_completion_stream_with_options(
    response: ProviderResponse,
    response_model_id: &str,
    attempt: InferenceAttempt,
    tx_consumer: &mpsc::Sender<CompletionChunk>,
    chunk_timeout: Duration,
    response_execution: Option<&ResponseExecution>,
    frame_limit: Option<usize>,
    fallback_prompt_tokens: i32,
    public_stream_usage_mode: PublicStreamUsageMode,
) -> StreamProcessResult {
    let mut usage_accumulator =
        StreamUsageAccumulator::with_fallback_prompt_tokens(fallback_prompt_tokens);

    // Explicit cancellation that already fired before any provider data is read
    // uses the exact same ExplicitCancellation finalization as an in-loop
    // explicit cancellation before the first chunk (timing-independent).
    if response_execution.is_some_and(ResponseExecution::is_cancelled) {
        return finish_stream_processing(
            &mut usage_accumulator,
            StreamUsageFinalization::ExplicitCancellation,
            AttemptTerminal::Failed {
                attempt,
                failure: AttemptFailure::new(
                    AttemptFailureKind::ConsumerDropped,
                    AttemptStage::Stream,
                    ReplaySafety::NotProvenPreAcceptance,
                ),
            },
        );
    }

    let effective_frame_limit = frame_limit.unwrap_or(MAX_DEFAULT_SSE_FRAME_BYTES);
    let mut body_stream = response.bytes_stream();
    let mut buffer = Vec::new();

    loop {
        let next_chunk = tokio::select! {
            biased;
            stop_reason = completion_consumer_cancelled(tx_consumer, response_execution) => {
                return finish_stream_processing(
                    &mut usage_accumulator,
                    stop_reason.finalization(),
                    AttemptTerminal::Failed {
                        attempt,
                        failure: AttemptFailure::new(
                            AttemptFailureKind::ConsumerDropped,
                            AttemptStage::Stream,
                            ReplaySafety::NotProvenPreAcceptance,
                        ),
                    },
                );
            }
            result = timeout(chunk_timeout, body_stream.next()) => result,
        };
        match next_chunk {
            Ok(Some(Ok(bytes))) => {
                let mut unread = bytes.as_ref();
                loop {
                    let append_len = effective_frame_limit
                        .saturating_sub(buffer.len())
                        .min(unread.len());
                    if append_len == 0 && !unread.is_empty() {
                        return finish_stream_processing(
                            &mut usage_accumulator,
                            StreamUsageFinalization::InvalidData,
                            AttemptTerminal::Failed {
                                attempt,
                                failure: AttemptFailure::new(
                                    AttemptFailureKind::InvalidResponse,
                                    AttemptStage::Stream,
                                    ReplaySafety::NotProvenPreAcceptance,
                                ),
                            },
                        );
                    }
                    buffer.extend_from_slice(&unread[..append_len]);
                    unread = &unread[append_len..];

                    while let Some(frame) = extract_sse_frame(&mut buffer) {
                        if frame == b"[DONE]" {
                            return finish_stream_processing(
                                &mut usage_accumulator,
                                StreamUsageFinalization::ProviderDone,
                                AttemptTerminal::Completed {
                                    attempt,
                                    evidence: CompletionEvidence::ProviderDone,
                                },
                            );
                        }

                        let mut json = match serde_json::from_slice::<Value>(&frame) {
                            Ok(json) => json,
                            Err(error) => {
                                error!(
                                "Received invalid inference stream data: request_id={}, execution_id={}, attempt_id={}, error={}",
                                attempt.request_id,
                                attempt.execution_id,
                                attempt.attempt_id,
                                crate::log_redaction::JsonErrorSummary(&error)
                            );
                                return finish_stream_processing(
                                    &mut usage_accumulator,
                                    StreamUsageFinalization::InvalidData,
                                    AttemptTerminal::Failed {
                                        attempt,
                                        failure: AttemptFailure::new(
                                            AttemptFailureKind::InvalidResponse,
                                            AttemptStage::Stream,
                                            ReplaySafety::NotProvenPreAcceptance,
                                        ),
                                    },
                                );
                            }
                        };

                        if let Some(failure) = upstream_stream_failure(&json) {
                            warn!(
                            "Inference provider emitted an error stream frame: request_id={}, execution_id={}, attempt_id={}, upstream_code={:?}",
                            attempt.request_id,
                            attempt.execution_id,
                            attempt.attempt_id,
                            failure.upstream_code
                        );
                            return finish_stream_processing(
                                &mut usage_accumulator,
                                StreamUsageFinalization::ProviderError,
                                AttemptTerminal::Failed { attempt, failure },
                            );
                        }

                        usage_accumulator.observe(&json);
                        canonicalize_completion_response(&mut json, response_model_id);
                        if !filter_public_stream_chunk(&mut json, public_stream_usage_mode) {
                            continue;
                        }

                        let stop_reason = tokio::select! {
                            biased;
                            reason = completion_consumer_cancelled(tx_consumer, response_execution) => Some(reason),
                            result = tx_consumer.send(CompletionChunk::StreamChunk(json)) => {
                                result.is_err().then_some(ConsumerStopReason::ConsumerDropped)
                            }
                        };
                        if let Some(reason) = stop_reason {
                            return finish_stream_processing(
                                &mut usage_accumulator,
                                reason.finalization(),
                                AttemptTerminal::Failed {
                                    attempt,
                                    failure: AttemptFailure::new(
                                        AttemptFailureKind::ConsumerDropped,
                                        AttemptStage::Stream,
                                        ReplaySafety::NotProvenPreAcceptance,
                                    ),
                                },
                            );
                        }
                    }
                    if unread.is_empty() {
                        break;
                    }
                }
            }
            Ok(Some(Err(error))) => {
                error!(
                    "Inference stream transport error: request_id={}, execution_id={}, attempt_id={}, error={}",
                    attempt.request_id, attempt.execution_id, attempt.attempt_id, error
                );
                return finish_stream_processing(
                    &mut usage_accumulator,
                    StreamUsageFinalization::TransportError,
                    AttemptTerminal::Failed {
                        attempt,
                        failure: AttemptFailure::new(
                            AttemptFailureKind::Transport,
                            AttemptStage::Stream,
                            ReplaySafety::NotProvenPreAcceptance,
                        ),
                    },
                );
            }
            Ok(None) => {
                let terminal = stream_end_terminal(attempt);
                return finish_stream_processing(
                    &mut usage_accumulator,
                    StreamUsageFinalization::EndOfStream,
                    terminal,
                );
            }
            Err(_) => {
                error!(
                    "Inference stream chunk timeout: request_id={}, execution_id={}, attempt_id={}, timeout_ms={}",
                    attempt.request_id,
                    attempt.execution_id,
                    attempt.attempt_id,
                    chunk_timeout.as_millis()
                );
                return finish_stream_processing(
                    &mut usage_accumulator,
                    StreamUsageFinalization::Timeout,
                    AttemptTerminal::Failed {
                        attempt,
                        failure: AttemptFailure::new(
                            AttemptFailureKind::StreamTimeout,
                            AttemptStage::Stream,
                            ReplaySafety::NotProvenPreAcceptance,
                        ),
                    },
                );
            }
        }
    }
}

async fn publish_stream_usage(
    usage: Option<CompletionUsage>,
    finalization: StreamUsageFinalization,
    state: &Arc<AppState>,
    user: &User,
    billing_context: &BillingContext,
    provider: &str,
    tx_consumer: &mpsc::Sender<CompletionChunk>,
) {
    let Some(usage) = usage else {
        return;
    };

    if !finalization.is_provider_done() {
        warn!(
            "Finalizing streaming usage from terminal fallback: trigger={:?}, provider={}, model={}",
            finalization, provider, crate::log_redaction::model(&billing_context.model_name)
        );
    }

    publish_usage_event_internal(state, user, billing_context, usage.clone(), provider).await;

    // Billing is independent from the consumer. If it has gone away after a
    // terminal provider signal or mid-stream disconnect, the usage event has
    // already been published above; avoid blocking on a cancelled consumer's
    // potentially full channel.
    if finalization.is_consumer_termination() {
        let _ = tx_consumer.try_send(CompletionChunk::Usage(usage));
    } else {
        let _ = tx_consumer.send(CompletionChunk::Usage(usage)).await;
    }
}

pub fn router(app_state: Arc<AppState>) -> Router<()> {
    Router::new()
        .route(
            "/v1/chat/completions",
            post(proxy_openai)
                .layer(axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    super::email_verification_gate::require_verified_spending,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    app_state.rate_limits.inference.clone(),
                    super::rate_limit::enforce_user,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    decrypt_request::<Value>,
                )),
        )
        .route(
            "/v1/models/catalog",
            get(proxy_model_catalog)
                .layer(axum::middleware::from_fn_with_state(
                    app_state.rate_limits.model_catalog.clone(),
                    super::rate_limit::enforce_user,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    decrypt_request::<()>,
                )),
        )
        .route(
            "/v1/audio/speech",
            post(proxy_tts)
                .layer(axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    super::email_verification_gate::require_verified_spending,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    app_state.rate_limits.tts.clone(),
                    super::rate_limit::enforce_user,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    decrypt_request::<TTSRequest>,
                )),
        )
        .route(
            "/v1/audio/transcriptions",
            post(proxy_transcription)
                .layer(axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    super::email_verification_gate::require_verified_spending,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    app_state.rate_limits.transcription.clone(),
                    super::rate_limit::enforce_user,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    decrypt_request::<TranscriptionRequest>,
                )),
        )
        .route(
            "/v1/embeddings",
            post(proxy_embeddings)
                .layer(axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    super::email_verification_gate::require_verified_spending,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    app_state.rate_limits.inference.clone(),
                    super::rate_limit::enforce_user,
                ))
                .layer(axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    decrypt_request::<EmbeddingRequest>,
                )),
        )
        .with_state(app_state)
}

pub fn models_router(app_state: Arc<AppState>) -> Router<()> {
    Router::new()
        .route(
            "/v1/models",
            get(proxy_models).layer(axum::middleware::from_fn_with_state(
                app_state.clone(),
                decrypt_request::<()>,
            )),
        )
        .with_state(app_state)
}

/// The model identity a logical request executes, fixed before any
/// model-dependent preparation.
#[derive(Debug, Clone)]
pub(crate) enum ResolvedInferenceModel {
    /// Explicit selections keep the requested model.
    Explicit(String),
    /// A Router v2 Auto decision; the chosen model is the executed identity.
    Auto(AutoModelDecision),
}

impl ResolvedInferenceModel {
    pub(crate) fn public_model_id(&self) -> &str {
        match self {
            Self::Explicit(model) => model,
            Self::Auto(decision) => decision.chosen_model_id,
        }
    }

    pub(crate) fn auto_decision(&self) -> Option<&AutoModelDecision> {
        match self {
            Self::Explicit(_) => None,
            Self::Auto(decision) => Some(decision),
        }
    }

    pub(crate) fn intent(
        &self,
        account_uuid: Uuid,
        requested_model_id: &str,
        model_plan: ModelPlan,
        surface: InferenceSurface,
        workload_class: WorkloadClass,
    ) -> InferenceIntent {
        let intent = InferenceIntent::new(
            account_uuid,
            requested_model_id,
            self.public_model_id().to_string(),
            model_plan,
            surface,
            workload_class,
        );
        match self {
            Self::Explicit(_) => intent,
            Self::Auto(decision) => intent.with_auto_model_decision(decision.clone()),
        }
    }
}

/// Request identity for model resolution, captured at an authenticated
/// inference entrypoint after alias resolution.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModelResolutionRequest<'a> {
    pub(crate) account_uuid: Uuid,
    pub(crate) surface: InferenceSurface,
    pub(crate) requested_model_id: &'a str,
    pub(crate) alias_target: &'a str,
    pub(crate) model_plan: ModelPlan,
    /// An Auto candidate that already failed this request's model-dependent
    /// preparation or lost its routes before any send; the bounded second
    /// decision never returns to it and carries its cause forward.
    pub(crate) excluded: Option<&'a ExcludedAutoCandidate>,
}

/// Whether a request reaches the Router v2 Auto model stage at all.
fn needs_auto_model_decision(requested_model_id: &str) -> bool {
    ModelSelectionMode::from_requested_model(requested_model_id).is_auto()
}

/// Resolves the public model a logical request executes.
///
/// Explicit selections keep the model exactly. Auto selectors may move to
/// another approved model of the same tier when the
/// preferred model has no eligible provider route, evaluated from one health
/// snapshot together with the account's remembered route. This runs before
/// context assembly, persistence, and route pinning, contacts no provider, and
/// claims no health gate; the same-model planner and first-send claim follow.
/// `requirements` is only evaluated when the Auto stage actually runs, so
/// callers can defer request inspection.
pub(crate) fn resolve_inference_model<'a>(
    provider_router: &ProviderRouter,
    proxy_router: &ProxyRouter,
    request: ModelResolutionRequest<'_>,
    requirements: impl FnOnce() -> AutoModelRequirements<'a>,
) -> Result<ResolvedInferenceModel, ApiError> {
    if !needs_auto_model_decision(request.requested_model_id) {
        return Ok(ResolvedInferenceModel::Explicit(
            request.alias_target.to_string(),
        ));
    }
    let mode = ModelSelectionMode::from_requested_model(request.requested_model_id);
    let requirements = requirements();
    let mut candidates = auto_model_candidates(mode, request.model_plan).unwrap_or_default();
    if mode == ModelSelectionMode::AutoQuick
        && request.model_plan == ModelPlan::Paid
        && requirements.thinking_off
    {
        for &compat_model in PAID_QUICK_THINKING_OFF_MODEL_IDS {
            if !candidates.contains(&compat_model) {
                candidates.push(compat_model);
            }
        }
    }
    let availability = provider_router.model_availability(proxy_router, &candidates);
    let sticky = provider_router.sticky_route(
        request.account_uuid,
        request.surface,
        request.requested_model_id,
    );
    let lookup = |model: &str| {
        availability
            .get(model)
            .copied()
            .unwrap_or(ModelAvailability::NotConfigured)
    };
    let selection = select_auto_model(AutoModelSelectionInput {
        mode,
        plan: request.model_plan,
        sticky_model_id: sticky.as_ref().map(|route| route.public_model_id.as_str()),
        excluded: request.excluded,
        requirements,
        availability: &lookup,
    });

    match selection {
        Ok(decision) => {
            if decision.changed_model() {
                debug!(
                    "Auto model selection chose an alternate model: selector={}, surface={:?}, plan={:?}, preferred_model={}, chosen_model={}, reason={}, rejected={:?}, policy_version={}",
                    decision.selector,
                    request.surface,
                    request.model_plan,
                    decision.preferred_model_id,
                    decision.chosen_model_id,
                    decision.reason.as_str(),
                    decision.rejected,
                    decision.policy_version
                );
            } else {
                debug!(
                    "Auto model selection kept the preferred model: selector={}, surface={:?}, plan={:?}, preferred_model={}, reason={}, rejected={:?}, policy_version={}",
                    decision.selector,
                    request.surface,
                    request.model_plan,
                    decision.preferred_model_id,
                    decision.reason.as_str(),
                    decision.rejected,
                    decision.policy_version
                );
            }
            Ok(ResolvedInferenceModel::Auto(decision))
        }
        Err(AutoModelError::PreferredModelDenied) => {
            // An alias never grants access to its paid target.
            error!(
                "Paid completion model requested without entitlement: {}",
                request.alias_target
            );
            Err(ApiError::ModelNotAvailableOnPlan)
        }
        Err(AutoModelError::PreferredModelNotConfigured) => {
            error!(
                "Auto tier's preferred model has no configured Router v2 route: selector={}, preferred_model={}",
                crate::log_redaction::model(request.requested_model_id), crate::log_redaction::model(request.alias_target)
            );
            Err(ApiError::InternalServerError)
        }
        Err(AutoModelError::NoEligibleCandidate {
            selector,
            preferred_model_id,
            retry_after: Some(retry_after),
            rejected,
        }) => {
            debug!(
                "Auto model selection found no eligible candidate: selector={}, surface={:?}, plan={:?}, preferred_model={}, rejected={:?}, retry_after_seconds={}, policy_version={}",
                selector,
                request.surface,
                request.model_plan,
                preferred_model_id,
                rejected,
                retry_after.as_secs(),
                AUTO_MODEL_POLICY_VERSION
            );
            // Nothing has been sent or persisted, so the established capacity
            // contract applies unchanged. Surfaces that already performed
            // billed helper work downgrade replay safety themselves.
            Err(ApiError::InferenceCapacity {
                status: StatusCode::SERVICE_UNAVAILABLE,
                retry_after: Some(retry_after),
                client_replay_safe: true,
            })
        }
        Err(AutoModelError::NoEligibleCandidate {
            selector,
            preferred_model_id,
            retry_after: None,
            rejected,
        }) => {
            // No candidate was rejected for health, so waiting cannot help:
            // the tier is misconfigured or incompatible with this request.
            error!(
                "Auto model tier has no configured or compatible candidate: selector={}, surface={:?}, plan={:?}, preferred_model={}, rejected={:?}, policy_version={}",
                selector,
                request.surface,
                request.model_plan,
                preferred_model_id,
                rejected,
                AUTO_MODEL_POLICY_VERSION
            );
            Err(ApiError::InternalServerError)
        }
        Err(AutoModelError::NotAuto) => {
            error!("Auto model policy rejected a Router v2 selector");
            Err(ApiError::InternalServerError)
        }
    }
}

/// Requirements a Router v2 Auto alternate must satisfy for a Chat Completions
/// body. Chat forwards the caller's messages and tool schemas unchanged, so an
/// alternate must accept them as they are.
struct ChatAutoRequirements<'a> {
    messages: Option<&'a Vec<Value>>,
    tools: Option<&'a Value>,
    /// The caller's own output limit, reserved alongside the prompt.
    max_tokens: usize,
    /// True when the caller explicitly requested `reasoning_effort: "none"`.
    thinking_off: bool,
}

impl<'a> ChatAutoRequirements<'a> {
    fn from_body(body: &'a Value) -> Self {
        let caller_limit = |field: &str| {
            body.get(field)
                .and_then(Value::as_u64)
                .and_then(|tokens| usize::try_from(tokens).ok())
                .unwrap_or(0)
        };
        let thinking_off = body
            .get("reasoning_effort")
            .and_then(Value::as_str)
            .and_then(crate::model_config::ReasoningEffort::parse)
            == Some(crate::model_config::ReasoningEffort::None);
        Self {
            messages: body.get("messages").and_then(Value::as_array),
            tools: body.get("tools"),
            max_tokens: caller_limit("max_tokens").max(caller_limit("max_completion_tokens")),
            thinking_off,
        }
    }

    fn requirements<'b>(&'b self, exact: &'b dyn Fn() -> usize) -> AutoModelRequirements<'b> {
        AutoModelRequirements {
            vision: chat_messages_include_images(self.messages),
            kimi_tool_history_compatible: self
                .messages
                .is_none_or(|messages| tool_call_ids_are_kimi_compatible(messages)),
            thinking_off: self.thinking_off,
            prompt_tokens: PromptTokenEstimate::Bounded {
                upper_bound: chat_prompt_text_bytes(self.messages, self.tools)
                    .saturating_add(self.max_tokens),
                exact,
            },
        }
    }

    fn exact_tokens(&self) -> usize {
        estimate_chat_prompt_tokens(self.messages, self.tools).saturating_add(self.max_tokens)
    }
}

fn is_image_part(part: &Value) -> bool {
    matches!(
        part.get("type").and_then(Value::as_str),
        Some("image_url" | "input_image")
    ) || (part.get("type").is_none() && part.get("image_url").is_some())
}

fn count_chat_message_images(messages: Option<&Vec<Value>>) -> usize {
    messages
        .map(|messages| {
            messages
                .iter()
                .filter_map(|message| message.get("content").and_then(Value::as_array))
                .flat_map(|parts| parts.iter())
                .filter(|part| is_image_part(part))
                .count()
        })
        .unwrap_or(0)
}

fn estimate_fallback_prompt_tokens(body: &serde_json::Map<String, Value>) -> i32 {
    let messages = body.get("messages").and_then(Value::as_array);
    let tools = body.get("tools");
    let text_bytes = chat_prompt_text_bytes(messages, tools);
    let text_tokens = if text_bytes <= FALLBACK_EXACT_PROMPT_BYTE_BUDGET {
        estimate_chat_prompt_tokens(messages, tools)
    } else {
        (text_bytes / 4).max(1)
    };
    let image_tokens =
        count_chat_message_images(messages).saturating_mul(FALLBACK_IMAGE_TOKEN_ESTIMATE);
    text_tokens
        .saturating_add(image_tokens)
        .min(i32::MAX as usize) as i32
}

/// Whether any Chat Completions message carries an image part that the main
/// model would receive directly. Chat forwards images to the provider.
fn chat_messages_include_images(messages: Option<&Vec<Value>>) -> bool {
    messages.is_some_and(|messages| {
        messages.iter().any(|message| {
            message
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|parts| parts.iter().any(is_image_part))
        })
    })
}

/// Applies `measure` to every text the model receives from a Chat Completions
/// prompt: message text, text parts, reasoning, tool-call names and arguments,
/// and the tool schema array. Image parts are excluded because their provider
/// token cost is model-specific.
fn measure_chat_prompt_text(
    messages: Option<&Vec<Value>>,
    tools: Option<&Value>,
    measure: &dyn Fn(&str) -> usize,
) -> usize {
    let mut total = tools.map(|tools| measure(&tools.to_string())).unwrap_or(0);
    let Some(messages) = messages else {
        return total;
    };
    for message in messages {
        match message.get("content") {
            Some(Value::String(text)) => total = total.saturating_add(measure(text)),
            Some(Value::Array(parts)) => {
                for part in parts {
                    match part {
                        Value::String(text) => total = total.saturating_add(measure(text)),
                        Value::Object(obj) => {
                            for field in ["text", "thinking", "refusal"] {
                                if let Some(text) = obj.get(field).and_then(Value::as_str) {
                                    total = total.saturating_add(measure(text));
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
        // Match vLLM v0.35.0 precedence: prefer `reasoning`, fall back to
        // legacy `reasoning_content`.
        if let Some(reasoning) = message
            .get("reasoning")
            .and_then(Value::as_str)
            .or_else(|| message.get("reasoning_content").and_then(Value::as_str))
        {
            total = total.saturating_add(measure(reasoning));
        }
        if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let function = call.get("function");
                if let Some(name) = function
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str)
                {
                    total = total.saturating_add(measure(name));
                }
                match function.and_then(|function| function.get("arguments")) {
                    Some(Value::String(arguments)) => {
                        total = total.saturating_add(measure(arguments));
                    }
                    Some(other) => total = total.saturating_add(measure(&other.to_string())),
                    None => {}
                }
            }
        }
    }
    total
}

/// Byte length of the prompt text. Byte-level BPE never produces more tokens
/// than bytes, so this bounds the exact count without tokenizing.
fn chat_prompt_text_bytes(messages: Option<&Vec<Value>>, tools: Option<&Value>) -> usize {
    measure_chat_prompt_text(messages, tools, &str::len)
}

/// Exact token count of the prompt text with the completion tokenizer. Only
/// decides whether an Auto alternate whose window is smaller than the
/// preferred model's can take the request; it never limits what the caller
/// sends to the chosen model.
fn estimate_chat_prompt_tokens(messages: Option<&Vec<Value>>, tools: Option<&Value>) -> usize {
    measure_chat_prompt_text(messages, tools, &count_tokens)
}

async fn proxy_openai(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::Extension(session_id): axum::Extension<TransportSession>,
    axum::Extension(user): axum::Extension<User>,
    axum::Extension(auth_method): axum::Extension<AuthMethod>,
    cache_namespace_root: Option<axum::Extension<CacheNamespaceRoot>>,
    Decrypted(mut body): Decrypted<Value>,
) -> Result<Response, ApiError> {
    // Enforce strict request validation and caller-identifier stripping across
    // all providers before billing lookups, routing, or upstream sends.
    request_policy::validate_and_sanitize_chat_completion_request(&mut body)?;

    // Extract the model from the request
    let requested_model_name = body
        .get("model")
        .and_then(|m| m.as_str())
        .ok_or_else(|| {
            error!("Model not specified in request");
            ApiError::BadRequest
        })?
        .to_string();

    let CompletionCaller {
        model_plan,
        cache_policy,
        billing_access,
    } = authorize_completion_caller(
        &state,
        &user,
        auth_method,
        cache_namespace_root.map(|axum::Extension(root)| root),
        "chat",
    )
    .await?;
    ensure_chat_completions_access(user.uuid, billing_access)?;

    let alias_targets = ModelAliasTargets::for_plan(model_plan);
    let alias_target = alias_targets.resolve(&requested_model_name).to_string();
    let routing = InferenceRoutingContext::new(model_plan);
    let model_selection = ModelSelection::for_request(&requested_model_name, &alias_target);
    let billing_context = BillingContext::new(
        auth_method,
        requested_model_name.clone(),
        crate::client_app::ClientApp::from_headers(&headers),
    );

    // Router v2 Auto may choose another approved model of the tier before the
    // route is pinned. The body is only inspected when that stage runs. If the
    // chosen model then loses its routes before any send, at route preparation
    // or at the first-send claim, decide once more with it excluded; a second
    // failure is returned as is. Nothing here ever replays a provider attempt.
    let mut excluded: Option<ExcludedAutoCandidate> = None;
    let mut reselected = false;
    let completion = loop {
        let chat_requirements = ChatAutoRequirements::from_body(&body);
        let exact = || chat_requirements.exact_tokens();
        let resolved_model = resolve_inference_model(
            &state.provider_router,
            &state.proxy_router,
            ModelResolutionRequest {
                account_uuid: user.uuid,
                surface: InferenceSurface::ChatCompletions,
                requested_model_id: &requested_model_name,
                alias_target: &alias_target,
                model_plan,
                excluded: excluded.as_ref(),
            },
            || chat_requirements.requirements(&exact),
        )?;
        let can_reselect = !reselected && resolved_model.auto_decision().is_some();
        let model_name = resolved_model.public_model_id().to_string();
        request_policy::validate_model_output_token_limits(&body, &model_name)?;
        // Validate the caller's effort against the model that will run, before
        // any route is claimed. An explicit model rejects an unsupported level;
        // an alias is moved to the nearest level its resolved model accepts.
        let reasoning_effort = resolve_reasoning_effort(
            &model_name,
            body.get(CHAT_REASONING_EFFORT_PARAM),
            model_selection,
            CHAT_REASONING_EFFORT_PARAM,
        )?;
        let workload_class = match ModelSelectionMode::from_requested_model(&requested_model_name) {
            ModelSelectionMode::AutoUtility | ModelSelectionMode::AutoVision => {
                WorkloadClass::Background
            }
            _ => WorkloadClass::Interactive,
        };
        let intent = resolved_model.intent(
            user.uuid,
            &requested_model_name,
            model_plan,
            InferenceSurface::ChatCompletions,
            workload_class,
        );
        let pinned_completion = match prepare_completion_request(&state, &user, intent, routing)
            .await
        {
            Ok(pinned) => pinned,
            Err(ApiError::InferenceCapacity { retry_after, .. }) if can_reselect => {
                reselected = true;
                info!(
                    "Chat Auto model lost its routes before send; deciding again without it: selector={}, model={}, retry_after_seconds={:?}",
                    crate::log_redaction::model(&requested_model_name),
                    model_name,
                    retry_after.map(|hint| hint.as_secs())
                );
                excluded = Some(ExcludedAutoCandidate::unavailable(model_name, retry_after));
                continue;
            }
            Err(error) => return Err(error),
        };
        if requested_model_name != model_name {
            debug!(
                "Resolved chat model {} to {}",
                crate::log_redaction::model(&requested_model_name),
                crate::log_redaction::model(&model_name)
            );
        }
        let mut request_body = if can_reselect {
            body.clone()
        } else {
            std::mem::take(&mut body)
        };
        {
            let request = request_body
                .as_object_mut()
                .expect("model was read from a JSON object");
            request.insert("model".to_string(), json!(model_name));
            apply_model_request_policy(request, &model_name, reasoning_effort);
        }

        match get_chat_completion_response(
            &state,
            &user,
            request_body,
            &headers,
            CompletionExecutionContext::new(billing_context.clone(), routing, &cache_policy),
            &pinned_completion,
        )
        .await
        {
            Ok(completion) => break completion,
            // A `Request` failure precedes any provider attempt by construction.
            Err(CompletionExecutionError::Request(ApiError::InferenceCapacity {
                retry_after,
                ..
            })) if can_reselect => {
                reselected = true;
                info!(
                    "Chat Auto model lost its first-send claim; deciding again without it: selector={}, model={}, retry_after_seconds={:?}",
                    crate::log_redaction::model(&requested_model_name),
                    model_name,
                    retry_after.map(|hint| hint.as_secs())
                );
                excluded = Some(ExcludedAutoCandidate::unavailable(model_name, retry_after));
                continue;
            }
            Err(error) => return Err(error.into_pre_persistence_api_error()),
        }
    };

    debug!(
        "Received completion stream: provider={}, streaming={}",
        completion.metadata.attempt.route.provider.family_name(),
        completion.metadata.is_streaming
    );

    // Handle non-streaming vs streaming responses differently
    if !completion.metadata.is_streaming {
        // For non-streaming responses, get the full response chunk
        debug!("Handling non-streaming response");
        let mut rx = completion.stream;

        // Get the FullResponse chunk
        if let Some(CompletionChunk::FullResponse(response_json)) = rx.recv().await {
            // Billing already happened in get_chat_completion_response!
            // Just encrypt and return
            let encrypted_response = encrypt_response(&state, &session_id, &response_json).await?;
            return Ok(encrypted_response.into_response());
        } else {
            error!("Expected FullResponse chunk but got something else");
            return Err(ApiError::InternalServerError);
        }
    }

    // For streaming responses, process CompletionChunk stream
    debug!("Handling streaming response");
    let mut rx = completion.stream;

    let stream = async_stream::stream! {
        let mut saw_terminal = false;
        while let Some(chunk) = rx.recv().await {
            match chunk {
                CompletionChunk::StreamChunk(json) => {
                    // Pass through full JSON (includes all metadata from upstream)
                    match encrypt_sse_event(&state, &session_id, &json).await {
                        Ok(event) => yield Ok::<Event, Infallible>(event),
                        Err(e) => {
                            error!("Failed to encrypt event data: {:?}", e);
                            break;
                        }
                    }
                }
                CompletionChunk::Usage(_usage) => {
                    // Billing already handled internally, no need to send to client
                }
                CompletionChunk::Terminal(terminal) => {
                    saw_terminal = true;
                    match terminal {
                        AttemptTerminal::Completed { .. } => {
                            yield Ok(Event::default().data("[DONE]"));
                        }
                        AttemptTerminal::Failed { failure, .. } => {
                            error!(
                                "Completion attempt failed: kind={:?}, stage={:?}",
                                failure.kind, failure.stage
                            );
                            let error_payload = completion_failure_payload(&failure);
                            match encrypt_sse_event(&state, &session_id, &error_payload).await {
                                Ok(event) => yield Ok(event),
                                Err(error) => {
                                    error!("Failed to encrypt terminal error event: {error:?}");
                                }
                            }
                        }
                    }
                    break;
                }
                CompletionChunk::FullResponse(_) => {
                    saw_terminal = true;
                    // Shouldn't happen in streaming mode
                    error!("Received FullResponse in streaming mode");
                    let error_payload = completion_error_payload("Invalid inference response");
                    match encrypt_sse_event(&state, &session_id, &error_payload).await {
                        Ok(event) => yield Ok(event),
                        Err(error) => {
                            error!("Failed to encrypt invalid-format error event: {error:?}");
                        }
                    }
                    break;
                }
            }
        }

        if !saw_terminal {
            error!("Completion stream closed without a terminal event");
            match encrypt_sse_event(
                &state,
                &session_id,
                &completion_error_payload("Completion stream ended unexpectedly"),
            )
            .await
            {
                Ok(event) => yield Ok(event),
                Err(error) => {
                    error!("Failed to encode terminal stream error: {:?}", error);
                }
            }
        }
    };
    Ok(chat_completion_sse_response(
        stream,
        CHAT_SSE_KEEPALIVE_INTERVAL,
    ))
}

fn chat_completion_sse_response(
    stream: impl futures_util::Stream<Item = Result<Event, Infallible>> + Send + 'static,
    keepalive_interval: Duration,
) -> Response {
    Sse::new(stream)
        .keep_alive(
            KeepAlive::new()
                .interval(keepalive_interval)
                .text("keep-alive"),
        )
        .into_response()
}

fn retain_active_route_after_shadow_observation(
    intent: &InferenceIntent,
    active: Result<SelectedProviderRoute, ProviderRoutingError>,
    shadow: Result<RoutePlan, RoutePlanningError>,
) -> Result<SelectedProviderRoute, ProviderRoutingError> {
    let comparison = compare_shadow_route(&active, &shadow);
    let policy_version = shadow
        .as_ref()
        .map(|plan| plan.policy_version)
        .unwrap_or(SHADOW_ROUTING_POLICY_VERSION);
    let candidate_scope = shadow.as_ref().ok().map(|plan| plan.candidate_scope);

    match &comparison {
        ShadowRouteComparison::Match { .. } => debug!(
            "Shadow route matched active route: public_model={}, policy_version={}, candidate_scope={:?}, comparison={:?}",
            intent.public_model_id,
            policy_version,
            candidate_scope,
            comparison
        ),
        ShadowRouteComparison::Mismatch { .. }
            if matches!(
                active,
                Err(ProviderRoutingError::CapacityUnavailable { .. })
            ) =>
        {
            debug!(
                "GLM canary found every configured same-model route open: public_model={}, policy_version={}, candidate_scope={:?}",
                intent.public_model_id,
                policy_version,
                candidate_scope
            )
        }
        ShadowRouteComparison::Mismatch { .. }
            if !intent.selection_mode.is_auto()
                && intent.public_model_id == crate::model_config::GLM_5_3_MODEL_ID =>
        {
            debug!(
            "Health-aware route differed from the baseline plan; retaining the active route: public_model={}, policy_version={}, candidate_scope={:?}, comparison={:?}",
            intent.public_model_id,
            policy_version,
            candidate_scope,
            comparison
            )
        }
        ShadowRouteComparison::Mismatch { .. } => warn!(
            "Shadow route differed from active route; retaining active route: request_id={}, public_model={}, policy_version={}, candidate_scope={:?}, comparison={:?}",
            intent.request_id,
            intent.public_model_id,
            policy_version,
            candidate_scope,
            comparison
        ),
    }

    active
}

fn provider_routing_api_error(error: ProviderRoutingError) -> ApiError {
    match error {
        ProviderRoutingError::UnsupportedModel(model) => {
            error!(
                route = "chat_completions",
                reason = "unsupported_model",
                requested_model = crate::log_redaction::requested_model(&model),
                "Unsupported completion model requested"
            );
            ApiError::BadRequest
        }
        ProviderRoutingError::NoEligibleRoute(model) => {
            error!(
                "No eligible provider route for completion model: {}",
                crate::log_redaction::model(&model)
            );
            ApiError::InternalServerError
        }
        ProviderRoutingError::CapacityUnavailable { model, retry_after } => {
            debug!(
                "All configured same-model routes are temporarily unavailable: public_model={}, retry_after_seconds={}",
                crate::log_redaction::model(&model),
                retry_after.as_secs()
            );
            ApiError::InferenceCapacity {
                status: StatusCode::SERVICE_UNAVAILABLE,
                retry_after: Some(retry_after),
                client_replay_safe: true,
            }
        }
    }
}

fn select_prepared_completion_route(
    provider_router: &ProviderRouter,
    proxy_router: &ProxyRouter,
    intent: &InferenceIntent,
    baseline_plan: Result<RoutePlan, RoutePlanningError>,
) -> Result<SelectedProviderRoute, ApiError> {
    let active = provider_router.select_active_completion_route(proxy_router, intent);
    retain_active_route_after_shadow_observation(intent, active, baseline_plan)
        .map_err(provider_routing_api_error)
}

pub(crate) async fn prepare_completion_request(
    state: &Arc<AppState>,
    user: &User,
    intent: InferenceIntent,
    routing: InferenceRoutingContext,
) -> Result<PinnedCompletionRequest, ApiError> {
    if intent.account_uuid != user.uuid {
        error!("Inference intent account did not match the authenticated user");
        return Err(ApiError::InternalServerError);
    }
    if intent.model_plan != routing.model_plan() {
        error!("Inference intent plan did not match the request-scoped routing context");
        return Err(ApiError::InternalServerError);
    }

    ensure_completion_model_access(&intent.public_model_id, intent.model_plan)?;
    ensure_model_feature_access(state, user.uuid, &intent.public_model_id).await?;
    // Helpers and re-plans retain the authenticated account and plan. Model
    // access is checked above; configured providers are selected by Router v2.
    let shadow = state
        .provider_router
        .shadow_completion_plan(&state.proxy_router, &intent);
    if let Ok(plan) = &shadow {
        let candidate_health = plan
            .eligible_routes
            .iter()
            .map(|candidate| {
                let route_key = crate::inference::RouteKey {
                    provider: candidate.provider,
                    provider_model_id: candidate.provider_model_id.clone(),
                };
                (
                    candidate.provider.as_str(),
                    candidate.provider_model_id.as_str(),
                    state.provider_router.shadow_health_snapshot(&route_key),
                )
            })
            .collect::<Vec<_>>();
        debug!(
            "Shadow route health remained observational: public_model={}, routing_policy_version={}, candidate_health={:?}",
            intent.public_model_id,
            plan.policy_version,
            candidate_health
        );
    }
    let route = select_prepared_completion_route(
        &state.provider_router,
        &state.proxy_router,
        &intent,
        shadow,
    )?;

    debug!(
        "Pinned inference route: routing_mode=V2, selection_mode={:?}, auto={}, surface={:?}, workload={:?}, requested_model={}, preferred_model={}, public_model={}, auto_model_reason={:?}, provider={}, provider_model={}, bucket={:?}, source={:?}",
        intent.selection_mode,
        intent.selection_mode.is_auto(),
        intent.surface,
        intent.workload_class,
        crate::log_redaction::model(&intent.requested_model_id),
        intent.preferred_model_id(),
        route.public_model_id,
        intent.auto_model_reason().map(|reason| reason.as_str()),
        route.provider.as_str(),
        route.provider_model_id,
        route.bucket,
        route.selection_source
    );

    Ok(PinnedCompletionRequest::new(intent, route))
}

pub(crate) fn probe_api_error(retry_after: Duration) -> ApiError {
    ApiError::InferenceCapacity {
        status: StatusCode::SERVICE_UNAVAILABLE,
        retry_after: Some(retry_after),
        // The owning API surface promotes this only when its complete logical
        // request is still known to be replay-safe.
        client_replay_safe: false,
    }
}

fn replan_completion_route_excluding(
    provider_router: &ProviderRouter,
    proxy_router: &ProxyRouter,
    pinned: &PinnedCompletionRequest,
    excluded_routes: &mut HashSet<crate::inference::RouteKey>,
) -> Result<SelectedProviderRoute, ApiError> {
    loop {
        let route = provider_router
            .select_active_completion_route_excluding(proxy_router, &pinned.intent, excluded_routes)
            .map_err(provider_routing_api_error)?;

        // Auto model selection is finalized during request preparation, before
        // Responses builds model-specific context. A lost probe claim may move
        // the first turn to another provider, but never to another public model.
        if route.public_model_id == pinned.route.public_model_id {
            return Ok(route);
        }
        excluded_routes.insert(route.identity().route_key());
    }
}

#[derive(Debug)]
struct ClaimedProviderTurn {
    route: SelectedProviderRoute,
    probe: Option<ProbeLease>,
}

fn claim_finalized_completion_turn(
    provider_router: &ProviderRouter,
    pinned: &PinnedCompletionRequest,
    route: &SelectedProviderRoute,
) -> Result<ClaimedProviderTurn, ApiError> {
    let route_key = route.identity().route_key();
    match provider_router.try_claim_probe(&route_key) {
        ProbeClaimResult::Ready(probe) => Ok(ClaimedProviderTurn {
            route: route.clone(),
            probe,
        }),
        ProbeClaimResult::Rejected {
            reason,
            retry_after,
        } => {
            debug!(
                "Pinned inference route unavailable before send: public_model={}, provider={}, provider_model={}, reason={:?}",
                crate::log_redaction::model(pinned.public_model_id()),
                route.provider.as_str(),
                route.provider_model_id,
                reason
            );
            Err(probe_api_error(retry_after))
        }
    }
}

/// Atomically claims any expired health gates immediately before every provider
/// send. Losing a first-turn claim may replan only to another provider for the
/// already-prepared public model. Later Responses tool turns stay pinned to
/// the finalized route and fail locally instead of switching providers.
fn claim_completion_turn(
    provider_router: &ProviderRouter,
    proxy_router: &ProxyRouter,
    pinned: &PinnedCompletionRequest,
) -> Result<ClaimedProviderTurn, ApiError> {
    if let Some(route) = pinned.finalized_route.get() {
        return claim_finalized_completion_turn(provider_router, pinned, route);
    }

    let mut excluded_routes = HashSet::new();
    let mut route = pinned.route.clone();
    loop {
        let route_key = route.identity().route_key();
        let probe = match provider_router.try_claim_probe(&route_key) {
            ProbeClaimResult::Ready(probe) => probe,
            ProbeClaimResult::Rejected {
                reason,
                retry_after,
            } => {
                debug!(
                    "Inference route lost half-open claim before send: provider={}, provider_model={}, reason={:?}",
                    route.provider.as_str(),
                    route.provider_model_id,
                    reason
                );
                let local_error = probe_api_error(retry_after);
                excluded_routes.insert(route_key);
                route = match replan_completion_route_excluding(
                    provider_router,
                    proxy_router,
                    pinned,
                    &mut excluded_routes,
                ) {
                    Ok(replanned) => replanned,
                    Err(_) => return Err(local_error),
                };
                continue;
            }
        };

        if pinned.finalize_route(route.clone()) {
            return Ok(ClaimedProviderTurn { route, probe });
        }

        // Pinned turns are serialized today. If that invariant changes, release
        // this speculative claim and use the route already finalized by the
        // concurrent first turn without sending a second half-open probe.
        drop(probe);
        let route = pinned
            .finalized_route
            .get()
            .expect("failed OnceLock set means another route was finalized");
        return claim_finalized_completion_turn(provider_router, pinned, route);
    }
}

/// Remembers the route once the provider has accepted the request, which is
/// when its prompt cache is warmed for this account. A route whose send never
/// starts earns no memory.
fn remember_started_route(
    provider_router: &ProviderRouter,
    pinned: &PinnedCompletionRequest,
    route: &SelectedProviderRoute,
) {
    // A thinking-off compatibility redirect must not overwrite the account's
    // sticky `auto:quick` choice for normal Quick requests.
    if pinned.intent.auto_model_reason() == Some(AutoModelReason::ThinkingOffCompatibility) {
        return;
    }
    provider_router.remember_route(&pinned.intent, route);
}

/// Ensures cancellation or panic cannot make an in-flight attempt disappear
/// from the terminal observation stream. Cancellation is neutral unless error
/// headers have already established a provider failure; either is recorded once.
struct AttemptObservationGuard {
    attempt: InferenceAttempt,
    provider_router: Arc<ProviderRouter>,
    stage: AttemptStage,
    probe: Option<ProbeLease>,
    known_failure: Option<AttemptFailure>,
    armed: bool,
}

impl AttemptObservationGuard {
    #[cfg(test)]
    fn new(
        attempt: InferenceAttempt,
        provider_router: Arc<ProviderRouter>,
        stage: AttemptStage,
    ) -> Self {
        Self::new_with_probe(attempt, provider_router, stage, None)
    }

    fn new_with_probe(
        attempt: InferenceAttempt,
        provider_router: Arc<ProviderRouter>,
        stage: AttemptStage,
        probe: Option<ProbeLease>,
    ) -> Self {
        Self {
            attempt,
            provider_router,
            stage,
            probe,
            known_failure: None,
            armed: true,
        }
    }

    fn attempt(&self) -> &InferenceAttempt {
        &self.attempt
    }

    fn set_stage(&mut self, stage: AttemptStage) {
        self.stage = stage;
    }

    fn retain_known_upstream_failure(&mut self, upstream: &UpstreamProviderError) {
        // Diagnostic collection may suspend after error headers. Cancellation
        // must preserve that known provider outcome instead of making it neutral.
        self.known_failure = Some(attempt_failure_from_provider_error(
            &ProviderRequestError::Upstream(upstream.clone()),
        ));
    }

    fn disarm(&mut self) {
        self.armed = false;
    }

    fn record_terminal(&mut self, terminal: &AttemptTerminal) {
        debug_assert_eq!(terminal.attempt(), &self.attempt);
        record_attempt_terminal_with_probe(
            &self.provider_router,
            terminal,
            ShadowObservationMode::Update,
            self.probe.take(),
        );
        self.disarm();
    }

    fn cancellation_terminal(&self) -> AttemptTerminal {
        AttemptTerminal::Failed {
            attempt: self.attempt.clone(),
            failure: self.known_failure.clone().unwrap_or_else(|| {
                AttemptFailure::new(
                    AttemptFailureKind::ConsumerDropped,
                    self.stage,
                    ReplaySafety::NotProvenPreAcceptance,
                )
            }),
        }
    }
}

impl Drop for AttemptObservationGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }

        let terminal = self.cancellation_terminal();
        record_attempt_terminal_with_probe(
            &self.provider_router,
            &terminal,
            ShadowObservationMode::Update,
            self.probe.take(),
        );
        warn!(
            "Inference attempt finalized on guard drop: request_id={}, execution_id={}, attempt_id={}, stage={:?}, known_provider_failure={}",
            self.attempt.request_id,
            self.attempt.execution_id,
            self.attempt.attempt_id,
            self.stage,
            self.known_failure.is_some()
        );
    }
}

#[cfg(test)]
async fn await_attempt_result<T>(
    terminal_guard: AttemptObservationGuard,
    future: impl std::future::Future<Output = T>,
) -> (T, AttemptObservationGuard) {
    let result = future.await;
    (result, terminal_guard)
}

/// A provider response whose HTTP success status has been observed, but whose
/// body has not yet been consumed. Responses holds this value only across its
/// persistence boundary so a capacity rejection can still be returned as an
/// ordinary HTTP error without committing conversation state.
pub(crate) struct StartedCompletion {
    response: Option<ProviderResponse>,
    successful_provider: String,
    attempt: InferenceAttempt,
    terminal_guard: Option<AttemptObservationGuard>,
    response_model_id: String,
    is_streaming: bool,
    public_stream_usage_mode: PublicStreamUsageMode,
    fallback_prompt_tokens: i32,
    billing_context: BillingContext,
    non_streaming_body_limit: Option<usize>,
    stream_frame_limit: Option<usize>,
    response_execution: Option<ResponseExecution>,
    response_execution_guard: Option<ResponseExecutionTaskGuard>,
}

/// Starts one model turn against a route pinned for the logical inference
/// request and returns immediately after a successful provider response start.
pub(crate) async fn start_chat_completion_response(
    state: &Arc<AppState>,
    body: Value,
    headers: &HeaderMap,
    execution: CompletionExecutionContext<'_>,
    pinned: &PinnedCompletionRequest,
) -> Result<StartedCompletion, CompletionExecutionError> {
    get_chat_completion_response_with_options(
        state,
        body,
        headers,
        execution,
        pinned,
        CompletionExecutionOptions::default(),
    )
    .await
}

/// Starts a Responses provider turn with process-local task ownership that
/// remains held across the persistence boundary and subsequent processing.
pub(crate) async fn start_chat_completion_response_for_execution(
    state: &Arc<AppState>,
    body: Value,
    headers: &HeaderMap,
    execution: CompletionExecutionContext<'_>,
    pinned: &PinnedCompletionRequest,
    response_execution: ResponseExecution,
) -> Result<StartedCompletion, CompletionExecutionError> {
    let execution = execution.with_response_execution(response_execution)?;
    get_chat_completion_response_with_options(
        state,
        body,
        headers,
        execution,
        pinned,
        CompletionExecutionOptions::default(),
    )
    .await
}

/// Run an entitled internal completion with a bounded non-streaming body or
/// streaming frame. A streaming consumer separately bounds retained output.
/// Provider selection follows the request's ordinary routing policy; plan
/// checks, provider-managed fields, and billing are shared with other completions.
pub(crate) async fn get_bounded_chat_completion_response(
    state: &Arc<AppState>,
    user: &User,
    body: Value,
    headers: &HeaderMap,
    execution: CompletionExecutionContext<'_>,
) -> Result<CompletionStream, CompletionExecutionError> {
    let routing = execution.routing;
    let public_model_id = body
        .get("model")
        .and_then(Value::as_str)
        .ok_or(CompletionExecutionError::Request(ApiError::BadRequest))?
        .to_string();
    let intent = InferenceIntent::new(
        user.uuid,
        public_model_id.clone(),
        public_model_id,
        routing.model_plan(),
        InferenceSurface::Internal,
        WorkloadClass::Interactive,
    );
    let pinned = prepare_completion_request(state, user, intent, routing)
        .await
        .map_err(|error| {
            error!("Failed to prepare bounded internal completion route: {error:?}");
            CompletionExecutionError::Request(ApiError::ServiceUnavailable)
        })?;

    let started = get_chat_completion_response_with_options(
        state,
        body,
        headers,
        execution,
        &pinned,
        CompletionExecutionOptions {
            non_streaming_body_limit: Some(MAX_BOUNDED_PROVIDER_RESPONSE_BYTES),
            stream_frame_limit: Some(MAX_BOUNDED_PROVIDER_RESPONSE_BYTES),
        },
    )
    .await?;
    finish_started_completion(state, user, started).await
}

/// A bounded internal completion owned by the same durable Responses execution.
/// This shares provider routing, attestation and usage publication with ordinary
/// helpers while preserving cancellation/task ownership across context compaction.
pub(crate) async fn get_bounded_chat_completion_response_for_execution(
    state: &Arc<AppState>,
    user: &User,
    body: Value,
    headers: &HeaderMap,
    execution: CompletionExecutionContext<'_>,
    response_execution: ResponseExecution,
) -> Result<CompletionStream, CompletionExecutionError> {
    let execution = execution.with_response_execution(response_execution)?;
    get_bounded_chat_completion_response(state, user, body, headers, execution).await
}

struct CompletionExecutionOptions {
    non_streaming_body_limit: Option<usize>,
    stream_frame_limit: Option<usize>,
}

impl Default for CompletionExecutionOptions {
    fn default() -> Self {
        Self {
            non_streaming_body_limit: Some(MAX_NON_STREAMING_COMPLETION_RESPONSE_BYTES),
            stream_frame_limit: None,
        }
    }
}

/// Emit the route that actually won the send-time claim, not the provisional
/// preparation choice. IDs join this decision to provider starts/terminals;
/// it does not imply a successful fallback or client receipt.
fn log_selected_inference_route(pinned: &PinnedCompletionRequest, attempt: &InferenceAttempt) {
    let auto_reason = pinned.intent.auto_model_reason();
    if !matches!(
        auto_reason,
        Some(AutoModelReason::RetainedHealthyChoice | AutoModelReason::HealthFallback)
    ) && !matches!(
        attempt.route.selection_source,
        RouteSelectionSource::Sticky | RouteSelectionSource::Fallback
    ) {
        return;
    }
    info!(
        "Inference routing decision: request_id={}, execution_id={}, attempt_id={}, routing_mode=V2, selection_mode={:?}, surface={:?}, workload={:?}, preferred_model={}, public_model={}, provider={}, provider_model={}, auto_model_reason={:?}, source={:?}, routing_policy_version={}, auto_model_policy_version={:?}, auto_rejected={:?}",
        attempt.request_id,
        attempt.execution_id,
        attempt.attempt_id,
        pinned.intent.selection_mode,
        pinned.intent.surface,
        pinned.intent.workload_class,
        pinned.intent.preferred_model_id(),
        attempt.route.public_model_id,
        attempt.route.provider.as_str(),
        attempt.route.provider_model_id,
        auto_reason.map(|reason| reason.as_str()),
        attempt.route.selection_source,
        if PROVIDER_REGISTRY
            .completion_model(&pinned.intent.public_model_id)
            .is_some_and(|model| model.routes.iter().any(|route| route.provider.is_maple()))
        { MAPLE_ROUTING_POLICY_VERSION } else { SHADOW_ROUTING_POLICY_VERSION },
        pinned.intent.auto_model.as_ref().map(|decision| decision.policy_version),
        pinned.intent.auto_model.as_ref().map(|decision| decision.rejected.as_slice()).unwrap_or_default(),
    );
}

async fn get_chat_completion_response_with_options(
    state: &Arc<AppState>,
    body: Value,
    headers: &HeaderMap,
    execution: CompletionExecutionContext<'_>,
    pinned: &PinnedCompletionRequest,
    options: CompletionExecutionOptions,
) -> Result<StartedCompletion, CompletionExecutionError> {
    let CompletionExecutionContext {
        mut billing,
        routing,
        cache,
        dp_conversation_id,
        response_execution,
        response_execution_guard,
    } = execution;
    if routing.model_plan() != pinned.intent.model_plan {
        error!("Completion policy did not match its pinned inference route");
        return Err(ApiError::InternalServerError.into());
    }
    let billing_context = &mut billing;
    let cache_policy = cache;
    if body.is_null() || body.as_object().is_none_or(|obj| obj.is_empty()) {
        error!("Request body is empty or invalid");
        return Err(ApiError::BadRequest.into());
    }

    let mut modified_body = body
        .as_object()
        .ok_or_else(|| {
            error!("Request body is not a JSON object");
            ApiError::BadRequest
        })?
        .clone();

    // Strictly parse `stream` as a JSON boolean (default false if omitted) so
    // non-boolean values like `"true"` or `1` can never cause streaming/non-streaming
    // parser confusion against vLLM Pydantic coercion.
    let is_streaming = request_policy::parse_strict_stream_flag(&modified_body)
        .map_err(CompletionExecutionError::from)?;
    let public_stream_usage_mode = PublicStreamUsageMode::from_request_body(&modified_body);
    let estimated_prompt_tokens = estimate_fallback_prompt_tokens(&modified_body);
    let fallback_prompt_tokens = if is_streaming {
        estimated_prompt_tokens
    } else {
        0
    };

    let body_model_name = modified_body
        .get("model")
        .and_then(|m| m.as_str())
        .ok_or_else(|| {
            error!("Model not specified in request");
            ApiError::BadRequest
        })?
        .to_string();

    if body_model_name != pinned.public_model_id() {
        error!(
            "Prepared inference model did not match execution body: request_id={}, preferred_model={}, prepared_model={}, body_model={}",
            pinned.intent.request_id,
            pinned.intent.public_model_id,
            pinned.public_model_id(),
            crate::log_redaction::model(&body_model_name)
        );
        return Err(ApiError::InternalServerError.into());
    }

    ensure_completion_model_access(pinned.public_model_id(), pinned.intent.model_plan)?;
    let ClaimedProviderTurn {
        route: selected_route,
        probe,
    } = claim_completion_turn(&state.provider_router, &state.proxy_router, pinned)
        .map_err(CompletionExecutionError::from)?;
    if selected_route.public_model_id != body_model_name {
        error!(
            "Probe recovery changed the prepared public model: request_id={}, prepared_model={}, selected_model={}",
            pinned.intent.request_id,
            crate::log_redaction::model(&body_model_name),
            selected_route.public_model_id
        );
        drop(probe);
        return Err(CompletionExecutionError::Request(
            ApiError::InternalServerError,
        ));
    }
    ensure_completion_model_access(&selected_route.public_model_id, pinned.intent.model_plan)?;
    let route_identity = selected_route.identity();
    let execution = pinned.begin_execution();
    modified_body.insert(
        "model".to_string(),
        json!(selected_route.provider_model_id.clone()),
    );
    apply_provider_managed_request_fields(
        &mut modified_body,
        selected_route.provider.family_name(),
        cache_policy,
    );
    billing_context.model_name = selected_route.public_model_id.clone();

    // Prepare one logical model-turn execution. The provider transport may
    // report more than one attempt when Tinfoil safely refreshes a stale
    // attested route after a proven pre-connect failure.
    info!(
        "Sending inference execution: request_id={}, execution_id={}, routing_mode=V2, public_model={}, provider_model={}, provider={}",
        execution.request_id,
        execution.execution_id,
        selected_route.public_model_id,
        selected_route.provider_model_id,
        selected_route.provider.as_str()
    );

    let (response, successful_provider, attempt, terminal_guard) = {
        let mut request_body = modified_body.clone();
        let proxy_config = selected_route.proxy.clone();

        ensure_stream_usage(&mut request_body);
        request_policy::apply_effective_output_token_cap(
            &mut request_body,
            &selected_route.public_model_id,
            estimated_prompt_tokens,
        );

        let mut request_body_value = Value::Object(request_body);
        request_policy::strip_caller_identifiers_across_providers(&mut request_body_value);
        let data_parallel_rank = match selected_route.provider {
            ProviderId::Maple(instance) => {
                crate::maple_inference::sanitize_completion_request(&mut request_body_value);
                crate::maple_inference::select_data_parallel_rank(
                    instance,
                    state.maple_dp_rank_hmac_key(),
                    pinned.intent.account_uuid,
                    pinned.intent.surface,
                    pinned.intent.workload_class,
                    dp_conversation_id,
                    &request_body_value,
                )
            }
            _ => None,
        };
        let attempt = execution.begin_attempt(route_identity.clone());
        let mut terminal_guard = AttemptObservationGuard::new_with_probe(
            attempt.clone(),
            Arc::clone(&state.provider_router),
            AttemptStage::BeforeSend,
            probe,
        );
        let request_body_json = match serde_json::to_string(&request_body_value) {
            Ok(json) => json,
            Err(error) => {
                let failure = AttemptFailure::new(
                    AttemptFailureKind::RequestBuild,
                    AttemptStage::BeforeSend,
                    ReplaySafety::ProvenPreAcceptance,
                );
                error!(
                    "Failed to serialize inference request: request_id={}, execution_id={}, attempt_id={}, error={:?}",
                    attempt.request_id, attempt.execution_id, attempt.attempt_id, error
                );
                let terminal = AttemptTerminal::Failed { attempt, failure };
                terminal_guard.record_terminal(&terminal);
                return Err(CompletionExecutionError::Attempt {
                    terminal,
                    public_error: ApiError::InternalServerError,
                });
            }
        };
        debug!(
            "Completion request metadata before provider call: provider={}, model={}, metadata={:?}",
            proxy_config.provider_name,
            selected_route.provider_model_id,
            CompletionRequestLogMetadata::from_body(&request_body_value, request_body_json.len())
        );

        log_selected_inference_route(pinned, &attempt);
        terminal_guard.set_stage(AttemptStage::AwaitingResponse);
        let ProviderSendTrace {
            prior_failures,
            result,
        } = try_provider_observing(
            &state.provider_client,
            &proxy_config,
            request_body_json,
            headers,
            data_parallel_rank,
            chat_completion_response_start_timeout(is_streaming),
            |upstream| terminal_guard.retain_known_upstream_failure(upstream),
        )
        .await;

        let _recovered_terminals = terminalize_recovered_provider_failures(
            &state.provider_router,
            execution,
            &route_identity,
            prior_failures,
        );

        let attempt = terminal_guard.attempt().clone();
        match result {
            Ok(response) => {
                record_attempt_outcome(
                    &state.provider_router,
                    &AttemptOutcome::ResponseStarted {
                        attempt: attempt.clone(),
                        status: response.status_code(),
                    },
                    ShadowObservationMode::Update,
                );
                remember_started_route(&state.provider_router, pinned, &selected_route);
                info!(
                    "Inference response started: request_id={}, execution_id={}, attempt_id={}",
                    attempt.request_id, attempt.execution_id, attempt.attempt_id
                );
                terminal_guard.set_stage(AttemptStage::ResponseBody);
                (
                    response,
                    selected_route.provider.family_name().to_string(),
                    attempt,
                    terminal_guard,
                )
            }
            Err(err) => {
                let failure =
                    classify_completion_provider_error(&err, is_streaming, pinned.intent.surface);
                error!(
                    "Completion provider attempt failed: request_id={}, execution_id={}, attempt_id={}, kind={:?}, stage={:?}",
                    attempt.request_id,
                    attempt.execution_id,
                    attempt.attempt_id,
                    failure.kind,
                    failure.stage
                );
                let public_error = public_completion_error(&err, &failure);
                let terminal = AttemptTerminal::Failed { attempt, failure };
                terminal_guard.record_terminal(&terminal);
                return Err(CompletionExecutionError::Attempt {
                    terminal,
                    public_error,
                });
            }
        }
    };

    debug!(
        "Successfully received response from provider: {}",
        successful_provider
    );

    Ok(StartedCompletion {
        response: Some(response),
        successful_provider,
        attempt,
        terminal_guard: Some(terminal_guard),
        response_model_id: selected_route.response_model_id,
        is_streaming,
        public_stream_usage_mode,
        fallback_prompt_tokens,
        billing_context: billing,
        non_streaming_body_limit: options.non_streaming_body_limit,
        stream_frame_limit: options.stream_frame_limit,
        response_execution,
        response_execution_guard,
    })
}

/// Consumes a successfully started provider response. Billing remains internal
/// until the usage-settlement stack separates the recorder.
pub(crate) async fn finish_started_completion(
    state: &Arc<AppState>,
    user: &User,
    mut started: StartedCompletion,
) -> Result<CompletionStream, CompletionExecutionError> {
    let response = started
        .response
        .take()
        .expect("started completion response can only be consumed once");
    let mut terminal_guard = started
        .terminal_guard
        .take()
        .expect("started completion terminal guard can only be consumed once");
    let successful_provider = started.successful_provider.clone();
    let attempt = started.attempt.clone();
    let response_model_id = started.response_model_id.clone();
    let is_streaming = started.is_streaming;
    let public_stream_usage_mode = started.public_stream_usage_mode;
    let fallback_prompt_tokens = started.fallback_prompt_tokens;
    let billing_context = started.billing_context.clone();
    let non_streaming_body_limit = started.non_streaming_body_limit;
    let stream_frame_limit = started.stream_frame_limit;
    let response_execution = started.response_execution.take();
    let response_execution_guard = started.response_execution_guard.take();

    // NOW: Process the response internally and handle billing
    if !is_streaming {
        // NON-STREAMING: Simple case
        debug!("Processing non-streaming response with internal billing");
        // The request's streaming fields are forwarded unchanged, but this
        // encrypted endpoint currently buffers one byte-exact response carrier.
        let response_json = match read_non_streaming_completion_response(
            response,
            &response_model_id,
            &attempt,
            non_streaming_body_limit,
        )
        .await
        {
            Ok(response_json) => response_json,
            Err(failure) => {
                let public_error =
                    super::provider_error::PublicProviderError::from_failure(&failure)
                        .map(ApiError::InferenceProvider)
                        .unwrap_or(ApiError::InternalServerError);
                let terminal = AttemptTerminal::Failed {
                    attempt: attempt.clone(),
                    failure,
                };
                terminal_guard.record_terminal(&terminal);
                return Err(CompletionExecutionError::Attempt {
                    terminal,
                    public_error,
                });
            }
        };

        let terminal = AttemptTerminal::Completed {
            attempt: attempt.clone(),
            evidence: CompletionEvidence::NonStreamingResponse,
        };
        terminal_guard.record_terminal(&terminal);

        // ✅ Handle billing HERE, inside completions API
        if let Some(usage) = extract_usage(&response_json) {
            publish_usage_event_internal(
                state,
                user,
                &billing_context,
                usage,
                &successful_provider,
            )
            .await;
        }

        // Return the full response as a single chunk
        let (tx, rx) = mpsc::channel(2); // Need space for FullResponse + terminal
        let _ = tx.send(CompletionChunk::FullResponse(response_json)).await;
        let _ = tx.send(CompletionChunk::Terminal(terminal)).await;

        return Ok(CompletionStream {
            stream: rx,
            metadata: CompletionMetadata {
                provider_name: successful_provider,
                model_name: billing_context.model_name.clone(),
                is_streaming: false,
                attempt,
            },
        });
    }

    // STREAMING: Complex case - spawn internal processor
    debug!("Processing streaming response with internal billing");
    // Bounded helpers consume continuously and need no large queue of retained
    // reasoning frames. Keep their retained upstream data small independently
    // of the eventual visible summary; ordinary streams keep their capacity.
    let (tx_consumer, rx_consumer) =
        mpsc::channel(if stream_frame_limit.is_some() { 2 } else { 100 });

    // Spawn INTERNAL task that handles billing
    let state_clone = state.clone();
    let user_clone = user.clone();
    let billing_ctx = billing_context.clone();
    let provider = successful_provider.clone();
    let stream_attempt = attempt.clone();
    terminal_guard.set_stage(AttemptStage::Stream);

    tokio::spawn(async move {
        let _response_execution_guard = response_execution_guard;
        let result = process_completion_stream_with_options(
            response,
            &response_model_id,
            stream_attempt,
            &tx_consumer,
            Duration::from_secs(STREAM_CHUNK_TIMEOUT_SECS),
            response_execution.as_ref(),
            stream_frame_limit,
            fallback_prompt_tokens,
            public_stream_usage_mode,
        )
        .await;
        let terminal = result.terminal.clone();
        terminal_guard.record_terminal(&terminal);
        publish_stream_usage(
            result.usage,
            result.finalization,
            &state_clone,
            &user_clone,
            &billing_ctx,
            &provider,
            &tx_consumer,
        )
        .await;
        if result.finalization.is_consumer_termination() {
            let _ = tx_consumer.try_send(CompletionChunk::Terminal(terminal));
        } else {
            let _ = tx_consumer.send(CompletionChunk::Terminal(terminal)).await;
        }
    });

    Ok(CompletionStream {
        stream: rx_consumer,
        metadata: CompletionMetadata {
            provider_name: successful_provider,
            model_name: billing_context.model_name.clone(),
            is_streaming: true,
            attempt,
        },
    })
}

/// Executes one complete model turn. Responses uses the split start/finish
/// functions so only the first response headers cross its persistence seam.
pub(crate) async fn get_chat_completion_response(
    state: &Arc<AppState>,
    user: &User,
    body: Value,
    headers: &HeaderMap,
    execution: CompletionExecutionContext<'_>,
    pinned: &PinnedCompletionRequest,
) -> Result<CompletionStream, CompletionExecutionError> {
    let started = start_chat_completion_response(state, body, headers, execution, pinned).await?;
    finish_started_completion(state, user, started).await
}

pub(crate) fn ensure_completion_model_access(
    model_name: &str,
    model_plan: ModelPlan,
) -> Result<(), ApiError> {
    if !model_plan.allows_model(model_name) {
        error!(
            "Paid completion model requested without entitlement: {}",
            crate::log_redaction::model(model_name)
        );
        return Err(ApiError::ModelNotAvailableOnPlan);
    }

    Ok(())
}

/// Only the experimental Fast-tier model depends on flags. A denied or
/// unavailable flag never permits provider work, and unrelated completions
/// avoid that service.
pub(crate) async fn ensure_model_feature_access(
    state: &AppState,
    account_uuid: Uuid,
    model: &str,
) -> Result<(), ApiError> {
    ensure_model_feature_access_with(
        model,
        state.is_feature_enabled(
            account_uuid,
            crate::os_flags::DEEPSEEK_1214_FAST_FEATURE_FLAG_KEY,
        ),
    )
    .await
}

async fn ensure_model_feature_access_with(
    model: &str,
    enabled: impl std::future::Future<Output = bool>,
) -> Result<(), ApiError> {
    if model != crate::model_config::DEEPSEEK_V4_1_FLASH_1214_FAST_MODEL_ID {
        return Ok(());
    }
    if !enabled.await {
        return Err(ApiError::ModelNotAvailable);
    }
    Ok(())
}

// ============================================================================
// Centralized Billing Architecture - Internal Functions
// ============================================================================

/// Helper to extract usage from response JSON
pub(crate) fn extract_usage(json: &Value) -> Option<CompletionUsage> {
    let observed = extract_usage_observation(json)?;
    let prompt_tokens = observed.prompt_tokens.unwrap_or(0);

    Some(CompletionUsage {
        prompt_tokens,
        completion_tokens: observed.completion_tokens.unwrap_or(0),
        cached_prompt_tokens: observed
            .cached_prompt_tokens
            .map(|tokens| tokens.min(prompt_tokens)),
    })
}

fn extract_usage_observation(json: &Value) -> Option<CompletionUsageObservation> {
    let usage_json = json.get("usage")?.as_object()?;
    let prompt_tokens = usage_json
        .get("prompt_tokens")
        .and_then(|v| v.as_i64())
        .filter(|tokens| *tokens >= 0)
        .map(|tokens| tokens.min(i32::MAX as i64) as i32);

    let cached_prompt_tokens = usage_json
        .get("prompt_tokens_details")
        .and_then(|details| details.get("cached_tokens"))
        .and_then(|v| v.as_i64())
        .filter(|tokens| *tokens >= 0)
        .map(|tokens| tokens.min(i32::MAX as i64) as i32);

    Some(CompletionUsageObservation {
        prompt_tokens,
        completion_tokens: usage_json
            .get("completion_tokens")
            .and_then(|v| v.as_i64())
            .filter(|tokens| *tokens >= 0)
            .map(|tokens| tokens.min(i32::MAX as i64) as i32),
        cached_prompt_tokens,
    })
}

fn ensure_stream_usage(body: &mut serde_json::Map<String, Value>) {
    let is_streaming = body
        .get("stream")
        .and_then(|stream| stream.as_bool())
        .unwrap_or(false);

    if !is_streaming {
        return;
    }

    match body.entry("stream_options".to_string()) {
        serde_json::map::Entry::Occupied(mut entry) => {
            if let Some(options) = entry.get_mut().as_object_mut() {
                options.insert("include_usage".to_string(), json!(true));
                options.insert("continuous_usage_stats".to_string(), json!(true));
            } else {
                entry.insert(json!({
                    "include_usage": true,
                    "continuous_usage_stats": true
                }));
            }
        }
        serde_json::map::Entry::Vacant(entry) => {
            entry.insert(json!({
                "include_usage": true,
                "continuous_usage_stats": true
            }));
        }
    }
}

pub(crate) fn apply_provider_managed_request_fields(
    body: &mut serde_json::Map<String, Value>,
    provider_name: &str,
    cache_policy: &CompletionCachePolicy,
) {
    let CompletionCachePolicy(namespaces) = cache_policy;
    if body.remove(PROVIDER_MANAGED_CACHE_SALT_FIELD).is_some() {
        debug!("Stripped provider-managed completion request field: cache_salt");
    }

    let replaced_user_cache_secret = body
        .remove(PROVIDER_MANAGED_USER_CACHE_SECRET_FIELD)
        .is_some();

    if provider_name == ProviderId::Tinfoil.as_str() {
        body.insert(
            PROVIDER_MANAGED_USER_CACHE_SECRET_FIELD.to_string(),
            json!(namespaces.tinfoil_user_cache_secret()),
        );
        if replaced_user_cache_secret {
            debug!("Replaced provider-managed completion request field: user_cache_secret");
        }
    } else if replaced_user_cache_secret {
        debug!("Stripped provider-managed completion request field: user_cache_secret");
    }

    let cache_salt = match provider_name {
        // Direct vLLM consumes cache_salt. user_cache_secret is translated only
        // by Tinfoil's shared router, which this endpoint deliberately bypasses.
        "maple" => Some(namespaces.maple_user_cache_secret()),
        "continuum" => Some(namespaces.continuum_cache_salt()),
        _ => None,
    };
    if let Some(cache_salt) = cache_salt {
        body.insert(
            PROVIDER_MANAGED_CACHE_SALT_FIELD.to_string(),
            json!(cache_salt),
        );
    }
}

/// A finish reason marks model completion, but providers may send a richer
/// usage-only frame after it and before the SSE [DONE] marker.
fn has_finish_reason(json: &Value) -> bool {
    if let Some(choices) = json.get("choices").and_then(|c| c.as_array()) {
        for choice in choices {
            if let Some(finish_reason) = choice.get("finish_reason") {
                // finish_reason is present and not null
                if !finish_reason.is_null() {
                    return true;
                }
            }
        }
    }
    false
}

/// Records enough terminal evidence to safely fall back when a provider omits
/// [DONE]. This does not imply that no additional usage frame can follow.
fn has_terminal_stream_signal(json: &Value) -> bool {
    if has_finish_reason(json) {
        return true;
    }

    json.get("choices")
        .and_then(|choices| choices.as_array())
        .is_some_and(|choices| choices.is_empty())
}

/// Make a provider's completion payload (a full response or one stream chunk)
/// look the same on every route: the public model id and one reasoning field.
fn canonicalize_completion_response(json: &mut Value, response_model_id: &str) {
    canonicalize_response_model(json, response_model_id);
    canonicalize_reasoning_field(json);
}

fn canonicalize_response_model(json: &mut Value, response_model_id: &str) {
    if let Some(model_value) = json.get_mut("model") {
        if model_value.as_str().is_some() {
            *model_value = json!(response_model_id);
        }
    }
}

/// Reasoning text is published in `reasoning`, the field vLLM emits. The
/// Continuum proxy also copies it into the deprecated `reasoning_content`,
/// which Tinfoil routes never send; drop the copy so clients see one field on
/// every route and can never concatenate the two. Should a route ever send
/// only the old name, its text is moved to `reasoning` instead.
fn canonicalize_reasoning_field(json: &mut Value) {
    let Some(choices) = json.get_mut("choices").and_then(Value::as_array_mut) else {
        return;
    };
    for choice in choices {
        for part in ["message", "delta"] {
            let Some(object) = choice.get_mut(part).and_then(Value::as_object_mut) else {
                continue;
            };
            let Some(legacy) = object.remove("reasoning_content") else {
                continue;
            };
            if !legacy.is_null() && object.get("reasoning").is_none_or(Value::is_null) {
                object.insert("reasoning".to_string(), legacy);
            }
        }
    }
}

/// Returns the joined data payload of the next complete SSE frame.
///
/// Buffering bytes until the frame boundary avoids corrupting a UTF-8 code
/// point when the network splits it across chunks.
fn extract_sse_frame(buffer: &mut Vec<u8>) -> Option<Vec<u8>> {
    loop {
        let (frame_end, delimiter_len) = find_sse_frame_boundary(buffer)?;
        let frame = buffer[..frame_end].to_vec();
        buffer.drain(..frame_end + delimiter_len);

        if frame.iter().all(|byte| byte.is_ascii_whitespace()) {
            continue;
        }

        let mut data = Vec::new();
        for line in frame.split(|byte| *byte == b'\n') {
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let Some(value) = line.strip_prefix(b"data:") else {
                continue;
            };
            let value = value.strip_prefix(b" ").unwrap_or(value);
            if !data.is_empty() {
                data.push(b'\n');
            }
            data.extend_from_slice(value);
        }

        if !data.is_empty() {
            return Some(data);
        }
    }
}

fn find_sse_frame_boundary(buffer: &[u8]) -> Option<(usize, usize)> {
    let lf = buffer.windows(2).position(|window| window == b"\n\n");
    let crlf = buffer.windows(4).position(|window| window == b"\r\n\r\n");

    match (lf, crlf) {
        (Some(lf), Some(crlf)) if lf < crlf => Some((lf, 2)),
        (Some(_), Some(crlf)) | (None, Some(crlf)) => Some((crlf, 4)),
        (Some(lf), None) => Some((lf, 2)),
        (None, None) => None,
    }
}

fn usage_model_label(model: &str) -> &str {
    if EMBEDDING_MODELS.contains(&model) {
        model
    } else {
        crate::log_redaction::model(model)
    }
}

fn log_completion_usage(
    model: &str,
    provider_name: &str,
    usage: &CompletionUsage,
    total_cost: &BigDecimal,
) {
    info!(
        "Chat completion usage: model={}, provider={}, prompt_tokens={}, cached_prompt_tokens={}, completion_tokens={}, total_tokens={}, estimated_cost={}",
        usage_model_label(model),
        provider_name,
        usage.prompt_tokens,
        usage.cached_prompt_tokens.unwrap_or(0),
        usage.completion_tokens,
        i64::from(usage.prompt_tokens) + i64::from(usage.completion_tokens),
        total_cost
    );
}

/// Internal billing function. Its only callers are this module and the System One
/// handler (`web::system_one`), which publishes usage through it for every upstream
/// request; keep billing confined to those two call sites.
/// This function publishes usage events to both the database and SQS
pub(crate) async fn publish_usage_event_internal(
    state: &Arc<AppState>,
    user: &User,
    billing_context: &BillingContext,
    usage: CompletionUsage,
    provider_name: &str,
) {
    if usage.prompt_tokens == 0 && usage.completion_tokens == 0 {
        return;
    }

    // Local token_usage keeps the legacy rough estimate for observability.
    // The billing server recomputes authoritative provider cost from SQS tokens.
    let input_cost =
        BigDecimal::from_str("0.0000053").unwrap() * BigDecimal::from(usage.prompt_tokens);
    let output_cost =
        BigDecimal::from_str("0.0000053").unwrap() * BigDecimal::from(usage.completion_tokens);
    let total_cost = input_cost + output_cost;

    log_completion_usage(
        &billing_context.model_name,
        provider_name,
        &usage,
        &total_cost,
    );

    // Spawn background task for DB + SQS
    let state_clone = state.clone();
    let user_id = user.uuid;
    let billing_context = billing_context.clone();
    let provider_name = provider_name.to_string();

    tokio::spawn(async move {
        // Create and store token usage record
        let new_usage = NewTokenUsage::new(
            user_id,
            usage.prompt_tokens,
            usage.completion_tokens,
            total_cost.clone(),
        );

        if let Err(e) = state_clone.db.create_token_usage(new_usage) {
            error!("Failed to save token usage: {:?}", e);
        }

        let cached_input_tokens = usage.cached_prompt_tokens;

        // Post event to SQS if configured
        if let Some(publisher) = &state_clone.sqs_publisher {
            let event =
                build_usage_event(user_id, usage, total_cost, provider_name, &billing_context);

            debug!(
                "Prepared SQS usage event: provider={}, model={}, input_tokens={}, output_tokens={}, cached_input_tokens={:?}",
                event.provider_name,
                usage_model_label(&event.model_name),
                event.input_tokens,
                event.output_tokens,
                event.cached_input_tokens
            );

            match publisher.publish_event(event).await {
                Ok(_) => debug!("published usage event successfully"),
                Err(e) => error!("error publishing usage event: {e}"),
            }
        } else {
            debug!(
                "SQS publisher not configured; usage event would include cached_input_tokens={:?}",
                cached_input_tokens
            );
        }
    });
}

fn build_usage_event(
    user_id: Uuid,
    usage: CompletionUsage,
    estimated_cost: BigDecimal,
    provider_name: String,
    billing_context: &BillingContext,
) -> UsageEvent {
    UsageEvent {
        event_id: Uuid::new_v4(),
        user_id,
        input_tokens: usage.prompt_tokens,
        output_tokens: usage.completion_tokens,
        estimated_cost,
        chat_time: Utc::now(),
        is_api_request: billing_context.auth_method.is_api_key(),
        provider_name,
        model_name: billing_context.model_name.clone(),
        cached_input_tokens: usage.cached_prompt_tokens,
        client_app: billing_context.client_app,
        api_key_id: billing_context.auth_method.api_key_id(),
    }
}

/// Builds one logical SSE event. The Transport V2 gateway encrypts the whole
/// response stream, so the event data is ordinary JSON.
async fn encrypt_sse_event(
    _state: &AppState,
    _transport_session: &TransportSession,
    json: &Value,
) -> Result<Event, ApiError> {
    Ok(sse_data_event(&json.to_string()))
}

/// OpenAI-style error payload for encrypted in-stream failures. Clients
/// decrypt and JSON-parse every `data:` frame, so terminal failures must keep
/// the same object shape as non-streaming OpenAI-compatible errors.
fn completion_error_payload(message: &str) -> Value {
    json!({
        "error": {
            "message": message,
            "type": "server_error",
            "param": null,
            "code": null,
        }
    })
}

fn completion_failure_payload(failure: &AttemptFailure) -> Value {
    match super::provider_error::PublicProviderError::from_failure(failure) {
        Some(error) => json!({
            "error": {
                "message": error.message(),
                "type": error.error_type(),
                "param": null,
                "code": error.code(),
            }
        }),
        None => completion_error_payload(failure.client_message()),
    }
}

fn sse_data_event(event_data: &str) -> Event {
    Event::default().data(event_data)
}

async fn proxy_models(
    State(state): State<Arc<AppState>>,
    axum::Extension(session_id): axum::Extension<TransportSession>,
    user: Option<axum::Extension<User>>,
) -> Result<Response, ApiError> {
    let deepseek_1214_fast_enabled = match user {
        Some(axum::Extension(user)) => {
            state
                .is_feature_enabled(
                    user.uuid,
                    crate::os_flags::DEEPSEEK_1214_FAST_FEATURE_FLAG_KEY,
                )
                .await
        }
        None => false,
    };
    let proxy_config = state.proxy_router.get_completion_proxy();
    let mut models_response = if proxy_config.provider_name == "tinfoil" {
        openai_models_response_with_flags(deepseek_1214_fast_enabled)
    } else {
        fetch_provider_models(&state.provider_client, &proxy_config).await?
    };
    if let Some(models) = models_response
        .get_mut("data")
        .and_then(Value::as_array_mut)
    {
        models.retain(|model| {
            model.get("id").and_then(Value::as_str).is_none_or(|id| {
                crate::model_config::model_feature_visible(id, deepseek_1214_fast_enabled)
            })
        });
    }
    encrypt_response(&state, &session_id, &models_response).await
}

async fn fetch_provider_models(
    client: &ProviderClient,
    proxy_config: &ProxyConfig,
) -> Result<Value, ApiError> {
    let res = client
        .send(
            proxy_config,
            ProviderRequest::new(
                Method::GET,
                "/v1/models",
                Duration::from_secs(PROVIDER_RESPONSE_START_TIMEOUT_SECS),
            ),
        )
        .await
        .map_err(|e| {
            error!(
                "Failed to fetch models from provider {}: {:?}",
                proxy_config.provider_name, e
            );
            ApiError::from(e)
        })?;

    if !res.is_success() {
        let status = res.status_code();
        error!(
            "Provider {} returned non-success status for models: {}",
            proxy_config.provider_name, status
        );
        return Err(ApiError::InternalServerError);
    }

    let body_bytes = res
        .bytes_limited(MAX_MODELS_RESPONSE_BYTES)
        .await
        .map_err(|e| {
            error!("Failed to read models response body: {:?}", e);
            ApiError::InternalServerError
        })?;

    serde_json::from_slice(&body_bytes).map_err(|e| {
        error!(
            "Failed to parse models response: {}",
            crate::log_redaction::JsonErrorSummary(&e)
        );
        ApiError::InternalServerError
    })
}

async fn proxy_model_catalog(
    State(state): State<Arc<AppState>>,
    _headers: HeaderMap,
    axum::Extension(session_id): axum::Extension<TransportSession>,
    axum::Extension(user): axum::Extension<User>,
    axum::Extension(_auth_method): axum::Extension<AuthMethod>,
    axum::Extension(_body): axum::Extension<()>,
) -> Result<Response, ApiError> {
    let billing_access = state.chat_billing_access(user.uuid, false, None).await;
    let model_plan = ModelPlan::from_is_paid(
        billing_access.is_some_and(crate::billing::ChatBillingAccess::is_paid),
    );
    let deepseek_1214_fast_enabled = state
        .is_feature_enabled(
            user.uuid,
            crate::os_flags::DEEPSEEK_1214_FAST_FEATURE_FLAG_KEY,
        )
        .await;
    let catalog_response =
        model_catalog_response_with_flags(model_plan, deepseek_1214_fast_enabled);
    encrypt_response(&state, &session_id, &catalog_response).await
}

const TRANSCRIPTION_BILLING_TIMEOUT: Duration = Duration::from_secs(5);

/// Speech and transcription each have an independent pool. Hold capacity from
/// provider send through response collection. Cancellation releases both the
/// account and global slot without leaving a waiting queue.
struct AudioAdmission {
    accounts: Mutex<HashMap<Uuid, usize>>,
    per_account: usize,
    per_process: usize,
}

impl AudioAdmission {
    fn transcription() -> Self {
        Self {
            accounts: Mutex::default(),
            per_account: 1,
            per_process: 4,
        }
    }

    fn tts() -> Self {
        // Switching messages in Work can leave an earlier synthesis in flight.
        Self {
            accounts: Mutex::default(),
            per_account: 4,
            per_process: 16,
        }
    }

    fn try_acquire(&self, account: Uuid) -> Result<AudioPermit<'_>, ApiError> {
        let mut accounts = self
            .accounts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if accounts.get(&account).copied().unwrap_or_default() >= self.per_account {
            return Err(ApiError::TooManyRequests);
        }
        // At most 16 active accounts. Both limits use the same locked counts
        // so releasing a permit restores account and process capacity together.
        if accounts.values().sum::<usize>() >= self.per_process {
            return Err(ApiError::ServiceUnavailable);
        }
        *accounts.entry(account).or_default() += 1;
        Ok(AudioPermit {
            admission: self,
            account,
        })
    }
}

struct AudioPermit<'a> {
    admission: &'a AudioAdmission,
    account: Uuid,
}

impl Drop for AudioPermit<'_> {
    fn drop(&mut self) {
        let mut accounts = self
            .admission
            .accounts
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(active) = accounts.get_mut(&self.account) {
            *active -= 1;
            if *active == 0 {
                accounts.remove(&self.account);
            }
        }
    }
}

async fn transcription_access(
    auth_method: AuthMethod,
    paid_lookup: impl std::future::Future<Output = Result<bool, ()>>,
    deadline: Duration,
) -> Result<(), ApiError> {
    if !matches!(auth_method, AuthMethod::Jwt | AuthMethod::ManagedWorkHost) {
        return Err(ApiError::Transcription(TranscriptionError::AppOnly));
    }
    match timeout(deadline, paid_lookup).await {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(ApiError::Transcription(TranscriptionError::PaidRequired)),
        Ok(Err(())) | Err(_) => Err(ApiError::ServiceUnavailable),
    }
}

#[cfg(test)]
mod transcription_access_tests {
    use super::*;

    #[tokio::test]
    async fn api_key_is_denied_without_polling_billing() {
        let lookup = async { panic!("API keys must not reach billing") };
        assert!(matches!(
            transcription_access(
                AuthMethod::ApiKey {
                    public_id: Uuid::new_v4(),
                },
                lookup,
                Duration::from_secs(1),
            )
            .await,
            Err(ApiError::Transcription(TranscriptionError::AppOnly))
        ));
    }

    #[tokio::test]
    async fn plan_decision_is_required_and_billing_failure_fails_closed() {
        assert!(
            transcription_access(AuthMethod::Jwt, async { Ok(true) }, Duration::from_secs(1))
                .await
                .is_ok()
        );
        assert!(matches!(
            transcription_access(AuthMethod::Jwt, async { Ok(false) }, Duration::from_secs(1))
                .await,
            Err(ApiError::Transcription(TranscriptionError::PaidRequired))
        ));
        assert!(matches!(
            transcription_access(AuthMethod::Jwt, async { Err(()) }, Duration::from_secs(1)).await,
            Err(ApiError::ServiceUnavailable)
        ));
        assert!(matches!(
            transcription_access(
                AuthMethod::Jwt,
                std::future::pending(),
                Duration::from_millis(5)
            )
            .await,
            Err(ApiError::ServiceUnavailable)
        ));
    }

    #[test]
    fn audio_admission_enforces_each_routes_account_and_process_limits() {
        for (admission, per_account, per_process) in [
            (AudioAdmission::tts(), 4, 16),
            (AudioAdmission::transcription(), 1, 4),
        ] {
            let account = Uuid::new_v4();
            let mut active = (0..per_account)
                .map(|_| admission.try_acquire(account).unwrap())
                .collect::<Vec<_>>();
            assert!(matches!(
                admission.try_acquire(account),
                Err(ApiError::TooManyRequests)
            ));
            active.extend(
                (per_account..per_process).map(|_| admission.try_acquire(Uuid::new_v4()).unwrap()),
            );
            assert!(matches!(
                admission.try_acquire(Uuid::new_v4()),
                Err(ApiError::ServiceUnavailable)
            ));
            drop(active.remove(0));
            active.push(admission.try_acquire(account).unwrap());
            drop(active);
            assert!(admission.accounts.lock().unwrap().is_empty());
        }
    }

    #[tokio::test]
    async fn cancelling_one_synthesis_releases_only_its_own_slot() {
        let admission = Arc::new(AudioAdmission::tts());
        let account = Uuid::new_v4();
        let _playing = (0..3)
            .map(|_| admission.try_acquire(account).unwrap())
            .collect::<Vec<_>>();
        let owned = admission.clone();
        let (started, ready) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let _permit = owned.try_acquire(account).expect("admitted");
            let _ = started.send(());
            std::future::pending::<()>().await;
        });
        ready.await.expect("work started");
        assert!(matches!(
            admission.try_acquire(account),
            Err(ApiError::TooManyRequests)
        ));
        task.abort();
        assert!(task.await.expect_err("aborted").is_cancelled());
        let _replacement = admission.try_acquire(account).unwrap();
        assert!(matches!(
            admission.try_acquire(account),
            Err(ApiError::TooManyRequests)
        ));
    }
}

async fn proxy_transcription(
    State(state): State<Arc<AppState>>,
    _headers: HeaderMap,
    axum::Extension(session_id): axum::Extension<TransportSession>,
    axum::Extension(user): axum::Extension<User>,
    axum::Extension(auth_method): axum::Extension<AuthMethod>,
    Decrypted(request): Decrypted<TranscriptionRequest>,
) -> Result<Response, ApiError> {
    // Included paid-plan feature: plan identity is independent of remaining
    // chat/API credits, for guests and registered users alike.
    transcription_access(
        auth_method,
        async {
            let billing = state.billing_client.as_ref().ok_or(())?;
            billing.is_user_paid(user.uuid).await.map_err(|_| ())
        },
        TRANSCRIPTION_BILLING_TIMEOUT,
    )
    .await?;

    static ADMISSION: OnceLock<AudioAdmission> = OnceLock::new();
    let _permit = ADMISSION
        .get_or_init(AudioAdmission::transcription)
        .try_acquire(user.uuid)?;
    let prepared = transcription::prepare(request).map_err(ApiError::Transcription)?;
    let file_bytes = prepared.file_size();
    let audio_seconds = prepared.audio_seconds();
    let provider = state
        .proxy_router
        .continuum_proxy()
        .ok_or(ApiError::ServiceUnavailable)?;
    let started = std::time::Instant::now();
    let response = transcription::execute(&state.provider_client, &provider, prepared)
        .await
        .map_err(ApiError::Transcription)?;
    info!(
        provider = "continuum",
        model = transcription::MODEL,
        file_bytes,
        audio_seconds,
        billed_seconds = response["usage"]["seconds"].as_f64(),
        elapsed_ms = started.elapsed().as_millis(),
        "Included transcription completed"
    );

    // No token-usage publication: this app feature does not debit either pool.
    encrypt_response(&state, &session_id, &response).await
}

async fn ensure_paid_tts_access(
    billing: Option<&crate::billing::BillingClient>,
    account: Uuid,
    auth_method: AuthMethod,
) -> Result<(), ApiError> {
    let billing = billing.ok_or_else(|| {
        warn!("TTS requested while the billing client is unavailable");
        ApiError::ServiceUnavailable
    })?;
    // API credits alone do not confer a subscription, nor does a paid
    // subscription grant permission to use an exhausted pool.
    let access = timeout(
        TTS_BILLING_CHECK_TIMEOUT,
        billing.chat_access(account, auth_method.is_api_key(), auth_method.api_key_id()),
    )
    .await
    .map_err(|_| {
        warn!(
            timeout_seconds = TTS_BILLING_CHECK_TIMEOUT.as_secs(),
            "TTS billing entitlement check timed out"
        );
        ApiError::ServiceUnavailable
    })?
    .map_err(|_| {
        warn!("TTS billing entitlement check failed");
        ApiError::ServiceUnavailable
    })?;
    if let Some(message) = access.api_key_budget_denial() {
        warn!("Denied paid TTS access: API key spend cap reached");
        return Err(ApiError::ApiKeyBudgetExceeded { message });
    }
    if !access.is_paid() || !access.can_use() {
        warn!(access = "FreeOrExhausted", "Denied paid TTS access");
        return Err(ApiError::UsageLimitReached);
    }
    Ok(())
}

async fn proxy_tts(
    State(state): State<Arc<AppState>>,
    axum::Extension(user): axum::Extension<User>,
    axum::Extension(auth_method): axum::Extension<AuthMethod>,
    Decrypted(tts_request): Decrypted<TTSRequest>,
) -> Result<Response, ApiError> {
    tts_request.validate().inspect_err(|_| {
        warn!("Rejected invalid TTS request");
    })?;
    ensure_paid_tts_access(state.billing_client.as_ref(), user.uuid, auth_method).await?;

    static ADMISSION: OnceLock<AudioAdmission> = OnceLock::new();
    let _permit = ADMISSION
        .get_or_init(AudioAdmission::tts)
        .try_acquire(user.uuid)?;
    let proxy_config = state.proxy_router.get_tinfoil_proxy();
    let request_body = serde_json::to_vec(&tts_request).map_err(|_| {
        error!("Failed to serialize TTS request");
        ApiError::InternalServerError
    })?;
    timeout(TTS_PROVIDER_TIMEOUT, async {
        let res = state
            .provider_client
            .send(
                &proxy_config,
                ProviderRequest::new(Method::POST, "/v1/audio/speech", TTS_PROVIDER_TIMEOUT)
                    .content_type("application/json")
                    .body(request_body),
            )
            .await
            .map_err(|error| {
                error!("Failed to create TTS request");
                ApiError::from(error)
            })?;
        tts_provider_response(res).await
    })
    .await
    .map_err(|_| {
        error!(
            model = VOXTRAL_TTS_MODEL,
            timeout_seconds = TTS_PROVIDER_TIMEOUT.as_secs(),
            "TTS provider request timed out"
        );
        ApiError::InternalServerError
    })?
}

async fn tts_provider_response(res: ProviderResponse) -> Result<Response, ApiError> {
    if !res.is_success() {
        error!(
            model = VOXTRAL_TTS_MODEL,
            status = res.status_code(),
            "TTS provider returned a non-success status"
        );
        return Err(ApiError::InternalServerError);
    }
    let content_type = res
        .content_type()
        .unwrap_or("application/octet-stream")
        .to_owned();
    let body = collect_bounded_provider_response_body(res.bytes_stream(), MAX_TTS_RESPONSE_BYTES)
        .await
        .map_err(|error| {
            error!(%error, "Failed to read bounded TTS response");
            ApiError::InternalServerError
        })?;
    // The provider can return JSON under an audio content type. Inspect the
    // bounded bytes without copying the payload or emitting any of its fields.
    let response_bytes = body.len();
    let is_json = serde_json::from_slice::<&serde_json::value::RawValue>(&body).is_ok();
    let response = Response::builder()
        .header(header::CONTENT_TYPE, content_type)
        .body(Body::from(body))
        .map_err(|_| ApiError::InternalServerError)?;
    if is_json {
        warn!(
            model = VOXTRAL_TTS_MODEL,
            response_bytes, "TTS provider returned a successful JSON response"
        );
    } else {
        info!(
            model = VOXTRAL_TTS_MODEL,
            audio_bytes = response_bytes,
            "TTS synthesis succeeded"
        );
    }
    Ok(response)
}

async fn proxy_embeddings(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    axum::Extension(session_id): axum::Extension<TransportSession>,
    axum::Extension(user): axum::Extension<User>,
    axum::Extension(auth_method): axum::Extension<AuthMethod>,
    Decrypted(embedding_request): Decrypted<EmbeddingRequest>,
) -> Result<Response, ApiError> {
    validate_embedding_request(&embedding_request)?;
    let billing_access = state
        .chat_billing_access(
            user.uuid,
            auth_method.is_api_key(),
            auth_method.api_key_id(),
        )
        .await;
    ensure_embeddings_access(user.uuid, user.is_guest(), billing_access)?;

    let proxy_config = state.proxy_router.get_tinfoil_proxy();

    // Build request body
    let request_body = serde_json::to_string(&embedding_request).map_err(|e| {
        error!("Failed to serialize embedding request: {:?}", e);
        ApiError::InternalServerError
    })?;

    let res = state
        .provider_client
        .send(
            &proxy_config,
            ProviderRequest::new(
                Method::POST,
                "/v1/embeddings",
                Duration::from_secs(PROVIDER_RESPONSE_START_TIMEOUT_SECS),
            )
            .content_type("application/json")
            .body(request_body.into_bytes()),
        )
        .await
        .map_err(|e| {
            error!("Failed to send embeddings request: {:?}", e);
            ApiError::from(e)
        })?;

    if !res.is_success() {
        let status = res.status_code();
        error!(
            "Provider {} returned non-success status for embeddings: {}",
            proxy_config.provider_name, status
        );
        return Err(ApiError::InternalServerError);
    }

    // Parse response with a hard upper bound to prevent enclave OOM (M-14).
    let body_bytes = res
        .bytes_limited(MAX_EMBEDDINGS_RESPONSE_BYTES)
        .await
        .map_err(|e| {
            error!("Failed to read embeddings response body: {:?}", e);
            ApiError::InternalServerError
        })?;

    let response_json: Value = serde_json::from_slice(&body_bytes).map_err(|e| {
        error!(
            "Failed to parse embeddings response: {}",
            crate::log_redaction::JsonErrorSummary(&e)
        );
        ApiError::InternalServerError
    })?;

    // Handle billing - embeddings only have prompt_tokens (no completion_tokens)
    if let Some(usage) = response_json.get("usage") {
        let prompt_tokens = usage
            .get("prompt_tokens")
            .and_then(|v| v.as_i64())
            .unwrap_or(0) as i32;

        if prompt_tokens > 0 {
            let billing_context = BillingContext::new(
                auth_method,
                embedding_request.model.clone(),
                crate::client_app::ClientApp::from_headers(&headers),
            );
            let embedding_usage = CompletionUsage {
                prompt_tokens,
                completion_tokens: 0, // Embeddings don't have completion tokens
                cached_prompt_tokens: None,
            };
            publish_usage_event_internal(
                &state,
                &user,
                &billing_context,
                embedding_usage,
                &proxy_config.provider_name,
            )
            .await;
        }
    }

    // Encrypt and return the response
    encrypt_response(&state, &session_id, &response_json).await
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum BoundedProviderResponseBodyError {
    #[error("provider response body read failed")]
    Read,
    #[error("provider response body exceeded the {limit_bytes}-byte limit")]
    TooLarge { limit_bytes: usize },
}

async fn collect_bounded_provider_response_body<S>(
    mut body_stream: S,
    limit_bytes: usize,
) -> Result<Vec<u8>, BoundedProviderResponseBodyError>
where
    S: futures_util::Stream<Item = Result<bytes::Bytes, String>> + Unpin,
{
    let mut body = Vec::new();

    while let Some(chunk) = body_stream.next().await {
        let chunk = chunk.map_err(|_| BoundedProviderResponseBodyError::Read)?;
        if chunk.len() > limit_bytes.saturating_sub(body.len()) {
            return Err(BoundedProviderResponseBodyError::TooLarge { limit_bytes });
        }
        body.extend_from_slice(&chunk);
    }

    Ok(body)
}

/// Helper function to try a provider once
#[cfg(test)]
async fn try_provider(
    client: &ProviderClient,
    proxy_config: &ProxyConfig,
    body_json: String,
    headers: &HeaderMap,
) -> ProviderSendTrace {
    let is_streaming = serde_json::from_str::<Value>(&body_json)
        .ok()
        .and_then(|body| body.get("stream").and_then(Value::as_bool))
        .unwrap_or(false);
    try_provider_observing(
        client,
        proxy_config,
        body_json,
        headers,
        None,
        chat_completion_response_start_timeout(is_streaming),
        |_| {},
    )
    .await
}

async fn try_provider_observing(
    client: &ProviderClient,
    proxy_config: &ProxyConfig,
    body_json: String,
    headers: &HeaderMap,
    data_parallel_rank: Option<u8>,
    response_start_timeout: Duration,
    observe_error_headers: impl FnOnce(&UpstreamProviderError),
) -> ProviderSendTrace {
    debug!("Making request to {}", proxy_config.provider_name);

    let ProviderSendTrace {
        prior_failures,
        result,
    } = client
        .send_traced(
            proxy_config,
            ProviderRequest::new(Method::POST, "/v1/chat/completions", response_start_timeout)
                .source_headers(headers)
                .data_parallel_rank(data_parallel_rank)
                .content_type("application/json")
                // `Bytes::from(String)` reuses the serialized request allocation;
                // retry templates then clone that buffer by reference.
                .body(body_json),
        )
        .await;

    let result = match result {
        Ok(response) => {
            if response.is_success() {
                Ok(response)
            } else {
                Err(ProviderRequestError::Upstream(
                    upstream_error_from_response(
                        &proxy_config.provider_name,
                        response,
                        observe_error_headers,
                    )
                    .await,
                ))
            }
        }
        Err(e) => {
            error!(
                "Failed to send request to {}: {:?}",
                proxy_config.provider_name, e
            );
            Err(e)
        }
    };

    ProviderSendTrace {
        prior_failures,
        result,
    }
}

/// Classifies a non-2xx provider response. Status and safe headers remain the routing
/// contract even if the bounded, best-effort diagnostic read fails or times out.
pub(crate) async fn upstream_error_from_response(
    provider_name: &str,
    response: ProviderResponse,
    observe_error_headers: impl FnOnce(&UpstreamProviderError),
) -> UpstreamProviderError {
    let status = response.status_code();
    let retry_after = parse_retry_after_hint(response.header_str(&header::RETRY_AFTER));
    let upstream_request_id = upstream_request_id(&response);
    error!(
        "Provider {} returned non-success status: {}",
        provider_name, status
    );
    let mut upstream = UpstreamProviderError {
        status,
        retry_after,
        upstream_request_id,
        diagnostic: None,
    };
    observe_error_headers(&upstream);
    upstream.diagnostic = Some(response.error_diagnostic().await);
    upstream
}

pub(crate) fn parse_retry_after_hint(value: Option<&str>) -> Option<Duration> {
    const MAX_RETRY_AFTER_HINT_SECS: u64 = 60 * 60;

    let seconds = value?.trim().parse::<u64>().ok()?;
    Some(Duration::from_secs(seconds.min(MAX_RETRY_AFTER_HINT_SECS)))
}

fn upstream_request_id(response: &ProviderResponse) -> Option<String> {
    const REQUEST_ID_HEADERS: &[&str] =
        &["x-request-id", "request-id", "x-amzn-requestid", "cf-ray"];

    REQUEST_ID_HEADERS.iter().find_map(|name| {
        let name = HeaderName::from_static(name);
        let value = response.header_str(&name)?.trim();
        (!value.is_empty() && value.len() <= 128 && value.chars().all(is_safe_identifier_char))
            .then(|| value.to_string())
    })
}

fn is_safe_identifier_char(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.' | ':')
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Default)]
    struct CapturedLogs(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for CapturedLogs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture_info_logs(f: impl FnOnce()) -> String {
        let logs = CapturedLogs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, f);
        let bytes = logs.0.lock().unwrap().clone();
        String::from_utf8(bytes).unwrap()
    }

    #[test]
    fn completion_usage_logs_counts_and_estimate_without_unknown_labels() {
        let usage = CompletionUsage {
            prompt_tokens: i32::MAX,
            cached_prompt_tokens: Some(10),
            completion_tokens: 5,
        };
        let logged = capture_info_logs(|| {
            log_completion_usage("gpt-oss-120b", "tinfoil", &usage, &BigDecimal::from(2));
            log_completion_usage("private-model", "tinfoil", &usage, &BigDecimal::from(2));
        });
        assert!(logged.contains("Chat completion usage: model=gpt-oss-120b, provider=tinfoil"));
        assert!(logged.contains("prompt_tokens=2147483647, cached_prompt_tokens=10"));
        assert!(logged.contains("completion_tokens=5, total_tokens=2147483652, estimated_cost=2"));
        assert!(logged.contains("model=unknown"));
        assert!(!logged.contains("private-model"));
        assert_eq!(
            usage_model_label(DEFAULT_EMBEDDING_MODEL),
            DEFAULT_EMBEDDING_MODEL
        );
    }

    #[test]
    fn unsupported_model_rejection_logs_bounded_requested_model() {
        for (input, expected) in [
            ("kimi-k2-5".to_string(), "requested_model=\"kimi-k2-5\""),
            (
                "bad\nforged\r\x1b[31m\0".to_string(),
                "requested_model=\"bad",
            ),
            (format!("{}TAIL", "x".repeat(256)), "...[truncated]\""),
        ] {
            let log = capture_info_logs(|| {
                assert!(matches!(
                    provider_routing_api_error(ProviderRoutingError::UnsupportedModel(input)),
                    ApiError::BadRequest
                ));
            });
            assert_eq!(log.lines().count(), 1);
            assert!(!log.lines().next().unwrap().chars().any(char::is_control));
            assert!(log.contains("route=\"chat_completions\""));
            assert!(log.contains("reason=\"unsupported_model\""));
            assert!(log.contains(expected));
            assert!(!log.contains("TAIL"));
        }
    }

    #[test]
    fn completion_request_metadata_reports_shape_without_content_or_identifiers() {
        let body = json!({
            "reasoning_effort": "private-effort",
            "messages": [
                {"role": "user", "content": "private-text"},
                {"role": "assistant", "tool_calls": [{
                    "id": "private-id",
                    "function": {"arguments": "private-args", "name": "private-name"}
                }]},
                {"role": "tool", "tool_call_id": "private-id", "content": "private-data"}
            ],
            "tools": [{"name": "private-tool"}]
        });
        let metadata = CompletionRequestLogMetadata::from_body(&body, json_value_len(&body));
        assert_eq!(
            metadata.body_bytes,
            serde_json::to_vec(&body).unwrap().len()
        );
        assert_eq!(metadata.messages.total, 3);
        assert_eq!(metadata.messages.tool_messages_matched_tool_call_id, 1);
        assert_eq!(metadata.messages.tool_call_args_total_bytes, 12);
        assert_eq!(metadata.tools_count, 1);
        assert_eq!(metadata.reasoning_effort, Some("invalid"));
        let logged = format!("{metadata:?}");
        assert!(logged.contains("tools_count: 1"));
        assert!(!logged.contains("private-"));
    }

    #[test]
    fn routing_info_joins_actual_claimed_route_without_account_identity() {
        let mut pinned = pinned_test_completion();
        let account = Uuid::new_v4();
        pinned.intent.account_uuid = account;
        let execution = pinned.begin_execution();
        let mut route = pinned.route.identity();
        // The claim can choose another provider after the preparation log.
        route.provider = ProviderId::Continuum;
        route.provider_model_id = "glm-5.3".to_string();
        route.selection_source = RouteSelectionSource::Fallback;
        let attempt = execution.begin_attempt(route);
        let logged = capture_info_logs(|| log_selected_inference_route(&pinned, &attempt));
        for expected in [
            format!("request_id={}", attempt.request_id),
            format!("execution_id={}", attempt.execution_id),
            format!("attempt_id={}", attempt.attempt_id),
            "routing_mode=V2".to_string(),
            "provider=continuum".to_string(),
            "source=Fallback".to_string(),
        ] {
            assert!(logged.contains(&expected), "missing {expected}: {logged}");
        }
        assert!(!logged.contains(&account.to_string()));
        assert!(!logged.contains("provider=tinfoil"));
        assert!(!logged.contains("http://"));
    }

    #[test]
    fn routing_info_covers_auto_and_sticky_but_not_primary() {
        let mut pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        assert!(capture_info_logs(|| log_selected_inference_route(&pinned, &attempt)).is_empty());
        for reason in [
            AutoModelReason::HealthFallback,
            AutoModelReason::RetainedHealthyChoice,
        ] {
            pinned.intent.auto_model = Some(AutoModelDecision {
                selector: crate::model_config::AUTO_POWERFUL_MODEL_ID,
                preferred_model_id: "glm-5-3",
                chosen_model_id: "kimi-k3-1-pro",
                reason,
                rejected: if reason == AutoModelReason::HealthFallback {
                    vec![(
                        "glm-5-3",
                        crate::inference::auto_model::AutoCandidateRejection::Unavailable {
                            retry_after: Duration::from_secs(30),
                        },
                    )]
                } else {
                    Vec::new()
                },
                policy_version: AUTO_MODEL_POLICY_VERSION,
            });
            let mut route = pinned.route.identity();
            route.public_model_id = "kimi-k3-1-pro".to_string();
            route.provider_model_id = "kimi-k3-1-pro".to_string();
            let attempt = pinned.begin_execution().begin_attempt(route);
            let logged = capture_info_logs(|| log_selected_inference_route(&pinned, &attempt));
            assert!(logged.contains(reason.as_str()));
            assert!(logged.contains("public_model=kimi-k3-1-pro"));
            assert!(logged.contains(AUTO_MODEL_POLICY_VERSION));
            if reason == AutoModelReason::HealthFallback {
                assert!(logged
                    .contains("auto_rejected=[(\"glm-5-3\", Unavailable { retry_after: 30s })]"));
            } else {
                assert!(logged.contains("auto_rejected=[]"));
            }
        }
        pinned.intent.auto_model = None;
        let mut route = pinned.route.identity();
        route.selection_source = RouteSelectionSource::Sticky;
        let attempt = pinned.begin_execution().begin_attempt(route);
        assert!(
            capture_info_logs(|| log_selected_inference_route(&pinned, &attempt))
                .contains("source=Sticky")
        );
    }

    #[test]
    fn completion_error_payload_is_openai_shaped_json() {
        let payload = completion_error_payload("Stream timeout");

        assert_eq!(payload["error"]["message"], "Stream timeout");
        assert_eq!(payload["error"]["type"], "server_error");
        assert!(payload["error"]["param"].is_null());
        assert!(payload["error"]["code"].is_null());
        // The rendered frame must parse back as JSON; prose frames
        // ("Error: ...") read as a corrupted stream to clients.
        let rendered = payload.to_string();
        assert!(serde_json::from_str::<Value>(&rendered).is_ok());
        assert!(!rendered.starts_with("Error:"));
    }

    #[tokio::test]
    async fn bounded_provider_response_body_accepts_exact_limit_across_chunks() {
        let body_stream = futures_util::stream::iter([
            Ok::<_, String>(bytes::Bytes::from_static(b"abcd")),
            Ok(bytes::Bytes::from_static(b"ef")),
        ]);

        let body = collect_bounded_provider_response_body(body_stream, 6)
            .await
            .expect("body at the limit should be accepted");

        assert_eq!(body, b"abcdef");
    }

    #[tokio::test]
    async fn bounded_provider_response_body_rejects_before_appending_over_limit_chunk() {
        let body_stream = futures_util::stream::iter([
            Ok::<_, String>(bytes::Bytes::from_static(b"abcd")),
            Ok(bytes::Bytes::from_static(b"efg")),
        ]);

        assert_eq!(
            collect_bounded_provider_response_body(body_stream, 6).await,
            Err(BoundedProviderResponseBodyError::TooLarge { limit_bytes: 6 })
        );
    }

    async fn start_mock_provider(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock provider");
        let address = listener.local_addr().expect("mock provider address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("serve mock provider");
        });
        (format!("http://{address}"), server)
    }

    async fn call_mock_provider(app: Router) -> (ProviderSendTrace, tokio::task::JoinHandle<()>) {
        let (base_url, server) = start_mock_provider(app).await;
        let client = ProviderClient::for_test(base_url.clone()).expect("mock provider client");
        let proxy = ProxyConfig {
            base_url,
            api_key: None,
            provider_name: ProviderId::Tinfoil.as_str().to_string(),
        };
        let trace = try_provider(
            &client,
            &proxy,
            r#"{"model":"kimi-k3-1-pro","messages":[]}"#.to_string(),
            &HeaderMap::new(),
        )
        .await;
        (trace, server)
    }

    fn static_sse_app(body: &'static str) -> Router {
        Router::new().route(
            "/v1/chat/completions",
            post(move || async move {
                axum::http::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(axum::body::Body::from(body))
                    .expect("mock SSE response")
            }),
        )
    }

    async fn process_mock_sse(body: &'static str) -> (StreamProcessResult, Vec<Value>) {
        let (trace, server) = call_mock_provider(static_sse_app(body)).await;
        assert!(trace.prior_failures.is_empty());
        let response = match trace.result {
            Ok(response) => response,
            Err(error) => panic!("mock provider failed before stream processing: {error}"),
        };
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(16);
        let result = process_completion_stream(
            response,
            "kimi-k3-1-pro",
            attempt,
            &tx,
            Duration::from_secs(1),
            None,
        )
        .await;
        drop(tx);
        server.abort();

        let mut chunks = Vec::new();
        while let Some(chunk) = rx.recv().await {
            match chunk {
                CompletionChunk::StreamChunk(json) => chunks.push(json),
                unexpected => panic!("parser emitted unexpected chunk: {unexpected:?}"),
            }
        }
        (result, chunks)
    }

    fn pinned_test_completion() -> PinnedCompletionRequest {
        PinnedCompletionRequest::new(
            InferenceIntent::new(
                Uuid::nil(),
                crate::model_config::AUTO_POWERFUL_MODEL_ID,
                "glm-5-3",
                ModelPlan::Paid,
                InferenceSurface::Responses,
                WorkloadClass::Interactive,
            ),
            SelectedProviderRoute {
                provider: ProviderId::Tinfoil,
                proxy: ProxyConfig {
                    base_url: "http://tinfoil.example.com".to_string(),
                    api_key: None,
                    provider_name: "tinfoil".to_string(),
                },
                public_model_id: "glm-5-3".to_string(),
                provider_model_id: "glm-5-3".to_string(),
                response_model_id: "glm-5-3".to_string(),
                bucket: None,
                selection_source: crate::provider_registry::RouteSelectionSource::StaticSplit,
            },
        )
    }

    fn probe_test_proxy_router() -> ProxyRouter {
        ProxyRouter::new(
            "http://continuum.example.com".to_string(),
            None,
            "http://tinfoil.example.com".to_string(),
        )
        .with_maple_api_key(Some("test-key".to_string()))
        .with_maple_readiness(crate::provider_client::MapleReadiness::for_test(true))
    }

    fn pinned_glm_5_3_completion(
        provider_router: &ProviderRouter,
        proxy_router: &ProxyRouter,
    ) -> PinnedCompletionRequest {
        let intent = InferenceIntent::new(
            Uuid::nil(),
            crate::model_config::GLM_5_3_MODEL_ID,
            crate::model_config::GLM_5_3_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::Responses,
            WorkloadClass::Interactive,
        );
        let route = provider_router
            .select_active_completion_route(proxy_router, &intent)
            .expect("initial GLM 5.3 route");
        assert_eq!(route.provider, ProviderId::Continuum);
        PinnedCompletionRequest::new(intent, route)
    }

    fn open_and_claim_probe_at_boundary(
        provider_router: &ProviderRouter,
        intent: &InferenceIntent,
        route: &SelectedProviderRoute,
    ) -> ProbeLease {
        let terminal = AttemptTerminal::Failed {
            attempt: intent.begin_execution().begin_attempt(route.identity()),
            failure: AttemptFailure::new(
                AttemptFailureKind::CapacityRejected,
                AttemptStage::AwaitingResponse,
                ReplaySafety::ProvenPreAcceptance,
            )
            .with_upstream_response(429, Some(Duration::from_secs(30)), None),
        };
        provider_router.observe_attempt_terminal(&terminal, ShadowObservationMode::Update);

        match provider_router.try_claim_probe_at(
            &route.identity().route_key(),
            std::time::Instant::now() + Duration::from_secs(31),
        ) {
            ProbeClaimResult::Ready(Some(probe)) => probe,
            other => panic!("expected a half-open probe lease, got {other:?}"),
        }
    }

    #[test]
    fn lost_auto_powerful_probe_claim_replans_within_glm_before_send() {
        let provider_router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let intent = InferenceIntent::new(
            Uuid::nil(),
            crate::model_config::AUTO_POWERFUL_MODEL_ID,
            crate::model_config::GLM_5_3_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::ChatCompletions,
            WorkloadClass::Interactive,
        );
        let route = provider_router
            .select_active_completion_route(&proxy_router, &intent)
            .expect("initial GLM route");
        assert_eq!(route.provider, ProviderId::Continuum);
        let pinned = PinnedCompletionRequest::new(intent.clone(), route.clone());
        let winning_probe = open_and_claim_probe_at_boundary(&provider_router, &intent, &route);

        let claimed = claim_completion_turn(&provider_router, &proxy_router, &pinned)
            .expect("loser should replan before sending");

        assert_eq!(
            claimed.route.public_model_id,
            crate::model_config::GLM_5_3_MODEL_ID
        );
        assert_eq!(claimed.route.provider, ProviderId::Tinfoil);
        assert_eq!(claimed.route.provider_model_id, "glm-5-3");
        assert!(claimed.probe.is_none());
        assert_eq!(pinned.selected_route().provider, ProviderId::Tinfoil);
        drop(winning_probe);
    }

    #[test]
    fn singleton_probe_loser_fails_before_send_without_finalizing_a_route() {
        let provider_router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let intent = InferenceIntent::new(
            Uuid::nil(),
            crate::model_config::KIMI_K3_1_PRO_MODEL_ID,
            crate::model_config::KIMI_K3_1_PRO_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::ChatCompletions,
            WorkloadClass::Interactive,
        );
        let route = provider_router
            .select_active_completion_route(&proxy_router, &intent)
            .expect("initial K3 route");
        let pinned = PinnedCompletionRequest::new(intent.clone(), route.clone());
        let winning_probe = open_and_claim_probe_at_boundary(&provider_router, &intent, &route);

        let error = claim_completion_turn(&provider_router, &proxy_router, &pinned)
            .expect_err("a singleton route has no same-model fallback");

        assert!(matches!(error, ApiError::InferenceCapacity { .. }));
        assert!(pinned.finalized_route.get().is_none());
        drop(winning_probe);
    }

    #[test]
    fn image_flash_probe_loser_cannot_use_retired_tinfoil() {
        let proxy_router = probe_test_proxy_router();
        for bucket in [0, 99] {
            let provider_router = ProviderRouter::default();
            let model = crate::web::responses::image_describer::IMAGE_DESCRIPTION_CANDIDATES[0]
                .public_model_id;
            let intent = InferenceIntent::new(
                Uuid::from_u128(bucket),
                model,
                model,
                ModelPlan::Paid,
                InferenceSurface::Internal,
                WorkloadClass::Interactive,
            );
            let route = provider_router
                .select_active_completion_route(&proxy_router, &intent)
                .expect("initial image route");
            assert_eq!(route.provider, ProviderId::Continuum);
            let winning_probe = open_and_claim_probe_at_boundary(&provider_router, &intent, &route);
            let pinned = PinnedCompletionRequest::new(intent, route);

            let error = claim_completion_turn(&provider_router, &proxy_router, &pinned)
                .expect_err("image helper has no same-model provider fallback");
            assert!(matches!(error, ApiError::InferenceCapacity { .. }));
            assert!(pinned.finalized_route.get().is_none());
            drop(winning_probe);
        }
    }

    #[test]
    fn cancelled_probe_guard_releases_ownership_without_healing() {
        let provider_router = Arc::new(ProviderRouter::default());
        let proxy_router = probe_test_proxy_router();
        let intent = InferenceIntent::new(
            Uuid::nil(),
            crate::model_config::KIMI_K3_1_PRO_MODEL_ID,
            crate::model_config::KIMI_K3_1_PRO_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::Responses,
            WorkloadClass::Interactive,
        );
        let route = provider_router
            .select_active_completion_route(&proxy_router, &intent)
            .expect("initial K3 route");
        let probe = open_and_claim_probe_at_boundary(&provider_router, &intent, &route);
        let attempt = intent.begin_execution().begin_attempt(route.identity());

        drop(AttemptObservationGuard::new_with_probe(
            attempt,
            Arc::clone(&provider_router),
            AttemptStage::AwaitingResponse,
            Some(probe),
        ));

        let next = provider_router.try_claim_probe_at(
            &route.identity().route_key(),
            std::time::Instant::now() + Duration::from_secs(31),
        );
        assert!(matches!(next, ProbeClaimResult::Ready(Some(_))));
    }

    #[test]
    fn later_tool_turn_stays_pinned_and_fails_while_recovery_probe_is_owned() {
        let provider_router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let pinned = pinned_glm_5_3_completion(&provider_router, &proxy_router);
        let route = pinned.route.clone();

        let first = claim_completion_turn(&provider_router, &proxy_router, &pinned)
            .expect("first turn finalizes the route");
        assert_eq!(first.route.provider, ProviderId::Continuum);
        assert!(first.probe.is_none());

        let healthy_later = claim_completion_turn(&provider_router, &proxy_router, &pinned)
            .expect("healthy later turn remains pinned");
        assert_eq!(healthy_later.route.identity(), route.identity());
        assert!(healthy_later.probe.is_none());

        let _external_probe =
            open_and_claim_probe_at_boundary(&provider_router, pinned.intent(), &route);
        let alternate = provider_router
            .select_active_completion_route(&proxy_router, pinned.intent())
            .expect("same-model alternate remains eligible");
        assert_eq!(alternate.provider, ProviderId::Tinfoil);
        let error = claim_completion_turn(&provider_router, &proxy_router, &pinned)
            .expect_err("later turn must not bypass another recovery probe");
        assert!(matches!(error, ApiError::InferenceCapacity { .. }));
        assert_eq!(pinned.selected_route().identity(), route.identity());
    }

    async fn record_terminal_once(
        provider_router: &ProviderRouter,
        terminal: &AttemptTerminal,
    ) -> crate::inference::health::ShadowRouteSnapshot {
        let route_key = terminal.attempt().route.route_key();
        let (terminal_tx, mut terminal_rx) = mpsc::channel(1);
        send_attempt_terminal(provider_router, &terminal_tx, terminal.clone()).await;
        drop(terminal_tx);
        assert!(matches!(
            terminal_rx.recv().await,
            Some(CompletionChunk::Terminal(_))
        ));
        assert!(terminal_rx.recv().await.is_none());
        provider_router
            .shadow_health_snapshot(&route_key)
            .expect("registered terminal route")
    }

    #[tokio::test]
    async fn cancelling_while_awaiting_provider_result_records_one_neutral_terminal() {
        let provider_router = Arc::new(ProviderRouter::default());
        let pinned = pinned_test_completion();
        let route_key = pinned.route.identity().route_key();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let terminal_guard = AttemptObservationGuard::new(
            attempt,
            Arc::clone(&provider_router),
            AttemptStage::AwaitingResponse,
        );

        let result = timeout(
            Duration::from_millis(5),
            await_attempt_result(terminal_guard, futures_util::future::pending::<()>()),
        )
        .await;

        assert!(result.is_err());
        assert_eq!(provider_router.shadow_observation_count(), 1);
        assert_eq!(
            provider_router
                .shadow_health_snapshot(&route_key)
                .expect("registered K3 route")
                .effective,
            crate::inference::health::ShadowDisposition::Healthy
        );
    }

    #[tokio::test]
    async fn taking_started_response_does_not_disarm_drop_observation() {
        let (trace, server) = call_mock_provider(static_sse_app("data: [DONE]\n\n")).await;
        let response = trace.result.expect("mock provider response start");
        let provider_router = Arc::new(ProviderRouter::default());
        let pinned = pinned_test_completion();
        let route_key = pinned.route.identity().route_key();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let terminal_guard = AttemptObservationGuard::new(
            attempt.clone(),
            Arc::clone(&provider_router),
            AttemptStage::ResponseBody,
        );
        let mut started = StartedCompletion {
            response: Some(response),
            successful_provider: ProviderId::Tinfoil.as_str().to_string(),
            attempt,
            terminal_guard: Some(terminal_guard),
            response_model_id: "kimi-k3-1-pro".to_string(),
            is_streaming: false,
            public_stream_usage_mode: PublicStreamUsageMode::SuppressAll,
            fallback_prompt_tokens: 0,
            billing_context: BillingContext::new(
                AuthMethod::Jwt,
                "kimi-k3-1-pro".to_string(),
                None,
            ),
            non_streaming_body_limit: None,
            stream_frame_limit: None,
            response_execution: None,
            response_execution_guard: None,
        };

        drop(started.response.take());
        drop(started);
        server.abort();

        assert_eq!(provider_router.shadow_observation_count(), 1);
        assert_eq!(
            provider_router
                .shadow_health_snapshot(&route_key)
                .expect("registered K3 route")
                .effective,
            crate::inference::health::ShadowDisposition::Healthy
        );
    }

    #[tokio::test]
    async fn mock_provider_streams_produce_one_sanitized_terminal_result() {
        enum ExpectedTerminal {
            Completed(CompletionEvidence),
            Failed(AttemptFailureKind),
        }

        let cases = [
            (
                "provider done",
                concat!(
                    "data: {\"model\":\"upstream-k3\",\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
                    "data: [DONE]\n\n"
                ),
                ExpectedTerminal::Completed(CompletionEvidence::ProviderDone),
                1,
            ),
            (
                "finish then eof",
                "data: {\"model\":\"upstream-k3\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                ExpectedTerminal::Failed(AttemptFailureKind::UnexpectedEof),
                1,
            ),
            (
                "bare eof",
                "data: {\"model\":\"upstream-k3\",\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
                ExpectedTerminal::Failed(AttemptFailureKind::UnexpectedEof),
                1,
            ),
            (
                "truncated trailing frame",
                concat!(
                    "data: {\"model\":\"upstream-k3\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: {\"choices\":["
                ),
                ExpectedTerminal::Failed(AttemptFailureKind::UnexpectedEof),
                1,
            ),
            (
                "invalid json",
                "data: not-json\n\n",
                ExpectedTerminal::Failed(AttemptFailureKind::InvalidResponse),
                0,
            ),
            (
                "provider error then done",
                concat!(
                    "data: {\"model\":\"upstream-k3\",\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
                    "data: {\"error\":{\"message\":\"private upstream detail\",\"code\":\"capacity_error-17\"}}\n\n",
                    "data: [DONE]\n\n"
                ),
                ExpectedTerminal::Failed(AttemptFailureKind::UpstreamStreamError),
                1,
            ),
        ];

        for (name, body, expected, expected_chunks) in cases {
            let (result, chunks) = process_mock_sse(body).await;
            assert_eq!(chunks.len(), expected_chunks, "{name}");
            assert!(
                chunks.iter().all(|chunk| chunk.get("error").is_none()),
                "{name}"
            );
            assert!(
                chunks.iter().all(|chunk| chunk["model"] == "kimi-k3-1-pro"),
                "{name}"
            );

            let provider_router = ProviderRouter::default();
            let health = record_terminal_once(&provider_router, &result.terminal).await;
            match &result.terminal {
                AttemptTerminal::Completed { .. } => assert_eq!(
                    health.effective,
                    crate::inference::health::ShadowDisposition::Healthy,
                    "{name}"
                ),
                AttemptTerminal::Failed { .. } => assert_eq!(
                    health.route_health,
                    crate::inference::health::ShadowDisposition::Watch {
                        consecutive_failures: 1
                    },
                    "{name}"
                ),
            }

            match (expected, result.terminal) {
                (
                    ExpectedTerminal::Completed(expected_evidence),
                    AttemptTerminal::Completed { evidence, .. },
                ) => assert_eq!(evidence, expected_evidence, "{name}"),
                (
                    ExpectedTerminal::Failed(expected_kind),
                    AttemptTerminal::Failed { failure, .. },
                ) => {
                    assert_eq!(failure.kind, expected_kind, "{name}");
                    assert_eq!(
                        failure.replay_safety,
                        ReplaySafety::NotProvenPreAcceptance,
                        "{name}"
                    );
                    if expected_kind == AttemptFailureKind::UpstreamStreamError {
                        assert_eq!(failure.upstream_code.as_deref(), Some("capacity_error-17"));
                    }
                }
                (_, terminal) => panic!("{name}: unexpected terminal {terminal:?}"),
            }
        }
    }

    #[tokio::test]
    async fn mock_provider_429_preserves_bounded_metadata_without_body_leak() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                axum::http::Response::builder()
                    .status(axum::http::StatusCode::TOO_MANY_REQUESTS)
                    .header(header::RETRY_AFTER, "17")
                    .header("x-request-id", "req-429_a.b:c")
                    .body(axum::body::Body::from("private upstream capacity detail"))
                    .expect("mock rate-limit response")
            }),
        );
        let (trace, server) = call_mock_provider(app).await;
        server.abort();
        assert!(trace.prior_failures.is_empty());
        let error = match trace.result {
            Err(error) => error,
            Ok(_) => panic!("mock 429 unexpectedly succeeded"),
        };
        assert!(!error
            .to_string()
            .contains("private upstream capacity detail"));

        let failure = attempt_failure_from_provider_error(&error);
        assert_eq!(failure.kind, AttemptFailureKind::CapacityRejected);
        assert_eq!(failure.stage, AttemptStage::AwaitingResponse);
        assert_eq!(failure.replay_safety, ReplaySafety::NotProvenPreAcceptance);
        assert_eq!(failure.status, Some(429));
        assert_eq!(failure.retry_after, Some(Duration::from_secs(17)));
        assert_eq!(
            failure.upstream_request_id.as_deref(),
            Some("req-429_a.b:c")
        );

        let provider_router = ProviderRouter::default();
        let pinned = pinned_test_completion();
        let route_key = pinned.route.identity().route_key();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let _ = failed_completion_execution(
            &provider_router,
            attempt,
            failure,
            ApiError::InternalServerError,
        );
        assert!(matches!(
            provider_router
                .shadow_health_snapshot(&route_key)
                .expect("registered K3 route")
                .effective,
            crate::inference::health::ShadowDisposition::WouldOpen { .. }
        ));
    }

    #[tokio::test]
    async fn bounded_provider_response_body_maps_stream_errors_without_content() {
        let body_stream = futures_util::stream::iter([
            Ok::<_, String>(bytes::Bytes::from_static(b"abcd")),
            Err("sensitive transport detail".to_string()),
        ]);

        assert_eq!(
            collect_bounded_provider_response_body(body_stream, 6).await,
            Err(BoundedProviderResponseBodyError::Read)
        );
    }

    #[tokio::test]
    async fn glm_capacity_failure_switches_only_the_next_request_to_the_mock_alternate() {
        let tinfoil_count = Arc::new(AtomicUsize::new(0));
        let tinfoil_bodies = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let tinfoil_app = {
            let count = Arc::clone(&tinfoil_count);
            let bodies = Arc::clone(&tinfoil_bodies);
            Router::new().route(
                "/v1/chat/completions",
                post(move |Json(body): Json<Value>| {
                    let count = Arc::clone(&count);
                    let bodies = Arc::clone(&bodies);
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        bodies.lock().expect("Tinfoil body lock").push(body);
                        axum::http::Response::builder()
                            .status(StatusCode::OK)
                            .header(header::CONTENT_TYPE, "application/json")
                            .body(axum::body::Body::from(
                                r#"{"model":"glm-5-3","choices":[{"message":{"role":"assistant","content":"ok"}}]}"#,
                            ))
                            .expect("mock Tinfoil success")
                    }
                }),
            )
        };
        let continuum_count = Arc::new(AtomicUsize::new(0));
        let continuum_bodies = Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
        let continuum_app = {
            let count = Arc::clone(&continuum_count);
            let bodies = Arc::clone(&continuum_bodies);
            Router::new().route(
                "/v1/chat/completions",
                post(move |Json(body): Json<Value>| {
                    let count = Arc::clone(&count);
                    let bodies = Arc::clone(&bodies);
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        bodies.lock().expect("Continuum body lock").push(body);
                        axum::http::Response::builder()
                            .status(StatusCode::TOO_MANY_REQUESTS)
                            .header(header::RETRY_AFTER, "60")
                            .body(axum::body::Body::empty())
                            .expect("mock Continuum 429")
                    }
                }),
            )
        };

        let (tinfoil_url, tinfoil_server) = start_mock_provider(tinfoil_app).await;
        let (continuum_url, continuum_server) = start_mock_provider(continuum_app).await;
        let provider_client =
            ProviderClient::for_test(tinfoil_url.clone()).expect("test provider client");
        let proxy_router = crate::proxy_config::ProxyRouter::new(continuum_url, None, tinfoil_url);
        let provider_router = ProviderRouter::default();
        let intent = InferenceIntent::new(
            Uuid::nil(),
            crate::model_config::GLM_5_3_MODEL_ID,
            crate::model_config::GLM_5_3_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::Responses,
            WorkloadClass::Interactive,
        );

        let first_baseline = provider_router.shadow_completion_plan(&proxy_router, &intent);
        let first_route = select_prepared_completion_route(
            &provider_router,
            &proxy_router,
            &intent,
            first_baseline,
        )
        .expect("initial GLM route");
        assert_eq!(first_route.provider, ProviderId::Continuum);
        let first_trace = try_provider(
            &provider_client,
            &first_route.proxy,
            json!({
                "model": first_route.provider_model_id,
                "messages": [{"role": "user", "content": "one"}]
            })
            .to_string(),
            &HeaderMap::new(),
        )
        .await;
        assert!(first_trace.prior_failures.is_empty());
        let first_error = match first_trace.result {
            Err(error) => error,
            Ok(_) => panic!("mock Continuum unexpectedly succeeded"),
        };
        let first_failure = attempt_failure_from_provider_error(&first_error);
        let first_attempt = intent
            .begin_execution()
            .begin_attempt(first_route.identity());
        let surfaced = public_completion_error(&first_error, &first_failure);
        let _ =
            failed_completion_execution(&provider_router, first_attempt, first_failure, surfaced);

        // The triggering logical request made exactly one provider call and did
        // not replay or fail over to Tinfoil.
        assert_eq!(continuum_count.load(Ordering::SeqCst), 1);
        assert_eq!(tinfoil_count.load(Ordering::SeqCst), 0);

        let second_intent = InferenceIntent::new(
            Uuid::nil(),
            crate::model_config::GLM_5_3_MODEL_ID,
            crate::model_config::GLM_5_3_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::Responses,
            WorkloadClass::Interactive,
        );
        assert_ne!(second_intent.request_id, intent.request_id);
        let second_baseline = provider_router.shadow_completion_plan(&proxy_router, &second_intent);
        let second_route = select_prepared_completion_route(
            &provider_router,
            &proxy_router,
            &second_intent,
            second_baseline,
        )
        .expect("next request uses Tinfoil GLM");
        assert_eq!(second_route.provider, ProviderId::Tinfoil);
        assert_eq!(second_route.provider_model_id, "glm-5-3");
        assert_eq!(
            second_route.response_model_id,
            crate::model_config::GLM_5_3_MODEL_ID
        );
        let second_trace = try_provider(
            &provider_client,
            &second_route.proxy,
            json!({
                "model": second_route.provider_model_id,
                "messages": [{"role": "user", "content": "two"}]
            })
            .to_string(),
            &HeaderMap::new(),
        )
        .await;
        assert!(second_trace.prior_failures.is_empty());
        let response = second_trace.result.expect("mock Tinfoil succeeds");
        let second_attempt = second_intent
            .begin_execution()
            .begin_attempt(second_route.identity());
        let canonical_response = read_non_streaming_completion_response(
            response,
            &second_route.response_model_id,
            &second_attempt,
            None,
        )
        .await
        .expect("canonical Tinfoil response");
        assert_eq!(
            canonical_response["model"],
            crate::model_config::GLM_5_3_MODEL_ID
        );
        assert_eq!(
            second_attempt.route.public_model_id,
            crate::model_config::GLM_5_3_MODEL_ID
        );
        assert_eq!(second_attempt.route.provider, ProviderId::Tinfoil);

        assert_eq!(tinfoil_count.load(Ordering::SeqCst), 1);
        assert_eq!(continuum_count.load(Ordering::SeqCst), 1);
        assert_eq!(
            tinfoil_bodies.lock().expect("Tinfoil bodies")[0]["model"],
            crate::model_config::GLM_5_3_MODEL_ID
        );
        assert_eq!(
            continuum_bodies.lock().expect("Continuum bodies")[0]["model"],
            "glm-5.3"
        );

        tinfoil_server.abort();
        continuum_server.abort();
    }

    #[tokio::test]
    async fn glm_tool_turns_stay_pinned_and_block_when_health_opens() {
        let tinfoil_count = Arc::new(AtomicUsize::new(0));
        let tinfoil_app = {
            let count = Arc::clone(&tinfoil_count);
            Router::new().route(
                "/v1/chat/completions",
                post(move |Json(_body): Json<Value>| {
                    let count = Arc::clone(&count);
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "model": "glm-5-3",
                            "choices": [{"message": {"role": "assistant", "content": "ok"}}]
                        }))
                    }
                }),
            )
        };
        let continuum_count = Arc::new(AtomicUsize::new(0));
        let continuum_app = {
            let count = Arc::clone(&continuum_count);
            Router::new().route(
                "/v1/chat/completions",
                post(move |Json(_body): Json<Value>| {
                    let count = Arc::clone(&count);
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        Json(json!({
                            "model": "glm-5.3",
                            "choices": [{"message": {"role": "assistant", "content": "ok"}}]
                        }))
                    }
                }),
            )
        };
        let (tinfoil_url, tinfoil_server) = start_mock_provider(tinfoil_app).await;
        let (continuum_url, continuum_server) = start_mock_provider(continuum_app).await;
        let provider_client =
            ProviderClient::for_test(tinfoil_url.clone()).expect("test provider client");
        let proxy_router = ProxyRouter::new(continuum_url, None, tinfoil_url);
        let provider_router = ProviderRouter::default();
        let intent = InferenceIntent::new(
            Uuid::nil(),
            crate::model_config::GLM_5_3_MODEL_ID,
            crate::model_config::GLM_5_3_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::Responses,
            WorkloadClass::Interactive,
        );
        let baseline = provider_router.shadow_completion_plan(&proxy_router, &intent);
        let route =
            select_prepared_completion_route(&provider_router, &proxy_router, &intent, baseline)
                .expect("initial GLM route");
        let pinned = PinnedCompletionRequest::new(intent, route);
        let provider_router_ref = &provider_router;
        let proxy_router_ref = &proxy_router;

        let send_pinned_turn = |content: &'static str| {
            let provider_client = &provider_client;
            let pinned = &pinned;
            async move {
                let claimed = claim_completion_turn(provider_router_ref, proxy_router_ref, pinned)
                    .expect("healthy pinned turn is admitted");
                assert!(claimed.probe.is_none());
                let trace = try_provider(
                    provider_client,
                    &claimed.route.proxy,
                    json!({
                        "model": claimed.route.provider_model_id,
                        "messages": [{"role": "user", "content": content}]
                    })
                    .to_string(),
                    &HeaderMap::new(),
                )
                .await;
                assert!(trace.prior_failures.is_empty());
                let response = trace.result.expect("pinned mock turn succeeds");
                let attempt = pinned
                    .begin_execution()
                    .begin_attempt(claimed.route.identity());
                let response = read_non_streaming_completion_response(
                    response,
                    &claimed.route.response_model_id,
                    &attempt,
                    None,
                )
                .await
                .expect("canonical pinned response");
                assert_eq!(response["model"], crate::model_config::GLM_5_3_MODEL_ID);
                attempt
            }
        };

        let first_attempt = send_pinned_turn("first tool turn").await;
        let external_error = ProviderRequestError::Upstream(UpstreamProviderError {
            status: 429,
            retry_after: Some(Duration::from_secs(60)),
            upstream_request_id: None,
            diagnostic: None,
        });
        let external_failure = attempt_failure_from_provider_error(&external_error);
        let external_intent = InferenceIntent::new(
            Uuid::from_u128(1),
            crate::model_config::GLM_5_3_MODEL_ID,
            crate::model_config::GLM_5_3_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::Responses,
            WorkloadClass::Interactive,
        );
        let _ = failed_completion_execution(
            &provider_router,
            external_intent
                .begin_execution()
                .begin_attempt(pinned.route.identity()),
            external_failure.clone(),
            public_completion_error(&external_error, &external_failure),
        );

        let error = claim_completion_turn(&provider_router, &proxy_router, &pinned)
            .expect_err("later tool turn must not bypass an open pinned route");
        assert!(matches!(error, ApiError::InferenceCapacity { .. }));
        assert_eq!(pinned.selected_route().provider, ProviderId::Continuum);
        assert_eq!(first_attempt.route.provider, ProviderId::Continuum);
        assert_eq!(continuum_count.load(Ordering::SeqCst), 1);
        assert_eq!(tinfoil_count.load(Ordering::SeqCst), 0);

        let next_intent = InferenceIntent::new(
            Uuid::nil(),
            crate::model_config::GLM_5_3_MODEL_ID,
            crate::model_config::GLM_5_3_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::Responses,
            WorkloadClass::Interactive,
        );
        let next_baseline = provider_router.shadow_completion_plan(&proxy_router, &next_intent);
        let next_route = select_prepared_completion_route(
            &provider_router,
            &proxy_router,
            &next_intent,
            next_baseline,
        )
        .expect("next logical request switches providers");
        assert_eq!(next_route.provider, ProviderId::Tinfoil);
        assert_eq!(next_route.provider_model_id, "glm-5-3");

        tinfoil_server.abort();
        continuum_server.abort();
    }

    #[tokio::test]
    async fn mock_provider_429_bounds_diagnostic_wait_for_pending_error_body() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                let pending =
                    futures_util::stream::pending::<Result<bytes::Bytes, std::io::Error>>();
                axum::http::Response::builder()
                    .status(axum::http::StatusCode::TOO_MANY_REQUESTS)
                    .header(header::RETRY_AFTER, "23")
                    .body(axum::body::Body::from_stream(pending))
                    .expect("mock pending rate-limit response")
            }),
        );

        let (trace, server) = timeout(Duration::from_secs(1), call_mock_provider(app))
            .await
            .expect("429 classification must survive the bounded diagnostic deadline");
        server.abort();

        let error = match trace.result {
            Err(error) => error,
            Ok(_) => panic!("mock 429 unexpectedly succeeded"),
        };
        let failure = attempt_failure_from_provider_error(&error);
        assert_eq!(failure.kind, AttemptFailureKind::CapacityRejected);
        assert_eq!(failure.status, Some(429));
        assert_eq!(failure.retry_after, Some(Duration::from_secs(23)));
        assert_eq!(
            failure
                .upstream_diagnostic
                .as_ref()
                .unwrap()
                .body_state
                .as_str(),
            "deadline_exceeded"
        );
    }

    #[tokio::test]
    async fn cancelling_error_diagnostics_keeps_known_capacity_failure_and_probe_outcome() {
        for status in [429u16, 503, 529] {
            for recovering in [false, true] {
                let calls = Arc::new(AtomicUsize::new(0));
                let counter = Arc::clone(&calls);
                let app = Router::new().route(
                    "/v1/chat/completions",
                    post(move || {
                        counter.fetch_add(1, Ordering::SeqCst);
                        async move {
                            let pending = futures_util::stream::pending::<
                                Result<bytes::Bytes, std::io::Error>,
                            >();
                            axum::http::Response::builder()
                                .status(status)
                                .header(header::RETRY_AFTER, "23")
                                .body(axum::body::Body::from_stream(pending))
                                .unwrap()
                        }
                    }),
                );
                let (base_url, server) = start_mock_provider(app).await;
                let client = ProviderClient::for_test(base_url.clone()).unwrap();
                let proxy = ProxyConfig {
                    base_url,
                    api_key: None,
                    provider_name: "tinfoil".to_string(),
                };
                let router = Arc::new(ProviderRouter::default());
                let pinned = pinned_test_completion();
                let route_key = pinned.route.identity().route_key();
                let probe = recovering.then(|| {
                    open_and_claim_probe_at_boundary(&router, &pinned.intent, &pinned.route)
                });
                let initial_observations = router.shadow_observation_count();
                let attempt = pinned
                    .begin_execution()
                    .begin_attempt(pinned.route.identity());
                let request_id = attempt.request_id;
                let guard_router = Arc::clone(&router);
                let (known_tx, known_rx) = tokio::sync::oneshot::channel();
                let mut future = Box::pin(async move {
                    let mut guard = AttemptObservationGuard::new_with_probe(
                        attempt,
                        guard_router,
                        AttemptStage::AwaitingResponse,
                        probe,
                    );
                    let trace = try_provider_observing(
                        &client,
                        &proxy,
                        "{}".to_string(),
                        &HeaderMap::new(),
                        None,
                        chat_completion_response_start_timeout(false),
                        |upstream| {
                            guard.retain_known_upstream_failure(upstream);
                            known_tx.send(()).unwrap();
                        },
                    )
                    .await;
                    (trace, guard)
                });
                tokio::select! {
                    biased;
                    _ = known_rx => {},
                    _ = &mut future => panic!("diagnostic read should still be pending"),
                    _ = tokio::time::sleep(Duration::from_secs(1)) => panic!("mock headers did not arrive"),
                }
                let logged = capture_info_logs(|| drop(future));
                server.abort();
                assert_eq!(calls.load(Ordering::SeqCst), 1);
                assert_eq!(router.shadow_observation_count(), initial_observations + 1);
                assert_eq!(logged.matches("Inference attempt failed:").count(), 1);
                assert!(logged.contains(&format!("request_id={request_id}")));
                assert!(logged.contains("kind=CapacityRejected"));
                assert!(logged.contains(&format!("status=Some({status})")));
                assert!(logged.contains("retry_after_ms=Some(23000)"));
                assert!(!logged.contains("kind=ConsumerDropped"));
                assert!(logged.contains("Inference attempt finalized on guard drop:"));
                assert!(logged.contains("known_provider_failure=true"));
                assert!(matches!(
                    router.try_claim_probe(&route_key),
                    ProbeClaimResult::Rejected { .. }
                ));
            }
        }
    }

    #[tokio::test]
    async fn upstream_diagnostic_projects_static_public_detail_without_provider_text() {
        let app = Router::new().route("/v1/chat/completions", post(|| async {
            axum::http::Response::builder().status(400)
                .body(axum::body::Body::from(r#"{"error":{"code":"unsupported_parameter","type":"invalid_request_error","message":"private-prompt-canary","param":"private-tool-canary"}}"#))
                .unwrap()
        }));
        let (trace, server) = call_mock_provider(app).await;
        server.abort();
        assert!(trace.prior_failures.is_empty());
        let error = trace.result.err().expect("mock HTTP400");
        let failure = attempt_failure_from_provider_error(&error);
        assert_eq!(failure.kind, AttemptFailureKind::HttpStatus);
        assert_eq!(failure.replay_safety, ReplaySafety::NotProvenPreAcceptance);
        assert_eq!(
            failure.upstream_diagnostic.as_ref().unwrap().code,
            Some("unsupported_parameter")
        );
        let public = public_completion_error(&error, &failure);
        assert!(matches!(public, ApiError::InferenceProvider(error)
            if error.status() == StatusCode::BAD_REQUEST
                && error.code() == "upstream_unsupported_parameter"));
        let router = ProviderRouter::default();
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let request_id = attempt.request_id;
        let logged = capture_info_logs(|| {
            let _ = failed_completion_execution(&router, attempt, failure, public);
        });
        assert!(logged.contains(&format!("request_id={request_id}")));
        assert!(logged.contains("unsupported_parameter"));
        assert!(logged.contains("upstream does not support a request parameter"));
        assert!(!logged.contains("private-"));
        assert_eq!(router.shadow_observation_count(), 1);
    }

    #[tokio::test]
    async fn mock_provider_capacity_matrix_normalizes_503_and_synthetic_529() {
        for status in [503u16, 529u16] {
            let app = Router::new().route(
                "/v1/chat/completions",
                post(move || async move {
                    axum::http::Response::builder()
                        .status(status)
                        .header(header::RETRY_AFTER, "11")
                        .body(axum::body::Body::from(
                            r#"{"error":{"message":"private capacity detail"}}"#,
                        ))
                        .expect("mock capacity response")
                }),
            );
            let (trace, server) = call_mock_provider(app).await;
            server.abort();
            let error = match trace.result {
                Err(error) => error,
                Ok(_) => panic!("capacity response unexpectedly succeeded"),
            };
            assert!(!error.to_string().contains("private capacity detail"));
            let failure = attempt_failure_from_provider_error(&error);
            assert_eq!(failure.kind, AttemptFailureKind::CapacityRejected);
            assert_eq!(failure.replay_safety, ReplaySafety::NotProvenPreAcceptance);
            assert_eq!(failure.status, Some(status));
            assert_eq!(failure.retry_after, Some(Duration::from_secs(11)));
            assert!(matches!(
                public_completion_error(&error, &failure),
                ApiError::InferenceCapacity {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    client_replay_safe: false,
                    ..
                }
            ));

            let provider_router = ProviderRouter::default();
            let pinned = pinned_test_completion();
            let route_key = pinned.route.identity().route_key();
            let attempt = pinned
                .begin_execution()
                .begin_attempt(pinned.route.identity());
            let _ = failed_completion_execution(
                &provider_router,
                attempt,
                failure,
                ApiError::InternalServerError,
            );
            assert!(matches!(
                provider_router
                    .shadow_health_snapshot(&route_key)
                    .expect("registered K3 route")
                    .deployment_capacity,
                crate::inference::health::ShadowDisposition::WouldOpen { .. }
            ));
        }
    }

    #[tokio::test]
    async fn mock_provider_errors_preserve_safe_status_detail_and_never_allow_replay() {
        for (upstream_status, label, public_status, code) in [
            (400, "BadRequestError", 400, "upstream_invalid_request"),
            (400, "private-label-canary", 400, "upstream_invalid_request"),
            (
                400,
                "message-structure-fixture",
                400,
                "upstream_invalid_messages",
            ),
            (
                400,
                "context_length_exceeded",
                400,
                "context_length_exceeded",
            ),
            (400, "invalid_parameter", 400, "upstream_invalid_parameter"),
            (
                422,
                "unsupported_parameter",
                422,
                "upstream_unsupported_parameter",
            ),
            (
                413,
                "private-label-canary",
                413,
                "upstream_payload_too_large",
            ),
            (401, "invalid_api_key", 502, "upstream_provider_error"),
            (403, "permission_denied", 502, "upstream_provider_error"),
            (404, "model_not_found", 502, "upstream_provider_error"),
            (500, "invalid_request_error", 502, "upstream_provider_error"),
            (502, "private-label-canary", 502, "upstream_provider_error"),
            (408, "private-label-canary", 504, "upstream_timeout"),
            (504, "private-label-canary", 504, "upstream_timeout"),
        ] {
            let calls = Arc::new(AtomicUsize::new(0));
            let mock_calls = calls.clone();
            let app =
                Router::new().route(
                    "/v1/chat/completions",
                    post(move || {
                        mock_calls.fetch_add(1, Ordering::SeqCst);
                        async move {
                            axum::http::Response::builder().status(upstream_status)
                        .header(header::RETRY_AFTER, "7")
                        .header("x-request-id", "private-request-canary")
                        .header("x-opensecret-client-replay", "safe")
                        .body(axum::body::Body::from(json!({"error": {
                            "code": label, "type": "private-type-canary",
                            "message": if label == "message-structure-fixture" {
                                "conversation roles must alternate: private-prompt-canary"
                            } else { "private-prompt-canary" },
                            "param": "private-tool-canary"
                        }}).to_string())).unwrap()
                        }
                    }),
                );
            let (trace, server) = call_mock_provider(app).await;
            server.abort();
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(trace.prior_failures.is_empty());
            let error = trace.result.err().expect("provider rejects the request");
            let failure = attempt_failure_from_provider_error(&error);
            assert_eq!(failure.replay_safety, ReplaySafety::NotProvenPreAcceptance);
            let pinned = pinned_test_completion();
            let execution_error = CompletionExecutionError::Attempt {
                terminal: AttemptTerminal::Failed {
                    attempt: pinned
                        .begin_execution()
                        .begin_attempt(pinned.route.identity()),
                    failure: failure.clone(),
                },
                public_error: public_completion_error(&error, &failure),
            };
            let response = execution_error
                .into_pre_persistence_api_error()
                .into_response();
            assert_eq!(response.status().as_u16(), public_status);
            assert_eq!(response.headers()[crate::ERROR_CONTRACT_HEADER], "1");
            assert_eq!(response.headers()[crate::ERROR_CODE_HEADER], code);
            for name in [crate::CLIENT_REPLAY_HEADER, "retry-after", "x-request-id"] {
                assert!(!response.headers().contains_key(name));
            }
            let bytes = axum::body::to_bytes(response.into_body(), 1024)
                .await
                .unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(body["status"], public_status);
            assert!(body["message"]
                .as_str()
                .unwrap()
                .starts_with("Upstream provider"));
            // Legacy flat fields plus the OpenAI-compatible error object.
            assert_eq!(body.as_object().unwrap().len(), 3);
            assert_eq!(body["error"]["message"], body["message"]);
            assert_eq!(body["error"]["code"], code);
            assert!(body["error"].get("param").is_none());
            assert!(!String::from_utf8(bytes.to_vec())
                .unwrap()
                .contains("private-"));
            let payload = completion_failure_payload(&failure);
            assert_eq!(payload["error"]["code"], code);
            let error_type = if public_status < 500 {
                "invalid_request_error"
            } else {
                "server_error"
            };
            assert_eq!(payload["error"]["type"], error_type);
            assert_eq!(body["error"]["type"], error_type);
            assert!(payload["error"]["param"].is_null());
            assert!(!payload.to_string().contains("private-"));
        }
    }

    #[test]
    fn completion_transport_errors_and_stream_payloads_use_safe_provider_projection() {
        for (error, status, code) in [
            (
                ProviderRequestError::Timeout(Duration::from_secs(1)),
                504,
                "upstream_timeout",
            ),
            (
                ProviderRequestError::Connect("private-address-canary".into()),
                502,
                "upstream_provider_error",
            ),
            (
                ProviderRequestError::Send("private-body-canary".into()),
                502,
                "upstream_provider_error",
            ),
        ] {
            let failure = attempt_failure_from_provider_error(&error);
            let response = public_completion_error(&error, &failure).into_response();
            assert_eq!(response.status().as_u16(), status);
            assert_eq!(response.headers()[crate::ERROR_CODE_HEADER], code);
            assert!(!response.headers().contains_key(crate::CLIENT_REPLAY_HEADER));
            let payload = completion_failure_payload(&failure);
            assert_eq!(payload["error"]["code"], code);
            assert_eq!(payload["error"]["type"], "server_error");
            assert!(payload["error"]["param"].is_null());
            assert!(!payload.to_string().contains("private-"));
        }
    }

    #[tokio::test]
    async fn upstream_capacity_failure_does_not_claim_client_replay_safety() {
        let provider_error = ProviderRequestError::Upstream(UpstreamProviderError {
            status: 429,
            retry_after: Some(Duration::from_secs(7)),
            upstream_request_id: None,
            diagnostic: None,
        });
        let failure = attempt_failure_from_provider_error(&provider_error);
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let provider_router = ProviderRouter::default();
        let response = failed_completion_execution(
            &provider_router,
            attempt,
            failure.clone(),
            public_completion_error(&provider_error, &failure),
        )
        .into_pre_persistence_api_error()
        .into_response();

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(response
            .headers()
            .get(crate::CLIENT_REPLAY_HEADER)
            .is_none());
        assert_eq!(response.headers()[crate::ERROR_CONTRACT_HEADER], "1");
        assert_eq!(
            response.headers()[crate::ERROR_CODE_HEADER],
            crate::INFERENCE_CAPACITY_ERROR_CODE
        );
        assert_eq!(response.headers()[header::RETRY_AFTER], "7");
    }

    #[test]
    fn local_pre_send_capacity_failure_marks_client_replay_safe() {
        let response = CompletionExecutionError::from(ApiError::InferenceCapacity {
            status: StatusCode::SERVICE_UNAVAILABLE,
            retry_after: Some(Duration::from_secs(3)),
            client_replay_safe: false,
        })
        .into_pre_persistence_api_error()
        .into_response();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[crate::CLIENT_REPLAY_HEADER], "safe");
        assert_eq!(response.headers()[header::RETRY_AFTER], "3");
    }

    #[tokio::test]
    async fn prepared_all_open_glm_route_sends_zero_requests_and_returns_capacity_contract() {
        let tinfoil_count = Arc::new(AtomicUsize::new(0));
        let tinfoil_app = {
            let count = Arc::clone(&tinfoil_count);
            Router::new().route(
                "/v1/chat/completions",
                post(move || {
                    let count = Arc::clone(&count);
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        StatusCode::OK
                    }
                }),
            )
        };
        let continuum_count = Arc::new(AtomicUsize::new(0));
        let continuum_app = {
            let count = Arc::clone(&continuum_count);
            Router::new().route(
                "/v1/chat/completions",
                post(move || {
                    let count = Arc::clone(&count);
                    async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        StatusCode::OK
                    }
                }),
            )
        };
        let (tinfoil_url, tinfoil_server) = start_mock_provider(tinfoil_app).await;
        let (continuum_url, continuum_server) = start_mock_provider(continuum_app).await;
        let proxy_router = ProxyRouter::new(continuum_url, None, tinfoil_url);
        let provider_router = ProviderRouter::default();

        let new_intent = || {
            InferenceIntent::new(
                Uuid::nil(),
                crate::model_config::GLM_5_3_MODEL_ID,
                crate::model_config::GLM_5_3_MODEL_ID,
                ModelPlan::Paid,
                InferenceSurface::Responses,
                WorkloadClass::Interactive,
            )
        };
        let first_intent = new_intent();
        let first_baseline = provider_router.shadow_completion_plan(&proxy_router, &first_intent);
        let first_route = select_prepared_completion_route(
            &provider_router,
            &proxy_router,
            &first_intent,
            first_baseline,
        )
        .expect("initial Continuum GLM route");
        assert_eq!(first_route.provider, ProviderId::Continuum);
        let first_error = ProviderRequestError::Upstream(UpstreamProviderError {
            status: 429,
            retry_after: Some(Duration::from_secs(40)),
            upstream_request_id: None,
            diagnostic: None,
        });
        let first_failure = attempt_failure_from_provider_error(&first_error);
        let _ = failed_completion_execution(
            &provider_router,
            first_intent
                .begin_execution()
                .begin_attempt(first_route.identity()),
            first_failure.clone(),
            public_completion_error(&first_error, &first_failure),
        );

        let second_intent = new_intent();
        let second_baseline = provider_router.shadow_completion_plan(&proxy_router, &second_intent);
        let second_route = select_prepared_completion_route(
            &provider_router,
            &proxy_router,
            &second_intent,
            second_baseline,
        )
        .expect("Tinfoil GLM route while Continuum is open");
        assert_eq!(second_route.provider, ProviderId::Tinfoil);
        let second_error = ProviderRequestError::Upstream(UpstreamProviderError {
            status: 503,
            retry_after: Some(Duration::from_secs(10)),
            upstream_request_id: None,
            diagnostic: None,
        });
        let second_failure = attempt_failure_from_provider_error(&second_error);
        let _ = failed_completion_execution(
            &provider_router,
            second_intent
                .begin_execution()
                .begin_attempt(second_route.identity()),
            second_failure.clone(),
            public_completion_error(&second_error, &second_failure),
        );

        let third_intent = new_intent();
        let third_baseline = provider_router.shadow_completion_plan(&proxy_router, &third_intent);
        let error = select_prepared_completion_route(
            &provider_router,
            &proxy_router,
            &third_intent,
            third_baseline,
        )
        .expect_err("both GLM routes are open");
        let response = error.into_response();

        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[crate::CLIENT_REPLAY_HEADER], "safe");
        assert_eq!(response.headers()[crate::ERROR_CONTRACT_HEADER], "1");
        assert_eq!(
            response.headers()[crate::ERROR_CODE_HEADER],
            crate::INFERENCE_CAPACITY_ERROR_CODE
        );
        assert_eq!(response.headers()[header::RETRY_AFTER], "30");
        assert_eq!(tinfoil_count.load(Ordering::SeqCst), 0);
        assert_eq!(continuum_count.load(Ordering::SeqCst), 0);

        tinfoil_server.abort();
        continuum_server.abort();
    }

    #[tokio::test]
    async fn mock_provider_non_streaming_error_payload_is_a_sanitized_failure() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                axum::http::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(
                        r#"{"error":{"message":"private upstream detail","code":"capacity_error-17"}}"#,
                    ))
                    .expect("mock non-streaming error response")
            }),
        );
        let (trace, server) = call_mock_provider(app).await;
        let response = match trace.result {
            Ok(response) => response,
            Err(error) => panic!("mock provider failed before response parsing: {error}"),
        };
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let failure =
            read_non_streaming_completion_response(response, "kimi-k3-1-pro", &attempt, None)
                .await
                .expect_err("top-level provider error payload must fail the attempt");
        server.abort();

        assert_eq!(failure.kind, AttemptFailureKind::UpstreamResponseError);
        assert_eq!(failure.stage, AttemptStage::ResponseBody);
        assert_eq!(failure.replay_safety, ReplaySafety::NotProvenPreAcceptance);
        assert_eq!(failure.upstream_code.as_deref(), Some("capacity_error-17"));
        assert!(!format!("{failure:?}").contains("private upstream detail"));

        let provider_router = ProviderRouter::default();
        let terminal = AttemptTerminal::Failed { attempt, failure };
        let health = record_terminal_once(&provider_router, &terminal).await;
        assert_eq!(
            health.route_health,
            crate::inference::health::ShadowDisposition::Watch {
                consecutive_failures: 1
            }
        );
    }

    #[tokio::test]
    async fn bounded_non_streaming_response_is_a_typed_invalid_response() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                axum::http::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(axum::body::Body::from(
                        r#"{"model":"upstream-k3","choices":[],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
                    ))
                    .expect("mock bounded response")
            }),
        );
        let (trace, server) = call_mock_provider(app).await;
        let response = match trace.result {
            Ok(response) => response,
            Err(error) => panic!("mock provider failed before bounded read: {error}"),
        };
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let failure =
            read_non_streaming_completion_response(response, "kimi-k3-1-pro", &attempt, Some(8))
                .await
                .expect_err("response over the descriptor cap must fail");
        server.abort();

        assert_eq!(failure.kind, AttemptFailureKind::InvalidResponse);
        assert_eq!(failure.stage, AttemptStage::ResponseBody);
        assert_eq!(failure.replay_safety, ReplaySafety::NotProvenPreAcceptance);
    }

    async fn process_bounded_mock_sse(
        body: String,
        frame_limit: usize,
    ) -> (StreamProcessResult, usize) {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let body = body.clone();
                async move {
                    axum::http::Response::builder()
                        .status(axum::http::StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(axum::body::Body::from(body))
                        .unwrap()
                }
            }),
        );
        let (trace, server) = call_mock_provider(app).await;
        let response = trace.result.expect("bounded mock response start");
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(64);
        let result = process_completion_stream_with_frame_limit(
            response,
            "kimi-k3-1-pro",
            attempt,
            &tx,
            Duration::from_secs(1),
            None,
            Some(frame_limit),
        )
        .await;
        drop(tx);
        let mut chunks = 0;
        while rx.recv().await.is_some() {
            chunks += 1;
        }
        server.abort();
        (result, chunks)
    }

    #[tokio::test]
    async fn bounded_internal_stream_rejects_one_oversized_reasoning_frame() {
        let body = format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"delta": {"reasoning": "x".repeat(1024)}}]})
        );
        let (result, chunks) = process_bounded_mock_sse(body, 128).await;
        assert_eq!(chunks, 0);
        assert!(matches!(
            result.terminal,
            AttemptTerminal::Failed {
                failure: AttemptFailure {
                    kind: AttemptFailureKind::InvalidResponse,
                    stage: AttemptStage::Stream,
                    ..
                },
                ..
            }
        ));
    }

    #[tokio::test]
    async fn bounded_internal_stream_accepts_coalesced_small_frames_beyond_the_frame_limit() {
        let frame = format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": {"reasoning": "brief"}}]})
        );
        assert!(frame.len() < 128);
        let body = format!("{}data: [DONE]\n\n", frame.repeat(32));
        assert!(body.len() > 128);
        let (result, chunks) = process_bounded_mock_sse(body, 128).await;
        assert_eq!(chunks, 32);
        assert!(matches!(
            result.terminal,
            AttemptTerminal::Completed {
                evidence: CompletionEvidence::ProviderDone,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn bounded_internal_stream_starts_before_generation_finishes_and_finalizes_usage_once() {
        let resume = Arc::new(tokio::sync::Notify::new());
        let resume_provider = Arc::clone(&resume);
        let app = Router::new().route("/v1/chat/completions", post(move || {
            let resume = Arc::clone(&resume_provider);
            async move {
                let body = async_stream::stream! {
                    yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                        b"data: {\"choices\":[{\"delta\":{\"role\":\"assistant\",\"reasoning\":\"still thinking\"},\"finish_reason\":null}]}\n\n"
                    ));
                    // Hold final generation behind an explicit gate. The HTTP
                    // response and ordinary stream processing must already be
                    // live; no total non-streaming generation timeout is used.
                    resume.notified().await;
                    yield Ok(bytes::Bytes::from_static(
                        b"data: {\"choices\":[{\"delta\":{\"content\":\"checkpoint\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":2}}\n\n"
                    ));
                    yield Ok(bytes::Bytes::from_static(
                        b"data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":3}}\n\n"
                    ));
                    yield Ok(bytes::Bytes::from_static(b"data: [DONE]\n\n"));
                };
                axum::http::Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(axum::body::Body::from_stream(body))
                    .unwrap()
            }
        }));
        let (trace, server) = call_mock_provider(app).await;
        let response = trace.result.expect("stream begins before final generation");
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(2);
        let processing = tokio::spawn(async move {
            process_completion_stream_with_frame_limit(
                response,
                "kimi-k3-1-pro",
                attempt,
                &tx,
                Duration::from_secs(1),
                None,
                Some(1024),
            )
            .await
        });
        let first = tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(first, CompletionChunk::StreamChunk(_)));
        assert!(!processing.is_finished());
        resume.notify_one();
        while rx.recv().await.is_some() {}
        let result = processing.await.unwrap();
        server.abort();
        assert!(matches!(
            result.terminal,
            AttemptTerminal::Completed {
                evidence: CompletionEvidence::ProviderDone,
                ..
            }
        ));
        let usage = result.usage.expect("one final cumulative usage record");
        assert_eq!(usage.prompt_tokens, 10);
        assert_eq!(usage.completion_tokens, 3);
        assert_eq!(result.finalization, StreamUsageFinalization::ProviderDone);
    }

    #[tokio::test]
    async fn terminal_error_event_is_plain_json_sse_data() {
        use axum::body::to_bytes;
        use std::convert::Infallible;

        let payload = completion_error_payload("Inference provider request failed");
        let plaintext = payload.to_string();

        let event = sse_data_event(&plaintext);
        let response =
            Sse::new(futures_util::stream::iter([Ok::<Event, Infallible>(event)])).into_response();
        let body = to_bytes(response.into_body(), 4096)
            .await
            .expect("serialize SSE event");
        let body = std::str::from_utf8(&body).expect("SSE body is UTF-8");
        let data = body
            .strip_prefix("data: ")
            .and_then(|value| value.strip_suffix("\n\n"))
            .expect("one SSE data event");

        // The gateway encrypts the response carrier; the logical event the
        // client decrypts is the JSON payload itself.
        assert_eq!(data, plaintext);
    }

    #[tokio::test]
    async fn chat_sse_sends_a_keepalive_while_waiting_for_provider_data() {
        let (tx, mut rx) = mpsc::channel(2);
        let stream = async_stream::stream! {
            while let Some(event) = rx.recv().await {
                yield Ok(event);
            }
        };
        let response = chat_completion_sse_response(stream, Duration::from_millis(10));
        let mut body = response.into_body().into_data_stream();
        tx.send(Event::default().data("first")).await.unwrap();
        assert_eq!(body.next().await.unwrap().unwrap(), "data: first\n\n");

        let heartbeat = timeout(Duration::from_secs(2), body.next())
            .await
            .expect("keepalive before the provider yields again")
            .unwrap()
            .unwrap();
        assert_eq!(heartbeat, ": keep-alive\n\n");

        tx.send(Event::default().data("[DONE]")).await.unwrap();
        drop(tx);
        assert_eq!(body.next().await.unwrap().unwrap(), "data: [DONE]\n\n");
        assert!(body.next().await.is_none());
    }

    #[tokio::test]
    async fn mock_provider_buffered_tool_calls_reset_stream_idle_timeout() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                let body = async_stream::stream! {
                    yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                        b"data: {\"choices\":[{\"delta\":{\"reasoning\":\"planning\"}}]}\n\n",
                    ));
                    for index in 0..2 {
                        // Scale one production second to one millisecond: each buffered
                        // call exceeds the old 120s limit, but fits the new 300s limit.
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        let frame = json!({"choices": [{"delta": {"tool_calls": [{
                            "index": index, "type": "function",
                            "function": {"name": "write_file", "arguments": "{\"content\":\"complete\"}"}
                        }]}}]});
                        yield Ok(bytes::Bytes::from(format!("data: {frame}\n\n")));
                    }
                    tokio::time::sleep(Duration::from_millis(150)).await;
                    yield Ok(bytes::Bytes::from_static(b"data: [DONE]\n\n"));
                };
                axum::http::Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(axum::body::Body::from_stream(body))
                    .expect("mock buffered tool stream")
            }),
        );
        let (trace, server) = call_mock_provider(app).await;
        let response = trace.result.expect("provider response start");
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(8);
        let started = tokio::time::Instant::now();
        let result = process_completion_stream(
            response,
            "fixture-model",
            attempt,
            &tx,
            Duration::from_millis(STREAM_CHUNK_TIMEOUT_SECS),
            None,
        )
        .await;
        drop(tx);
        server.abort();

        assert!(matches!(
            result.terminal,
            AttemptTerminal::Completed {
                evidence: CompletionEvidence::ProviderDone,
                ..
            }
        ));
        // Timely chunks renew the idle budget even after total runtime exceeds it.
        assert!(started.elapsed() > Duration::from_millis(STREAM_CHUNK_TIMEOUT_SECS));
        let mut chunks = Vec::new();
        while let Some(chunk) = rx.recv().await {
            if let CompletionChunk::StreamChunk(json) = chunk {
                chunks.push(json);
            }
        }
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0]["choices"][0]["delta"]["reasoning"], "planning");
        for (index, chunk) in chunks[1..].iter().enumerate() {
            let call = &chunk["choices"][0]["delta"]["tool_calls"][0];
            assert_eq!(call["index"], index);
            assert_eq!(call["function"]["arguments"], "{\"content\":\"complete\"}");
        }
    }

    #[tokio::test]
    async fn mock_provider_pending_stream_has_one_timeout_terminal_result() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                let pending =
                    futures_util::stream::pending::<Result<bytes::Bytes, std::io::Error>>();
                axum::http::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(axum::body::Body::from_stream(pending))
                    .expect("mock pending response")
            }),
        );
        let (trace, server) = call_mock_provider(app).await;
        let response = match trace.result {
            Ok(response) => response,
            Err(error) => panic!("mock provider failed before timeout test: {error}"),
        };
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(1);
        let result = process_completion_stream(
            response,
            "kimi-k3-1-pro",
            attempt,
            &tx,
            Duration::from_millis(20),
            None,
        )
        .await;
        drop(tx);
        server.abort();

        assert!(rx.recv().await.is_none());
        assert!(matches!(
            result.terminal,
            AttemptTerminal::Failed {
                failure: AttemptFailure {
                    kind: AttemptFailureKind::StreamTimeout,
                    ..
                },
                ..
            }
        ));
        let provider_router = ProviderRouter::default();
        let health = record_terminal_once(&provider_router, &result.terminal).await;
        assert_eq!(
            health.route_health,
            crate::inference::health::ShadowDisposition::Watch {
                consecutive_failures: 1
            }
        );
    }

    #[tokio::test]
    async fn dropping_completion_consumer_cancels_a_pending_provider_body() {
        let app = Router::new().route(
            "/v1/chat/completions",
            post(|| async {
                let pending =
                    futures_util::stream::pending::<Result<bytes::Bytes, std::io::Error>>();
                axum::http::Response::builder()
                    .status(axum::http::StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(axum::body::Body::from_stream(pending))
                    .expect("mock pending response")
            }),
        );
        let (trace, server) = call_mock_provider(app).await;
        let response = trace.result.expect("mock provider response start");
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, rx) = mpsc::channel(1);
        drop(rx);

        let result = timeout(
            Duration::from_millis(100),
            process_completion_stream(
                response,
                "kimi-k3-1-pro",
                attempt,
                &tx,
                Duration::from_secs(30),
                None,
            ),
        )
        .await
        .expect("consumer drop should cancel without waiting for chunk timeout");
        server.abort();

        assert!(matches!(
            result.terminal,
            AttemptTerminal::Failed {
                failure: AttemptFailure {
                    kind: AttemptFailureKind::ConsumerDropped,
                    stage: AttemptStage::Stream,
                    ..
                },
                ..
            }
        ));
        let provider_router = ProviderRouter::default();
        let health = record_terminal_once(&provider_router, &result.terminal).await;
        assert_eq!(
            health.effective,
            crate::inference::health::ShadowDisposition::Healthy
        );
    }

    #[tokio::test]
    async fn explicit_response_cancellation_precedes_ready_provider_data() {
        let (trace, server) = call_mock_provider(static_sse_app(
            "data: {\"choices\":[{\"delta\":{\"content\":\"ignored\"}}]}\n\ndata: [DONE]\n\n",
        ))
        .await;
        let response = trace.result.expect("mock provider response start");
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let registry = crate::web::responses::ResponseExecutionRegistry::default();
        let registration = registry
            .register(Uuid::new_v4(), pinned.intent.account_uuid)
            .expect("register response execution");
        let execution = registration.execution();
        let (tx, mut rx) = mpsc::channel(1);
        execution.cancel();

        let result = timeout(
            Duration::from_millis(100),
            process_completion_stream(
                response,
                "kimi-k3-1-pro",
                attempt,
                &tx,
                Duration::from_secs(30),
                Some(&execution),
            ),
        )
        .await
        .expect("sticky cancellation should stop processing before provider data");
        drop(tx);
        server.abort();

        assert!(rx.recv().await.is_none());
        assert!(result.usage.is_none());
        assert!(matches!(
            result.terminal,
            AttemptTerminal::Failed {
                failure: AttemptFailure {
                    kind: AttemptFailureKind::ConsumerDropped,
                    stage: AttemptStage::Stream,
                    ..
                },
                ..
            }
        ));
    }

    #[tokio::test]
    async fn mock_provider_truncated_http_body_has_one_transport_terminal_result() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind truncated-body provider");
        let address = listener
            .local_addr()
            .expect("truncated-body provider address");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept provider request");
            let mut request = vec![0u8; 4096];
            let _ = socket
                .read(&mut request)
                .await
                .expect("read provider request");

            let body = concat!(
                "data: {\"model\":\"upstream-k3\",",
                "\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n"
            );
            let declared_length = body.len() + 128;
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {declared_length}\r\nConnection: close\r\n\r\n"
            );
            socket
                .write_all(headers.as_bytes())
                .await
                .expect("write response headers");
            socket
                .write_all(body.as_bytes())
                .await
                .expect("write partial response body");
            socket.shutdown().await.expect("close partial response");
        });

        let base_url = format!("http://{address}");
        let client = ProviderClient::for_test(base_url.clone()).expect("mock provider client");
        let proxy = ProxyConfig {
            base_url,
            api_key: None,
            provider_name: ProviderId::Tinfoil.as_str().to_string(),
        };
        let trace = try_provider(
            &client,
            &proxy,
            r#"{"model":"kimi-k3-1-pro","messages":[]}"#.to_string(),
            &HeaderMap::new(),
        )
        .await;
        let response = match trace.result {
            Ok(response) => response,
            Err(error) => panic!("mock provider failed before body truncation: {error}"),
        };
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(4);
        let result = process_completion_stream(
            response,
            "kimi-k3-1-pro",
            attempt,
            &tx,
            Duration::from_secs(1),
            None,
        )
        .await;
        drop(tx);
        server.await.expect("truncated-body provider task");

        let chunk = rx.recv().await.expect("partial stream chunk");
        assert!(matches!(chunk, CompletionChunk::StreamChunk(_)));
        assert!(rx.recv().await.is_none());
        assert!(matches!(
            result.terminal,
            AttemptTerminal::Failed {
                failure: AttemptFailure {
                    kind: AttemptFailureKind::Transport,
                    ..
                },
                ..
            }
        ));
        let provider_router = ProviderRouter::default();
        let health = record_terminal_once(&provider_router, &result.terminal).await;
        assert_eq!(
            health.route_health,
            crate::inference::health::ShadowDisposition::Watch {
                consecutive_failures: 1
            }
        );
    }

    #[test]
    fn response_started_is_not_a_health_success_and_cannot_clear_capacity() {
        let provider_router = ProviderRouter::default();
        let pinned = pinned_test_completion();
        let route = pinned.route.identity();
        let route_key = route.route_key();
        let execution = pinned.begin_execution();
        let mut capacity_failure = AttemptFailure::new(
            AttemptFailureKind::CapacityRejected,
            AttemptStage::AwaitingResponse,
            ReplaySafety::ProvenPreAcceptance,
        );
        capacity_failure.status = Some(429);
        capacity_failure.retry_after = Some(Duration::from_secs(60));
        record_attempt_outcome(
            &provider_router,
            &AttemptOutcome::Terminal(AttemptTerminal::Failed {
                attempt: execution.begin_attempt(route.clone()),
                failure: capacity_failure,
            }),
            ShadowObservationMode::Update,
        );
        record_attempt_outcome(
            &provider_router,
            &AttemptOutcome::ResponseStarted {
                attempt: execution.begin_attempt(route),
                status: 200,
            },
            ShadowObservationMode::Update,
        );

        assert!(matches!(
            provider_router
                .shadow_health_snapshot(&route_key)
                .expect("registered K3 route")
                .effective,
            crate::inference::health::ShadowDisposition::WouldOpen { .. }
        ));
    }

    #[test]
    fn pinned_completion_keeps_route_and_request_identity_across_model_turns() {
        let pinned = pinned_test_completion();
        let first = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let second = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());

        assert_eq!(first.request_id, second.request_id);
        assert_ne!(first.execution_id, second.execution_id);
        assert_ne!(first.attempt_id, second.attempt_id);
        assert_eq!(first.route, second.route);
        assert_eq!(first.route.public_model_id, "glm-5-3");
        assert_eq!(first.route.provider_model_id, "glm-5-3");
        assert_eq!(
            pinned.intent().requested_model_id,
            crate::model_config::AUTO_POWERFUL_MODEL_ID
        );
        assert!(pinned.intent().selection_mode.is_auto());
    }

    #[test]
    fn shadow_mismatch_or_error_never_changes_the_active_route() {
        use crate::inference_planning::{CandidateScope, PlanDecision};

        let mut pinned = pinned_test_completion();
        pinned.route.proxy.base_url = "https://active-route.example".to_string();
        pinned.route.proxy.api_key = Some("sentinel-active-api-key".to_string());
        let active = pinned.route.clone();
        let shadow = RoutePlan {
            selected: crate::inference::RouteIdentity::new(
                ProviderId::Continuum,
                "glm-5-3",
                "shadow-provider-model",
                "glm-5-3",
                crate::provider_registry::RouteSelectionSource::Fallback,
                Some(73),
            ),
            eligible_routes: Vec::new(),
            decision: PlanDecision::FixedRoute,
            candidate_scope: CandidateScope::SamePublicModelOnly,
            policy_version: SHADOW_ROUTING_POLICY_VERSION,
        };

        let comparison = compare_shadow_route(&Ok(active.clone()), &Ok(shadow.clone()));
        let comparison_debug = format!("{comparison:?}");
        assert!(!comparison_debug.contains("active-route.example"));
        assert!(!comparison_debug.contains("sentinel-active-api-key"));

        let retained = retain_active_route_after_shadow_observation(
            pinned.intent(),
            Ok(active.clone()),
            Ok(shadow.clone()),
        )
        .expect("shadow mismatch must retain active route");
        assert_eq!(retained.identity(), active.identity());
        assert_eq!(retained.proxy, active.proxy);

        let retained = retain_active_route_after_shadow_observation(
            pinned.intent(),
            Ok(active.clone()),
            Err(RoutePlanningError::NoEligibleRoute("glm-5-3".to_string())),
        )
        .expect("shadow error must retain active route");
        assert_eq!(retained.identity(), active.identity());
        assert_eq!(retained.proxy, active.proxy);

        let active_error = ProviderRoutingError::NoEligibleRoute("glm-5-3".to_string());
        let result = retain_active_route_after_shadow_observation(
            pinned.intent(),
            Err(active_error.clone()),
            Ok(shadow),
        );
        assert_eq!(
            result.expect_err("shadow success cannot rescue active failure"),
            active_error
        );
    }

    #[test]
    fn provider_request_replay_safety_is_conservative() {
        let cases = [
            (
                ProviderRequestError::TinfoilUnavailable,
                AttemptFailureKind::ProviderUnavailable,
                ReplaySafety::ProvenPreAcceptance,
            ),
            (
                ProviderRequestError::Build("invalid request".to_string()),
                AttemptFailureKind::RequestBuild,
                ReplaySafety::ProvenPreAcceptance,
            ),
            (
                ProviderRequestError::Connect("connection refused".to_string()),
                AttemptFailureKind::Connect,
                ReplaySafety::ProvenPreAcceptance,
            ),
            (
                ProviderRequestError::Timeout(Duration::from_secs(30)),
                AttemptFailureKind::ResponseStartTimeout,
                ReplaySafety::NotProvenPreAcceptance,
            ),
            (
                ProviderRequestError::Send("connection reset".to_string()),
                AttemptFailureKind::Transport,
                ReplaySafety::NotProvenPreAcceptance,
            ),
        ];

        for (error, expected_kind, expected_replay_safety) in cases {
            let failure = attempt_failure_from_provider_error(&error);
            assert_eq!(failure.kind, expected_kind);
            assert_eq!(failure.replay_safety, expected_replay_safety);
            assert_eq!(failure.status, None);
        }

        let upstream = ProviderRequestError::Upstream(UpstreamProviderError {
            status: 429,
            retry_after: Some(Duration::from_secs(60)),
            upstream_request_id: Some("request-123".to_string()),
            diagnostic: None,
        });
        let failure = attempt_failure_from_provider_error(&upstream);
        assert_eq!(failure.kind, AttemptFailureKind::CapacityRejected);
        assert_eq!(failure.replay_safety, ReplaySafety::NotProvenPreAcceptance);
        assert_eq!(failure.status, Some(429));
        assert_eq!(failure.retry_after, Some(Duration::from_secs(60)));
        assert_eq!(failure.upstream_request_id.as_deref(), Some("request-123"));
    }

    #[test]
    fn cancelled_in_flight_attempt_has_one_conservative_terminal_shape() {
        let provider_router = Arc::new(ProviderRouter::default());
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let mut guard = AttemptObservationGuard::new(
            attempt.clone(),
            provider_router,
            AttemptStage::AwaitingResponse,
        );

        assert!(matches!(
            guard.cancellation_terminal(),
            AttemptTerminal::Failed {
                attempt: terminal_attempt,
                failure: AttemptFailure {
                    kind: AttemptFailureKind::ConsumerDropped,
                    stage: AttemptStage::AwaitingResponse,
                    replay_safety: ReplaySafety::NotProvenPreAcceptance,
                    ..
                },
            } if terminal_attempt == attempt
        ));
        guard.disarm();
    }

    #[test]
    fn recovered_transport_retry_gets_a_distinct_attempt_in_the_same_execution() {
        let pinned = pinned_test_completion();
        let provider_router = ProviderRouter::default();
        let execution = pinned.begin_execution();
        let route = pinned.route.identity();
        let recovered = terminalize_recovered_provider_failures(
            &provider_router,
            execution,
            &route,
            vec![ProviderRequestError::Connect(
                "attested route changed before connect".to_string(),
            )],
        );
        let final_attempt = execution.begin_attempt(route);

        let recovered_attempt = match recovered.as_slice() {
            [AttemptTerminal::Failed { attempt, failure }] => {
                assert_eq!(failure.kind, AttemptFailureKind::Connect);
                assert_eq!(failure.replay_safety, ReplaySafety::ProvenPreAcceptance);
                attempt
            }
            terminals => panic!("unexpected recovered terminal sequence: {terminals:?}"),
        };
        assert_eq!(recovered_attempt.request_id, final_attempt.request_id);
        assert_eq!(recovered_attempt.execution_id, final_attempt.execution_id);
        assert_ne!(recovered_attempt.attempt_id, final_attempt.attempt_id);
    }

    #[tokio::test]
    async fn stream_requires_provider_done_despite_finish_evidence() {
        let (without_done, chunks) =
            process_mock_sse("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n")
                .await;
        assert_eq!(chunks.len(), 1);
        let provider_router = ProviderRouter::default();
        let failed_observation = provider_router
            .observe_attempt_terminal(&without_done.terminal, ShadowObservationMode::Update);
        assert!(matches!(
            failed_observation.signal,
            crate::inference::health::ShadowSignal::RouteFailure {
                kind: AttemptFailureKind::UnexpectedEof,
                ..
            }
        ));
        assert_eq!(
            failed_observation
                .snapshot
                .expect("registered route")
                .route_health,
            crate::inference::health::ShadowDisposition::Watch {
                consecutive_failures: 1,
            }
        );
        assert!(matches!(
            without_done.terminal,
            AttemptTerminal::Failed {
                failure: AttemptFailure {
                    kind: AttemptFailureKind::UnexpectedEof,
                    replay_safety: ReplaySafety::NotProvenPreAcceptance,
                    ..
                },
                ..
            }
        ));

        let (with_done, _) = process_mock_sse(concat!(
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n"
        ))
        .await;
        let completed_observation = provider_router
            .observe_attempt_terminal(&with_done.terminal, ShadowObservationMode::Update);
        assert_eq!(
            completed_observation
                .snapshot
                .expect("registered route")
                .route_health,
            crate::inference::health::ShadowDisposition::Healthy
        );
        assert!(matches!(
            with_done.terminal,
            AttemptTerminal::Completed {
                evidence: CompletionEvidence::ProviderDone,
                ..
            }
        ));
    }

    #[test]
    fn stream_eof_without_provider_done_is_an_unexpected_eof() {
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());

        assert!(matches!(
            stream_end_terminal(attempt),
            AttemptTerminal::Failed {
                failure: AttemptFailure {
                    kind: AttemptFailureKind::UnexpectedEof,
                    replay_safety: ReplaySafety::NotProvenPreAcceptance,
                    ..
                },
                ..
            }
        ));
    }

    #[test]
    fn retry_after_seconds_are_bounded_and_invalid_values_are_ignored() {
        assert_eq!(
            parse_retry_after_hint(Some("60")),
            Some(Duration::from_secs(60))
        );
        assert_eq!(
            parse_retry_after_hint(Some("7200")),
            Some(Duration::from_secs(3600))
        );
        assert_eq!(parse_retry_after_hint(Some("not-seconds")), None);
        assert_eq!(parse_retry_after_hint(None), None);
    }

    #[test]
    fn capacity_statuses_are_normalized_without_claiming_replay_safety() {
        for (upstream_status, public_status) in [
            (429, StatusCode::TOO_MANY_REQUESTS),
            (503, StatusCode::SERVICE_UNAVAILABLE),
            (529, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let provider_error = ProviderRequestError::Upstream(UpstreamProviderError {
                status: upstream_status,
                retry_after: Some(Duration::from_secs(7)),
                upstream_request_id: None,
                diagnostic: None,
            });
            let failure = attempt_failure_from_provider_error(&provider_error);
            assert_eq!(failure.kind, AttemptFailureKind::CapacityRejected);
            assert_eq!(failure.replay_safety, ReplaySafety::NotProvenPreAcceptance);
            assert_eq!(failure.status, Some(upstream_status));
            assert!(matches!(
                public_completion_error(&provider_error, &failure),
                ApiError::InferenceCapacity {
                    status,
                    retry_after: Some(delay),
                    client_replay_safe: false,
                } if status == public_status && delay == Duration::from_secs(7)
            ));
        }

        let generic = ProviderRequestError::Upstream(UpstreamProviderError {
            status: 500,
            retry_after: None,
            upstream_request_id: None,
            diagnostic: None,
        });
        let failure = attempt_failure_from_provider_error(&generic);
        assert_eq!(failure.kind, AttemptFailureKind::HttpStatus);
        assert_eq!(failure.replay_safety, ReplaySafety::NotProvenPreAcceptance);
        assert!(matches!(
            public_completion_error(&generic, &failure),
            ApiError::InferenceProvider(error) if error.status() == StatusCode::BAD_GATEWAY
        ));
    }

    #[test]
    fn chat_completions_is_closed_to_free_and_unconfirmed_plans() {
        use crate::billing::ChatBillingAccess;
        let user = Uuid::nil();
        assert!(ensure_chat_completions_access(
            user,
            Some(ChatBillingAccess::for_tests(true, false))
        )
        .is_ok());
        assert!(matches!(
            ensure_chat_completions_access(user, Some(ChatBillingAccess::for_tests(true, true))),
            Err(ApiError::ModelNotAvailableOnPlan)
        ));
        // Without a billing answer the plan is unknown: fail closed but retryable.
        assert!(matches!(
            ensure_chat_completions_access(user, None),
            Err(ApiError::ServiceUnavailable)
        ));
    }

    #[test]
    fn completion_model_access_enforces_plan_gates() {
        assert!(matches!(
            ensure_completion_model_access("kimi-k3-1-pro", ModelPlan::Free),
            Err(ApiError::ModelNotAvailableOnPlan)
        ));
        assert!(ensure_completion_model_access("kimi-k3-1-pro", ModelPlan::Paid).is_ok());
        assert!(ensure_completion_model_access("deepseek-v4-1-flash", ModelPlan::Free).is_ok());
        assert!(ensure_completion_model_access("deepseek-v4-1-flash", ModelPlan::Paid).is_ok());
        for retired_free in ["gpt-oss-120b", "gpt-oss-safeguard-120b", "llama3-3-70b"] {
            assert!(matches!(
                ensure_completion_model_access(retired_free, ModelPlan::Free),
                Err(ApiError::ModelNotAvailableOnPlan)
            ));
            assert!(ensure_completion_model_access(retired_free, ModelPlan::Paid).is_ok());
        }
        assert!(matches!(
            ensure_completion_model_access("glm-5-3", ModelPlan::Free),
            Err(ApiError::ModelNotAvailableOnPlan)
        ));
        assert!(ensure_completion_model_access("glm-5-3", ModelPlan::Paid).is_ok());
        assert!(matches!(
            ensure_completion_model_access("glm-5-3-flash", ModelPlan::Free),
            Err(ApiError::ModelNotAvailableOnPlan)
        ));
        assert!(ensure_completion_model_access("glm-5-3-flash", ModelPlan::Paid).is_ok());
        assert!(matches!(
            ensure_completion_model_access(
                crate::model_config::AUTO_POWERFUL_MODEL_ID,
                ModelPlan::Free
            ),
            Err(ApiError::ModelNotAvailableOnPlan)
        ));
        // Plan access does not replace normal model validation. Unknown IDs
        // continue to the existing provider-routing validation path.
        assert!(ensure_completion_model_access("not-a-real-model", ModelPlan::Free).is_ok());
    }

    fn validated_tts_payload(body: Value) -> Result<Value, ApiError> {
        let input: TTSRequest = serde_json::from_value(body).map_err(|_| ApiError::BadRequest)?;
        input.validate()?;
        Ok(serde_json::to_value(input).unwrap())
    }

    #[test]
    fn tts_defaults_and_shipped_read_aloud_chunks_are_preserved() {
        assert_eq!(
            validated_tts_payload(json!({"input": "Hello"})).unwrap(),
            json!({"input": "Hello", "model": "voxtral-tts", "voice": "neutral_female"})
        );
        for (voice, speed) in [
            ("fr_female", 0.5),
            ("casual_female", 1.2),
            ("neutral_male", 2.0),
        ] {
            // Both clients chunk on words. A voice selection and the current
            // speed accompany every chunk, not just the first one.
            for word in ["internationalization", "次の段落です"] {
                let body = json!({
                    "input": vec![word; 300].join(" "),
                    "model": "voxtral-tts",
                    "voice": voice,
                    "speed": speed
                });
                assert_eq!(validated_tts_payload(body.clone()).unwrap(), body);
            }
        }
        let sdk = json!({"input":"Hello", "model":"voxtral-tts", "voice":"af_sky", "response_format":"mp3"});
        assert_eq!(validated_tts_payload(sdk.clone()).unwrap(), sdk);
    }

    #[test]
    fn tts_limits_whole_chunks_even_when_clients_split_by_word_count() {
        let word = "a".repeat(32);
        let long_chunk = format!("{}.", vec![word; 300].join(" "));
        assert!(validated_tts_payload(json!({"input": long_chunk})).is_ok());

        // Work can send an entire unbroken paragraph. Count Unicode scalar
        // values so a multibyte language gets the same allowance as ASCII.
        assert!(validated_tts_payload(json!({"input": "文".repeat(100_000)})).is_ok());
        // Research splits individual words over 1,000 characters but can still
        // pack several very long words into a single request.
        let grouped = vec!["a".repeat(1_000); 10].join(" ");
        assert!(validated_tts_payload(json!({"input": grouped})).is_ok());
        for input in ["文".repeat(100_001), vec!["a".repeat(1_000); 100].join(" ")] {
            assert!(matches!(
                validated_tts_payload(json!({"input": input})),
                Err(ApiError::PayloadTooLarge)
            ));
        }
    }

    #[test]
    fn tts_rejects_unrecognized_controls_and_invalid_fields() {
        for body in [
            json!({"input":" \n\t"}),
            json!({"input":123}),
            json!({"voice":"neutral_female"}),
            json!({"input":"hi", "model":"qwen3-tts"}),
            json!({"input":"hi", "model":"a".repeat(1_024)}),
            json!({"input":"hi", "model":null}),
            json!({"input":"hi", "voice":null}),
            json!({"input":"hi", "voice":"https://example.org/voice"}),
            json!({"input":"hi", "voice":"a".repeat(65)}),
            json!({"input":"hi", "speed":0.49}),
            json!({"input":"hi", "speed":2.01}),
            json!({"input":"hi", "speed":"1.2"}),
            json!({"input":"hi", "response_format":"sse"}),
            json!({"input":"hi", "response_format":"a".repeat(1_024)}),
            json!({"input":"hi", "stream":true}),
            json!({"input":"hi", "references":[{"audio_path":"sample"}]}),
            json!({"input":"hi", "ref_audio":"sample"}),
            json!({"input":"hi", "speaker":"sample"}),
            json!({"input":"hi", "extra_params":{"seed":1}}),
            json!({"input":"hi", "max_new_tokens":2048}),
        ] {
            assert!(matches!(
                validated_tts_payload(body),
                Err(ApiError::BadRequest)
            ));
        }
    }

    // A multi-chunk synthetic PCM stream. No real provider or credentials.
    fn speech_response(
        chunks: impl Iterator<Item = bytes::Bytes> + Send + 'static,
    ) -> ProviderResponse {
        let stream = futures_util::stream::iter(chunks.map(Ok::<_, std::io::Error>));
        ProviderResponse::Tinfoil(
            axum::http::Response::builder()
                .header(header::CONTENT_TYPE, "audio/wav")
                .body(reqwest::Body::wrap_stream(stream))
                .unwrap()
                .into(),
        )
    }

    #[tokio::test]
    async fn tts_success_logs_distinguish_json_from_audio_even_when_mislabeled() {
        for (mime, body, is_json) in [
            (
                "audio/wav",
                br#" {"error":"private-json"} "#.as_slice(),
                true,
            ),
            ("application/json", b"RIFF\0private-audio".as_slice(), false),
        ] {
            let upstream = ProviderResponse::Tinfoil(
                axum::http::Response::builder()
                    .header(header::CONTENT_TYPE, mime)
                    .body(reqwest::Body::from(body))
                    .unwrap()
                    .into(),
            );
            let (response, logs) =
                crate::log_redaction::capture_info_logs(tts_provider_response(upstream)).await;
            let response = response.unwrap();
            assert_eq!(response.headers()[header::CONTENT_TYPE], mime);
            let returned = axum::body::to_bytes(response.into_body(), MAX_TTS_RESPONSE_BYTES)
                .await
                .unwrap();
            assert_eq!(returned.as_ref(), body);
            assert_eq!(logs.contains("TTS synthesis succeeded"), !is_json);
            assert_eq!(
                logs.contains("TTS provider returned a successful JSON response"),
                is_json
            );
            assert!(!logs.contains("private-"));
            assert!(!logs.contains(mime));
            let size_field = if is_json {
                "response_bytes"
            } else {
                "audio_bytes"
            };
            assert!(logs.contains(&format!("{size_field}={}", body.len())));
        }
    }

    #[tokio::test]
    async fn tts_long_wav_round_trips_and_oversized_stream_fails_before_output() {
        // 300 words at 120 wpm and half speed, 24 kHz signed 16-bit mono.
        let seconds = 300;
        let bytes_per_second = 48_000;
        let data_len = (seconds * bytes_per_second) as u32;
        let mut header = b"RIFF".to_vec();
        header.extend_from_slice(&(36 + data_len).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
        header.extend_from_slice(&24_000u32.to_le_bytes());
        header.extend_from_slice(&48_000u32.to_le_bytes());
        header.extend_from_slice(b"\x02\0\x10\0data");
        header.extend_from_slice(&data_len.to_le_bytes());
        let audio = bytes::Bytes::from(vec![1; bytes_per_second]);
        let chunks =
            std::iter::once(bytes::Bytes::from(header)).chain(std::iter::repeat_n(audio, seconds));
        let response = tts_provider_response(speech_response(chunks))
            .await
            .unwrap();
        assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/wav");
        let wav = axum::body::to_bytes(response.into_body(), MAX_TTS_RESPONSE_BYTES)
            .await
            .unwrap();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(wav.len(), 44 + data_len as usize);

        let oversized = std::iter::repeat_n(
            bytes::Bytes::from_static(&[0; 65536]),
            MAX_TTS_RESPONSE_BYTES / 65536 + 1,
        );
        assert!(matches!(
            tts_provider_response(speech_response(oversized)).await,
            Err(ApiError::InternalServerError)
        ));
    }

    #[test]
    fn embeddings_are_closed_to_free_exhausted_and_unconfirmed_plans() {
        use crate::billing::ChatBillingAccess;
        let user = Uuid::nil();
        let access = |can_use, is_free| Some(ChatBillingAccess::for_tests(can_use, is_free));
        for is_guest in [false, true] {
            assert!(ensure_embeddings_access(user, is_guest, access(true, false)).is_ok());
            assert!(matches!(
                ensure_embeddings_access(user, is_guest, access(false, false)),
                Err(ApiError::UsageLimitReached)
            ));
            // Without a billing answer the plan is unknown: fail closed but retryable.
            assert!(matches!(
                ensure_embeddings_access(user, is_guest, None),
                Err(ApiError::ServiceUnavailable)
            ));
        }
        assert!(matches!(
            ensure_embeddings_access(user, false, access(true, true)),
            Err(ApiError::ModelNotAvailableOnPlan)
        ));
        assert!(matches!(
            ensure_embeddings_access(user, false, access(false, true)),
            Err(ApiError::UsageLimitReached)
        ));
        assert!(matches!(
            ensure_embeddings_access(user, true, access(true, true)),
            Err(ApiError::Unauthorized)
        ));
    }

    #[test]
    fn embeddings_accept_only_the_served_models_and_non_empty_input() {
        let request = |body: Value| serde_json::from_value::<EmbeddingRequest>(body).unwrap();
        assert!(validate_embedding_request(&request(json!({"input": "hello"}))).is_ok());
        assert_eq!(request(json!({"input": "hello"})).model, "nomic-embed-text");
        for model in ["qwen-embed-text", "nomic-embed-text"] {
            assert!(validate_embedding_request(&request(
                json!({"input": ["a", "b"], "model": model})
            ))
            .is_ok());
        }
        for body in [
            json!({"input": "hello", "model": "some-other-embedding-model"}),
            json!({"input": "hello", "model": ""}),
            json!({"input": "  "}),
            json!({"input": []}),
            json!({"input": ["ok", 42]}),
            json!({"input": [1, "bad"]}),
            json!({"input": [1, -2]}),
            json!({"input": [[1, 2], []]}),
            json!({"input": 7}),
            json!({"input": "hello", "dimensions": 0}),
            json!({"input": "hello", "dimensions": -1}),
            json!({"input": "hello", "dimensions": MAX_EMBEDDING_DIMENSIONS + 1}),
            json!({"input": "hello", "encoding_format": "xml"}),
        ] {
            assert!(matches!(
                validate_embedding_request(&request(body)),
                Err(ApiError::BadRequest)
            ));
        }

        // Preserve OpenAI embeddings array contracts (whitespace strings in
        // batches, flat token-ID arrays, nested token-ID batches).
        for body in [
            json!({"input": ["ok", "   "]}),
            json!({"input": [101, 202, 303]}),
            json!({"input": [[101, 202], [303]]}),
        ] {
            assert!(validate_embedding_request(&request(body)).is_ok());
        }

        // Valid dimensions and encoding formats
        assert!(validate_embedding_request(&request(json!({
            "input": "hello",
            "dimensions": 1024,
            "encoding_format": "float"
        })))
        .is_ok());
        assert!(validate_embedding_request(&request(json!({
            "input": ["a", "b"],
            "encoding_format": "base64"
        })))
        .is_ok());

        // Oversized inputs return 413 PayloadTooLarge
        assert!(matches!(
            validate_embedding_request(&request(json!({
                "input": "a".repeat(MAX_EMBEDDING_TOTAL_INPUT_BYTES + 1)
            }))),
            Err(ApiError::PayloadTooLarge)
        ));
        assert!(matches!(
            validate_embedding_request(&request(json!({
                "input": vec!["x"; MAX_EMBEDDING_INPUT_ITEMS + 1]
            }))),
            Err(ApiError::PayloadTooLarge)
        ));
        assert!(matches!(
            validate_embedding_request(&request(json!({
                "input": vec![1u64; MAX_EMBEDDING_TOTAL_TOKENS + 1]
            }))),
            Err(ApiError::PayloadTooLarge)
        ));
    }

    #[tokio::test]
    async fn tts_requires_plan_and_the_authenticated_usage_pool_without_debit() {
        use crate::billing::BillingClient;
        let user_id = Uuid::new_v4();
        assert!(matches!(
            ensure_paid_tts_access(None, user_id, AuthMethod::Jwt).await,
            Err(ApiError::ServiceUnavailable)
        ));
        // Give the pools opposite answers. A paid frontend allowance must
        // never substitute for a denied API request, or vice versa.
        for (free, frontend, api) in [
            (false, true, false),
            (false, false, true),
            (true, true, true),
        ] {
            let (url, server) = start_mock_provider(
                Router::new()
                    .route("/v1/admin/check-usage", get(move || async move {
                        Json(json!({"is_free": free, "can_use": frontend}))
                    }))
                    .route("/v2/admin/check-usage", get(move || async move {
                        Json(json!({"is_free": free, "frontend_can_use": frontend, "api_can_use": api}))
                    })),
            ).await;
            let billing = BillingClient::new("synthetic".into(), url);
            let key_id = Uuid::new_v4();
            for (method, allowed) in [
                (AuthMethod::Jwt, frontend),
                (AuthMethod::ApiKey { public_id: key_id }, api),
            ] {
                let result = ensure_paid_tts_access(Some(&billing), user_id, method).await;
                if allowed && !free {
                    assert!(result.is_ok());
                } else {
                    assert!(matches!(result, Err(ApiError::UsageLimitReached)));
                }
            }
            server.abort();
        }

        let (url, server) = start_mock_provider(
            Router::new().fallback(|| async { StatusCode::SERVICE_UNAVAILABLE }),
        )
        .await;
        let billing = BillingClient::new("synthetic".into(), url);
        for method in [
            AuthMethod::ApiKey {
                public_id: Uuid::new_v4(),
            },
            AuthMethod::Jwt,
        ] {
            assert!(matches!(
                ensure_paid_tts_access(Some(&billing), user_id, method).await,
                Err(ApiError::ServiceUnavailable)
            ));
        }
        server.abort();
    }

    #[test]
    fn extracts_sse_after_utf8_code_point_is_split_across_chunks() {
        let json = "{\"choices\":[{\"delta\":{\"content\":\"café\"}}]}";
        let event = format!("data: {json}\n\n").into_bytes();
        let split = event
            .windows(2)
            .position(|window| window == "é".as_bytes())
            .unwrap()
            + 1;
        let mut buffer = event[..split].to_vec();

        assert_eq!(extract_sse_frame(&mut buffer), None);

        buffer.extend_from_slice(&event[split..]);
        let frame = extract_sse_frame(&mut buffer).expect("complete SSE frame");

        assert_eq!(
            serde_json::from_slice::<Value>(&frame).unwrap(),
            json!(
                {"choices": [{"delta": {"content": "café"}}]}
            )
        );
        assert!(buffer.is_empty());
    }

    #[test]
    fn extracts_crlf_and_multiline_sse_data() {
        let mut buffer = b": keepalive\r\ndata: first\r\ndata: second\r\n\r\n".to_vec();

        assert_eq!(
            extract_sse_frame(&mut buffer),
            Some(b"first\nsecond".to_vec())
        );
        assert!(buffer.is_empty());
    }

    fn test_cache_policy(root_byte: u8, user_uuid: Uuid) -> CompletionCachePolicy {
        CompletionCachePolicy::for_request(
            Some(CacheNamespaceRoot::from_bytes([root_byte; 32])),
            user_uuid,
        )
        .expect("a cache root yields a cache policy")
    }

    #[test]
    fn tinfoil_cache_namespace_replaces_client_values_and_is_not_operator_computable() {
        use sha2::{Digest, Sha256};

        let user_uuid = Uuid::from_u128(42);
        let expected = derive_provider_cache_namespaces(
            &CacheNamespaceRoot::from_bytes([0x55; 32]),
            user_uuid,
        )
        .tinfoil_user_cache_secret();
        let mut body = serde_json::Map::from_iter([
            ("model".to_string(), json!("glm-5-3-flash")),
            ("cache_salt".to_string(), json!("user-supplied")),
            ("user_cache_secret".to_string(), json!("client-controlled")),
            ("messages".to_string(), json!([])),
        ]);

        apply_provider_managed_request_fields(
            &mut body,
            ProviderId::Tinfoil.as_str(),
            &test_cache_policy(0x55, user_uuid),
        );

        assert_eq!(body.get("model"), Some(&json!("glm-5-3-flash")));
        assert_eq!(body.get("messages"), Some(&json!([])));
        assert!(!body.contains_key(PROVIDER_MANAGED_CACHE_SALT_FIELD));
        assert_eq!(
            body.get(PROVIDER_MANAGED_USER_CACHE_SECRET_FIELD),
            Some(&json!(expected))
        );
        // A namespace anyone can compute from the user identifier alone would
        // let the operator correlate or probe a user's cache.
        assert_ne!(
            body.get(PROVIDER_MANAGED_USER_CACHE_SECRET_FIELD),
            Some(&json!(hex::encode(Sha256::digest(user_uuid.as_bytes()))))
        );
    }

    #[test]
    fn strips_cache_fields_from_other_providers() {
        let mut body = serde_json::Map::from_iter([
            ("cache_salt".to_string(), json!("user-supplied")),
            ("user_cache_secret".to_string(), json!("client-controlled")),
        ]);

        apply_provider_managed_request_fields(
            &mut body,
            "other-provider",
            &test_cache_policy(0x55, Uuid::from_u128(42)),
        );

        assert!(!body.contains_key(PROVIDER_MANAGED_CACHE_SALT_FIELD));
        assert!(!body.contains_key(PROVIDER_MANAGED_USER_CACHE_SECRET_FIELD));
    }

    #[test]
    fn continuum_cache_salt_replaces_caller_fields() {
        let user_uuid = Uuid::from_u128(42);
        let expected = derive_provider_cache_namespaces(
            &CacheNamespaceRoot::from_bytes([0x55; 32]),
            user_uuid,
        )
        .continuum_cache_salt();
        let policy = test_cache_policy(0x55, user_uuid);
        for caller_salt in [
            Value::Null,
            json!(""),
            json!("caller-controlled"),
            json!("x".repeat(64)),
            json!(42),
            json!({"nested": "value"}),
        ] {
            let mut body = serde_json::Map::from_iter([
                ("model".to_string(), json!("provider-model")),
                ("cache_salt".to_string(), caller_salt),
                ("user_cache_secret".to_string(), json!("caller-controlled")),
                ("messages".to_string(), json!([])),
            ]);
            apply_provider_managed_request_fields(
                &mut body,
                ProviderId::Continuum.as_str(),
                &policy,
            );
            assert_eq!(body.get("cache_salt"), Some(&json!(expected)));
            assert!(!body.contains_key("user_cache_secret"));
            assert_eq!(body.get("model"), Some(&json!("provider-model")));
            assert_eq!(body.get("messages"), Some(&json!([])));
        }

        // Every turn, including internal exact-route completions, passes
        // through this same boundary with the original cache policy.
        let mut body = serde_json::Map::new();
        for turn_policy in [&policy, &policy.clone()] {
            apply_provider_managed_request_fields(
                &mut body,
                ProviderId::Continuum.as_str(),
                turn_policy,
            );
            assert_eq!(body.get("cache_salt"), Some(&json!(expected)));
        }
    }

    #[test]
    fn completion_cache_policy_requires_a_root_and_binds_verified_identity() {
        let user = Uuid::from_u128(1);
        assert!(matches!(
            CompletionCachePolicy::for_request(None, user),
            Err(ApiError::BadRequest)
        ));

        let mut first = serde_json::Map::new();
        apply_provider_managed_request_fields(
            &mut first,
            ProviderId::Continuum.as_str(),
            &test_cache_policy(0x42, user),
        );
        for (other_user, other_root) in [(Uuid::from_u128(2), 0x42), (user, 0x24)] {
            let mut other = serde_json::Map::new();
            apply_provider_managed_request_fields(
                &mut other,
                ProviderId::Continuum.as_str(),
                &test_cache_policy(other_root, other_user),
            );
            assert_ne!(first.get("cache_salt"), other.get("cache_salt"));
        }
    }

    #[test]
    fn extracts_cached_prompt_tokens_from_openai_usage_details() {
        let response = json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 20,
                "total_tokens": 120,
                "prompt_tokens_details": {
                    "cached_tokens": 42
                }
            }
        });

        let usage = extract_usage(&response).expect("usage should parse");

        assert_eq!(usage.prompt_tokens, 100);
        assert_eq!(usage.completion_tokens, 20);
        assert_eq!(usage.cached_prompt_tokens, Some(42));
    }

    #[test]
    fn prompt_only_usage_defaults_completion_tokens_to_zero() {
        let response = json!({
            "usage": {
                "prompt_tokens": 100
            }
        });

        let usage = extract_usage(&response).expect("usage should parse");

        assert_eq!(usage.prompt_tokens, 100);
        assert_eq!(usage.completion_tokens, 0);
    }

    #[test]
    fn negative_completion_usage_defaults_to_zero() {
        let response = json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": -1
            }
        });

        let usage = extract_usage(&response).expect("prompt usage should parse");

        assert_eq!(usage.completion_tokens, 0);
    }

    #[test]
    fn cached_prompt_tokens_are_optional_in_usage_details() {
        let response = json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 20,
                "total_tokens": 120
            }
        });

        let usage = extract_usage(&response).expect("usage should parse");

        assert_eq!(usage.cached_prompt_tokens, None);
    }

    #[test]
    fn cached_prompt_tokens_are_clamped_to_prompt_tokens() {
        let response = json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": 20,
                "total_tokens": 120,
                "prompt_tokens_details": {
                    "cached_tokens": 150
                }
            }
        });

        let usage = extract_usage(&response).expect("usage should parse");

        assert_eq!(usage.prompt_tokens, 100);
        assert_eq!(usage.cached_prompt_tokens, Some(100));
    }

    #[test]
    fn completion_tokens_are_clamped_to_i32_range() {
        let response = json!({
            "usage": {
                "prompt_tokens": 100,
                "completion_tokens": i64::MAX,
                "total_tokens": i64::MAX
            }
        });

        let usage = extract_usage(&response).expect("usage should parse");

        assert_eq!(usage.completion_tokens, i32::MAX);
    }

    #[test]
    fn client_app_usage_fixture_preserves_the_producer_wire_contract() {
        let expected: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/client-app-usage.json"))
                .unwrap();
        let mut event = build_usage_event(
            Uuid::parse_str(expected["user_id"].as_str().unwrap()).unwrap(),
            CompletionUsage {
                prompt_tokens: 100,
                completion_tokens: 20,
                cached_prompt_tokens: Some(42),
            },
            BigDecimal::from_str("0.001").unwrap(),
            "maple".to_owned(),
            &BillingContext::new(
                AuthMethod::Jwt,
                "deepseek-v4-1-flash".to_owned(),
                Some(crate::client_app::ClientApp::Work),
            ),
        );
        // The production builder keeps generating independent idempotency IDs.
        assert!(!event.event_id.is_nil());
        event.event_id = Uuid::parse_str(expected["event_id"].as_str().unwrap()).unwrap();
        event.chat_time =
            chrono::DateTime::parse_from_rfc3339(expected["chat_time"].as_str().unwrap())
                .unwrap()
                .with_timezone(&Utc);
        assert_eq!(serde_json::to_value(event).unwrap(), expected);
    }

    #[test]
    fn client_app_attribution_preserves_authentication_and_usage_fields() {
        let key_id = Uuid::new_v4();
        for auth_method in [AuthMethod::Jwt, AuthMethod::ApiKey { public_id: key_id }] {
            for client_app in [
                None,
                Some(crate::client_app::ClientApp::Chat),
                Some(crate::client_app::ClientApp::Proxy),
                Some(crate::client_app::ClientApp::Work),
            ] {
                let billing =
                    BillingContext::new(auth_method, "deepseek-v4-1-flash".to_owned(), client_app);
                let event = build_usage_event(
                    Uuid::new_v4(),
                    CompletionUsage {
                        prompt_tokens: 100,
                        completion_tokens: 20,
                        cached_prompt_tokens: Some(42),
                    },
                    BigDecimal::from_str("0.001").unwrap(),
                    "maple".to_owned(),
                    &billing,
                );
                assert_eq!(event.is_api_request, auth_method.is_api_key());
                assert_eq!(event.api_key_id, auth_method.api_key_id());
                assert_eq!(event.client_app, client_app);
                assert_eq!(event.input_tokens, 100);
                assert_eq!(event.output_tokens, 20);
                assert_eq!(event.cached_input_tokens, Some(42));
                assert_eq!(event.estimated_cost, BigDecimal::from_str("0.001").unwrap());
            }
        }
    }

    #[test]
    fn cached_prompt_tokens_are_mapped_to_sqs_cached_input_tokens() {
        let usage = CompletionUsage {
            prompt_tokens: 100,
            completion_tokens: 20,
            cached_prompt_tokens: Some(42),
        };

        let key_id = Uuid::new_v4();
        let event = build_usage_event(
            Uuid::parse_str("6142db59-fc0c-413d-8792-579fc1457fe2").unwrap(),
            usage,
            BigDecimal::from_str("0.001").unwrap(),
            "continuum".to_string(),
            &BillingContext::new(
                AuthMethod::ApiKey { public_id: key_id },
                "glm-5-3-flash".to_string(),
                Some(crate::client_app::ClientApp::Work),
            ),
        );

        assert_eq!(event.input_tokens, 100);
        assert_eq!(event.output_tokens, 20);
        assert_eq!(event.cached_input_tokens, Some(42));
        assert!(event.is_api_request);
        assert_eq!(event.api_key_id, Some(key_id));
        assert_eq!(event.client_app, Some(crate::client_app::ClientApp::Work));
        assert_eq!(event.provider_name, "continuum");
        assert_eq!(event.model_name, "glm-5-3-flash");
    }

    #[test]
    fn route_identity_is_preserved_in_usage_events() {
        let usage = CompletionUsage {
            prompt_tokens: 100,
            completion_tokens: 20,
            cached_prompt_tokens: Some(42),
        };

        for (provider, public_model) in [
            ("tinfoil", "gpt-oss-120b"),
            ("tinfoil", "deepseek-v4-1-flash"),
            ("maple", "deepseek-v4-1-flash"),
            ("maple", "deepseek-v4-1-flash-1017-uncensored"),
            ("tinfoil", "kimi-k3-1-pro"),
            ("maple", "kimi-k3-1-pro"),
            ("tinfoil", "glm-5-3"),
            ("tinfoil", "glm-5-3-flash"),
            ("continuum", "glm-5-3-flash"),
            ("continuum", "glm-5-3"),
        ] {
            let event = build_usage_event(
                Uuid::parse_str("6142db59-fc0c-413d-8792-579fc1457fe2").unwrap(),
                usage.clone(),
                BigDecimal::from_str("0.001").unwrap(),
                provider.to_string(),
                &BillingContext::new(AuthMethod::Jwt, public_model.to_string(), None),
            );

            assert_eq!(event.provider_name, provider);
            assert_eq!(event.model_name, public_model);
            assert_eq!(event.input_tokens, 100);
            assert_eq!(event.output_tokens, 20);
            assert_eq!(event.cached_input_tokens, Some(42));
        }
    }

    #[test]
    fn provider_model_ids_are_canonicalized_in_client_responses() {
        for (provider_model, public_model) in [
            ("glm-5.3-flash", "glm-5-3-flash"),
            ("glm-5.3", "glm-5-3"),
            ("kimi-k3-1-pro", "kimi-k3-1-pro"),
            ("glm-5-3-flash", "glm-5-3-flash"),
        ] {
            let mut response = json!({
                "id": "completion-id",
                "model": provider_model,
                "choices": [],
            });

            canonicalize_response_model(&mut response, public_model);

            assert_eq!(response["model"], public_model);
            assert_eq!(response["id"], "completion-id");
            assert_eq!(response["choices"], json!([]));
        }

        let mut response_without_model = json!({"choices": []});
        canonicalize_response_model(&mut response_without_model, "glm-5-3-flash");
        assert!(response_without_model.get("model").is_none());
    }

    #[test]
    fn continuum_reasoning_content_copies_are_folded_into_reasoning() {
        // Non-streaming: Continuum sends both fields with identical text.
        let mut response = json!({
            "model": "glm-5.3",
            "choices": [{
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": "391",
                    "reasoning": "17 * 23 = 391",
                    "reasoning_content": "17 * 23 = 391"
                },
                "finish_reason": "stop"
            }],
            "usage": {"completion_tokens": 12}
        });
        canonicalize_completion_response(&mut response, "glm-5-3");
        assert_eq!(response["model"], "glm-5-3");
        let message = &response["choices"][0]["message"];
        assert_eq!(message["reasoning"], "17 * 23 = 391");
        assert!(message.get("reasoning_content").is_none());
        assert_eq!(message["content"], "391");
        assert_eq!(response["usage"]["completion_tokens"], 12);

        // Streaming: every delta carries the copy too.
        let mut chunk = json!({
            "model": "glm-5.3",
            "choices": [{
                "index": 0,
                "delta": {"reasoning": "17 * ", "reasoning_content": "17 * "},
                "finish_reason": null
            }]
        });
        canonicalize_completion_response(&mut chunk, "glm-5-3");
        assert_eq!(chunk["choices"][0]["delta"], json!({"reasoning": "17 * "}));

        // Thinking off: both fields are null on Continuum; neither survives.
        let mut off = json!({
            "choices": [{"delta": {"content": "391", "reasoning": null, "reasoning_content": null}}]
        });
        canonicalize_completion_response(&mut off, "glm-5-3");
        assert_eq!(
            off["choices"][0]["delta"],
            json!({"content": "391", "reasoning": null})
        );
    }

    #[test]
    fn a_route_that_only_sends_the_old_reasoning_name_is_normalized() {
        let mut response = json!({
            "choices": [{"message": {"role": "assistant", "content": "391", "reasoning_content": "think"}}]
        });
        canonicalize_completion_response(&mut response, "glm-5-3");
        assert_eq!(
            response["choices"][0]["message"],
            json!({"role": "assistant", "content": "391", "reasoning": "think"})
        );
    }

    #[test]
    fn payloads_without_reasoning_fields_are_untouched_by_canonicalization() {
        for payload in [
            json!({"choices": [{"delta": {"content": "hi"}}]}),
            json!({"choices": [{"message": {"role": "assistant", "content": "hi", "reasoning": "r"}}]}),
            json!({"choices": [], "usage": {"completion_tokens": 1}}),
            json!({"usage": {"completion_tokens": 1}}),
            json!({"choices": "not-an-array"}),
        ] {
            let mut canonical = payload.clone();
            canonicalize_completion_response(&mut canonical, "glm-5-3");
            assert_eq!(canonical, payload);
        }
    }

    fn stream_usage_chunk(
        prompt_tokens: i32,
        completion_tokens: i32,
        cached_prompt_tokens: Option<i32>,
        finish_reason: Option<&str>,
        usage_only: bool,
    ) -> Value {
        let mut usage = json!({
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "total_tokens": prompt_tokens + completion_tokens,
        });
        if let Some(cached_prompt_tokens) = cached_prompt_tokens {
            usage["prompt_tokens_details"] = json!({
                "cached_tokens": cached_prompt_tokens,
            });
        }

        let choices = if usage_only {
            json!([])
        } else {
            json!([{
                "index": 0,
                "delta": {},
                "finish_reason": finish_reason,
            }])
        };

        json!({
            "choices": choices,
            "usage": usage,
        })
    }

    fn assert_usage(
        usage: CompletionUsage,
        prompt_tokens: i32,
        completion_tokens: i32,
        cached_prompt_tokens: Option<i32>,
    ) {
        assert_eq!(usage.prompt_tokens, prompt_tokens);
        assert_eq!(usage.completion_tokens, completion_tokens);
        assert_eq!(usage.cached_prompt_tokens, cached_prompt_tokens);
    }

    #[test]
    fn continuum_cache_details_after_finish_reason_are_preserved() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(20_208, 43, None, None, false));
        accumulator.observe(&stream_usage_chunk(20_208, 44, None, Some("stop"), false));
        accumulator.observe(&stream_usage_chunk(20_208, 44, Some(20_128), None, true));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("provider [DONE] should finalize usage");
        assert_usage(usage, 20_208, 44, Some(20_128));
        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .is_none());
    }

    #[test]
    fn tinfoil_usage_only_frame_without_cache_finalizes_once() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(30_823, 64, None, Some("length"), false));
        accumulator.observe(&stream_usage_chunk(30_823, 64, None, None, true));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("provider [DONE] should finalize usage");
        assert_usage(usage, 30_823, 64, None);
        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::EndOfStream)
            .is_none());
    }

    #[test]
    fn cumulative_delta_usage_is_not_summed_or_finalized_more_than_once() {
        let mut accumulator = StreamUsageAccumulator::default();
        for completion_tokens in 0..=100 {
            accumulator.observe(&stream_usage_chunk(
                500,
                completion_tokens,
                None,
                None,
                false,
            ));
        }
        accumulator.observe(&stream_usage_chunk(500, 100, None, Some("stop"), false));
        accumulator.observe(&stream_usage_chunk(500, 100, Some(480), None, true));
        accumulator.observe(&stream_usage_chunk(500, 100, Some(480), None, true));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("provider [DONE] should finalize usage");
        assert_usage(usage, 500, 100, Some(480));
        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .is_none());
        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .is_none());
    }

    #[test]
    fn regressing_cumulative_usage_preserves_highest_totals() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(500, 100, None, None, false));
        accumulator.observe(&stream_usage_chunk(400, 0, None, Some("stop"), true));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("provider [DONE] should finalize usage");
        assert_usage(usage, 500, 100, None);
    }

    #[test]
    fn provider_done_uses_finish_usage_when_usage_only_frame_is_missing() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(400, 20, None, Some("stop"), false));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("[DONE] should use the latest available totals");
        assert_usage(usage, 400, 20, None);
    }

    #[test]
    fn end_of_stream_after_finish_reason_uses_terminal_fallback() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(400, 20, None, Some("stop"), false));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::EndOfStream)
            .expect("terminal EOF should preserve existing billing behavior");
        assert_usage(usage, 400, 20, None);
    }

    #[test]
    fn interruption_before_terminal_signal_does_not_finalize_usage() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(400, 19, None, None, false));

        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::TransportError)
            .is_none());
        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::Timeout)
            .is_none());
    }

    #[test]
    fn interruption_after_terminal_signal_finalizes_once() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(400, 20, None, Some("stop"), false));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::TransportError)
            .expect("terminal transport failure should retain usage");
        assert_usage(usage, 400, 20, None);
        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::InvalidData)
            .is_none());
    }

    #[test]
    fn cached_tokens_survive_later_usage_that_omits_details() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(120, 1, Some(96), None, false));
        accumulator.observe(&stream_usage_chunk(120, 2, None, Some("stop"), false));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("provider [DONE] should finalize usage");
        assert_usage(usage, 120, 2, Some(96));
    }

    #[test]
    fn later_explicit_zero_cached_tokens_is_authoritative() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(120, 1, Some(96), None, false));
        accumulator.observe(&stream_usage_chunk(120, 1, Some(0), None, true));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("provider [DONE] should finalize usage");
        assert_usage(usage, 120, 1, Some(0));
    }

    #[test]
    fn partial_usage_observation_does_not_erase_final_totals() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(400, 20, None, Some("stop"), false));
        accumulator.observe(&json!({
            "choices": [],
            "usage": {
                "prompt_tokens_details": {
                    "cached_tokens": 300,
                }
            }
        }));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("partial final usage should merge with prior totals");
        assert_usage(usage, 400, 20, Some(300));
    }

    #[test]
    fn empty_usage_observation_does_not_erase_final_totals() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(400, 20, None, Some("stop"), false));
        accumulator.observe(&json!({
            "choices": [],
            "usage": {},
        }));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("empty final usage should not erase prior totals");
        assert_usage(usage, 400, 20, None);
    }

    #[test]
    fn prompt_only_usage_is_not_dropped() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(33, 0, None, None, true));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("non-zero prompt usage should be retained");
        assert_usage(usage, 33, 0, None);
    }

    #[test]
    fn stream_prompt_only_usage_preserves_prompt_tokens() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&json!({
            "choices": [{ "finish_reason": "tool_calls" }],
            "usage": { "prompt_tokens": 33 }
        }));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("non-zero prompt usage should be retained");
        assert_eq!(usage.prompt_tokens, 33);
        assert_eq!(usage.completion_tokens, 0);
    }

    #[test]
    fn provider_done_is_authoritative_without_finish_reason() {
        let mut accumulator = StreamUsageAccumulator::default();
        accumulator.observe(&stream_usage_chunk(80, 3, None, None, false));

        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::EndOfStream)
            .is_none());
        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("explicit [DONE] should finalize the latest usage");
        assert_usage(usage, 80, 3, None);
    }

    #[test]
    fn consumer_drop_mid_stream_bills_observed_continuous_usage_once() {
        let mut accumulator = StreamUsageAccumulator::with_fallback_prompt_tokens(250);
        accumulator.observe(&json!({
            "choices": [{"delta": {"content": "hello"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 1, "prompt_tokens_details": {"cached_tokens": 200}}
        }));
        accumulator.observe(&json!({
            "choices": [{"delta": {"content": " world"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 2}
        }));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .expect("mid-stream disconnect must bill observed continuous usage");
        assert_usage(usage, 500, 2, Some(200));
        // Finalization is idempotent: no double billing.
        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .is_none());
        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .is_none());
    }

    #[test]
    fn consumer_drop_mid_stream_without_upstream_usage_uses_deterministic_fallback() {
        let mut accumulator = StreamUsageAccumulator::with_fallback_prompt_tokens(320);
        accumulator.observe(&json!({
            "choices": [{"delta": {"reasoning": "Let me think carefully", "reasoning_content": "Let me think carefully"}, "finish_reason": null}]
        }));
        accumulator.observe(&json!({
            "choices": [{"delta": {"content": "Hello, world!"}, "finish_reason": null}]
        }));
        accumulator.observe(&json!({
            "choices": [{"delta": {"tool_calls": [{"function": {"name": "read_file", "arguments": "{\"path\":\"/tmp/a\"}"}}]}, "finish_reason": null}]
        }));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .expect("mid-stream disconnect without upstream usage must bill fallback estimate");
        assert_eq!(usage.prompt_tokens, 320);
        // Must count reasoning once (not double-counting reasoning_content), plus content + tool call.
        let expected_completion = count_tokens("Let me think carefully")
            + count_tokens("Hello, world!")
            + count_tokens("read_file")
            + count_tokens("{\"path\":\"/tmp/a\"}");
        assert_eq!(usage.completion_tokens, expected_completion as i32);
        assert_eq!(usage.cached_prompt_tokens, None);
        assert!(accumulator
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .is_none());
    }

    #[test]
    fn consumer_drop_after_early_partial_usage_bills_subsequent_unreported_chunks() {
        let mut accumulator = StreamUsageAccumulator::with_fallback_prompt_tokens(250);
        // Chunk 1 reports authoritative usage (1 completion token).
        accumulator.observe(&json!({
            "choices": [{"delta": {"content": "hello"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 1000, "completion_tokens": 1}
        }));
        // Chunks 2..3 omit usage before the client disconnects.
        accumulator.observe(&json!({
            "choices": [{"delta": {"content": " world"}, "finish_reason": null}]
        }));
        accumulator.observe(&json!({
            "choices": [{"delta": {"content": " from maple"}, "finish_reason": null}]
        }));

        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .expect("disconnect after partial usage must include subsequent chunks");
        let extra = count_tokens(" world") + count_tokens(" from maple");
        assert_usage(usage, 1000, 1 + extra as i32, None);

        // When upstream resumes reporting usage on a later chunk, the delta resets to 0.
        let mut exact_again = StreamUsageAccumulator::with_fallback_prompt_tokens(250);
        exact_again.observe(&json!({
            "choices": [{"delta": {"content": "hello"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 1000, "completion_tokens": 1}
        }));
        exact_again.observe(&json!({
            "choices": [{"delta": {"content": " world"}, "finish_reason": null}]
        }));
        exact_again.observe(&json!({
            "choices": [{"delta": {"content": "!"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 1000, "completion_tokens": 3}
        }));
        let exact_usage = exact_again
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .expect("authoritative usage resets delta");
        assert_usage(exact_usage, 1000, 3, None);
    }

    #[test]
    fn consumer_drop_during_prefill_bills_fallback_prompt_tokens() {
        let mut accumulator = StreamUsageAccumulator::with_fallback_prompt_tokens(12_345);
        let usage = accumulator
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .expect("prefill-stage client disconnect must bill prompt fallback");
        assert_usage(usage, 12_345, 0, None);
    }

    #[test]
    fn ensure_stream_usage_injects_continuous_usage_stats_for_streaming_only() {
        let mut streaming = json!({"model": "deepseek-v4-1-flash-1214", "stream": true})
            .as_object()
            .unwrap()
            .clone();
        ensure_stream_usage(&mut streaming);
        assert_eq!(
            streaming["stream_options"],
            json!({"include_usage": true, "continuous_usage_stats": true})
        );

        let mut non_streaming = json!({"model": "deepseek-v4-1-flash-1214", "stream": false})
            .as_object()
            .unwrap()
            .clone();
        ensure_stream_usage(&mut non_streaming);
        assert!(non_streaming.get("stream_options").is_none());
    }

    #[tokio::test]
    async fn public_stream_usage_modes_enforce_openai_framing_contract() {
        let sse = concat!(
            "data: {\"id\":\"1\",\"model\":\"upstream\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":1}}\n\n",
            "data: {\"id\":\"1\",\"model\":\"upstream\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"!\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":2}}\n\n",
            "data: {\"id\":\"1\",\"model\":\"upstream\",\"choices\":[],\"usage\":{\"prompt_tokens\":100,\"completion_tokens\":2,\"prompt_tokens_details\":{\"cached_tokens\":80}}}\n\n",
            "data: [DONE]\n\n"
        );

        let pinned = pinned_test_completion();

        // 1. SuppressAll (caller omitted stream_options.include_usage or set false):
        //    - Usage stripped from ALL choice chunks (including finish_reason).
        //    - Synthetic `choices: []` usage-only chunk suppressed so OpenAI Python
        //      clients indexing `chunk.choices[0]` never raise IndexError.
        //    - Internal billing still captures exact authoritative usage (100, 2, Some(80)).
        let (trace, server) = call_mock_provider(static_sse_app(sse)).await;
        let response = trace.result.expect("mock stream start");
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(16);
        let result = process_completion_stream_with_options(
            response,
            "deepseek-v4-1-flash-1214",
            attempt,
            &tx,
            Duration::from_secs(1),
            None,
            None,
            50,
            PublicStreamUsageMode::SuppressAll,
        )
        .await;
        drop(tx);
        server.abort();

        let mut chunks = Vec::new();
        while let Some(CompletionChunk::StreamChunk(c)) = rx.recv().await {
            chunks.push(c);
        }
        assert_eq!(
            chunks.len(),
            2,
            "usage-only choices:[] chunk must be suppressed"
        );
        assert!(chunks[0].get("usage").is_none());
        assert!(
            chunks[1].get("usage").is_none(),
            "finish_reason chunk must not carry usage"
        );
        assert_eq!(chunks[1]["choices"][0]["finish_reason"], "stop");
        assert_usage(
            result.usage.expect("internal billing usage"),
            100,
            2,
            Some(80),
        );

        // 2. FinalAggregateOnly (caller set `stream_options.include_usage: true`):
        //    - Usage stripped from ALL non-empty choice chunks (including finish_reason)
        //      so LangChain/OpenAI clients never double-count cumulative totals.
        //    - Exactly ONE final `choices: []` aggregate usage frame emitted.
        let (trace, server) = call_mock_provider(static_sse_app(sse)).await;
        let response = trace.result.expect("mock stream start");
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(16);
        let result = process_completion_stream_with_options(
            response,
            "deepseek-v4-1-flash-1214",
            attempt,
            &tx,
            Duration::from_secs(1),
            None,
            None,
            50,
            PublicStreamUsageMode::FinalAggregateOnly,
        )
        .await;
        drop(tx);
        server.abort();

        let mut chunks = Vec::new();
        while let Some(CompletionChunk::StreamChunk(c)) = rx.recv().await {
            chunks.push(c);
        }
        assert_eq!(chunks.len(), 3);
        assert!(chunks[0].get("usage").is_none());
        assert!(
            chunks[1].get("usage").is_none(),
            "finish_reason chunk must not duplicate usage when include_usage=true"
        );
        assert_eq!(chunks[2]["choices"], json!([]));
        assert_eq!(
            chunks[2]["usage"]["prompt_tokens_details"]["cached_tokens"],
            80
        );
        assert_usage(
            result.usage.expect("internal billing usage"),
            100,
            2,
            Some(80),
        );

        // 3. Continuous (caller explicitly set `continuous_usage_stats: true`):
        //    - All intermediate, finish_reason, and final usage frames preserved.
        let (trace, server) = call_mock_provider(static_sse_app(sse)).await;
        let response = trace.result.expect("mock stream start");
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(16);
        let result = process_completion_stream_with_options(
            response,
            "deepseek-v4-1-flash-1214",
            attempt,
            &tx,
            Duration::from_secs(1),
            None,
            None,
            50,
            PublicStreamUsageMode::Continuous,
        )
        .await;
        drop(tx);
        server.abort();

        let mut chunks = Vec::new();
        while let Some(CompletionChunk::StreamChunk(c)) = rx.recv().await {
            chunks.push(c);
        }
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0]["usage"]["completion_tokens"], 1);
        assert_eq!(chunks[1]["usage"]["completion_tokens"], 2);
        assert_eq!(chunks[2]["usage"]["completion_tokens"], 2);
        assert_usage(result.usage.unwrap(), 100, 2, Some(80));
    }

    #[tokio::test]
    async fn mid_stream_consumer_disconnect_bills_consumed_tokens_without_waiting_for_done() {
        let gate = Arc::new(tokio::sync::Notify::new());
        let gate_provider = Arc::clone(&gate);
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let gate = Arc::clone(&gate_provider);
                async move {
                    let body = async_stream::stream! {
                        yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                            b"data: {\"choices\":[{\"delta\":{\"content\":\"secret\"},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":4096,\"completion_tokens\":1}}\n\n"
                        ));
                        yield Ok(bytes::Bytes::from_static(
                            b"data: {\"choices\":[{\"delta\":{\"content\":\" answer\"},\"finish_reason\":null}],\"usage\":{\"prompt_tokens\":4096,\"completion_tokens\":2}}\n\n"
                        ));
                        gate.notified().await;
                        yield Ok(bytes::Bytes::from_static(b"data: [DONE]\n\n"));
                    };
                    axum::http::Response::builder()
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(axum::body::Body::from_stream(body))
                        .unwrap()
                }
            }),
        );
        let (trace, server) = call_mock_provider(app).await;
        let response = trace.result.expect("mock stream start");
        let pinned = pinned_test_completion();
        let attempt = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let (tx, mut rx) = mpsc::channel(4);
        let processor = tokio::spawn(async move {
            process_completion_stream_with_options(
                response,
                "deepseek-v4-1-flash-1214",
                attempt,
                &tx,
                Duration::from_secs(30),
                None,
                None,
                1000,
                PublicStreamUsageMode::SuppressAll,
            )
            .await
        });

        // Client reads 2 chunks (without intermediate usage exposed) and then disconnects early.
        let c1 = rx.recv().await.expect("first chunk");
        let c2 = rx.recv().await.expect("second chunk");
        assert!(matches!(c1, CompletionChunk::StreamChunk(ref v) if v.get("usage").is_none()));
        assert!(matches!(c2, CompletionChunk::StreamChunk(ref v) if v.get("usage").is_none()));
        drop(rx);

        let result = timeout(Duration::from_secs(2), processor)
            .await
            .expect("disconnect should stop immediately")
            .unwrap();
        server.abort();

        assert_eq!(
            result.finalization,
            StreamUsageFinalization::ConsumerDropped
        );
        let usage = result
            .usage
            .expect("mid-stream disconnect must still bill consumed tokens");
        assert_usage(usage, 4096, 2, None);
    }

    #[test]
    fn multi_choice_interleaved_continuous_usage_sums_per_choice_on_disconnect_and_reconciles_aggregate(
    ) {
        // Interleaved n=2 per-choice vLLM continuous usage (4 tokens on choice 0,
        // 3 tokens on choice 1): disconnecting before final `choices: []` frame
        // must bill 7 completion tokens (prompt counted once), NOT max(4, 3) = 4.
        let mut disconnect_acc = StreamUsageAccumulator::with_fallback_prompt_tokens(200);
        disconnect_acc.observe(&json!({
            "choices": [{"index": 0, "delta": {"content": "a b c d"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 4}
        }));
        disconnect_acc.observe(&json!({
            "choices": [{"index": 1, "delta": {"content": "x y z"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 3}
        }));
        // Additional unreported chunk on choice 1 before disconnect.
        disconnect_acc.observe(&json!({
            "choices": [{"index": 1, "delta": {"content": " extra"}, "finish_reason": null}]
        }));
        let extra = count_tokens(" extra") as i32;
        let usage = disconnect_acc
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .expect("multi-choice disconnect usage");
        assert_usage(usage, 500, 4 + 3 + extra, None);

        // Interleaved n=8 disconnect must sum all 8 choices (no 8x under-billing).
        let mut n8_acc = StreamUsageAccumulator::with_fallback_prompt_tokens(100);
        for idx in 0..8usize {
            n8_acc.observe(&json!({
                "choices": [{"index": idx, "delta": {"content": "tok"}, "finish_reason": null}],
                "usage": {"prompt_tokens": 1000, "completion_tokens": 10}
            }));
        }
        let n8_usage = n8_acc
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .expect("n=8 disconnect must sum all choices");
        assert_usage(n8_usage, 1000, 80, None);

        // Normal completion with final authoritative `choices: []` aggregate frame
        // supersedes provisional per-choice sums cleanly.
        let mut complete_acc = StreamUsageAccumulator::with_fallback_prompt_tokens(100);
        complete_acc.observe(&json!({
            "choices": [{"index": 0, "delta": {"content": "a"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 4}
        }));
        complete_acc.observe(&json!({
            "choices": [{"index": 1, "delta": {"content": "b"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 3}
        }));
        complete_acc.observe(&json!({
            "choices": [],
            "usage": {"prompt_tokens": 500, "completion_tokens": 9, "prompt_tokens_details": {"cached_tokens": 400}}
        }));
        let final_usage = complete_acc
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("final aggregate usage");
        assert_usage(final_usage, 500, 9, Some(400));
    }

    #[test]
    fn partial_usage_reconciles_consistently_across_done_and_disconnect_and_ignores_regressed_resets(
    ) {
        let extra = count_tokens(" world from maple") as i32;
        for finalization in [
            StreamUsageFinalization::ConsumerDropped,
            StreamUsageFinalization::ProviderDone,
        ] {
            let mut acc = StreamUsageAccumulator::with_fallback_prompt_tokens(250);
            acc.observe(&json!({
                "choices": [{"index": 0, "delta": {"content": "hello"}, "finish_reason": null}],
                "usage": {"prompt_tokens": 1000, "completion_tokens": 1}
            }));
            acc.observe(&json!({
                "choices": [{"index": 0, "delta": {"content": " world"}, "finish_reason": null}]
            }));
            acc.observe(&json!({
                "choices": [{"index": 0, "delta": {"content": " from maple"}, "finish_reason": null}]
            }));
            let usage = acc
                .take_final_usage(finalization)
                .expect("partial usage must reconcile identically on [DONE] and disconnect");
            assert_usage(usage, 1000, 1 + extra, None);
        }

        // Regressed or repeated completion_tokens must NEVER clear pending unreported text.
        let mut regressed = StreamUsageAccumulator::with_fallback_prompt_tokens(100);
        regressed.observe(&json!({
            "choices": [{"index": 0, "delta": {"content": "first"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 5}
        }));
        regressed.observe(&json!({
            "choices": [{"index": 0, "delta": {"content": " second"}, "finish_reason": null}]
        }));
        // Regressed completion_tokens = 3 (< 5) and repeated = 5 (== 5) must preserve " second".
        regressed.observe(&json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": null}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 3}
        }));
        regressed.observe(&json!({
            "choices": [{"index": 0, "delta": {}, "finish_reason": null}],
            "usage": {"prompt_tokens": 500, "completion_tokens": 5}
        }));
        let usage = regressed
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("regressed report must keep pending delta");
        assert_usage(usage, 500, 5 + count_tokens(" second") as i32, None);

        // Early prompt-only / zero-completion frame followed by deltas and [DONE].
        let mut early_zero = StreamUsageAccumulator::with_fallback_prompt_tokens(100);
        early_zero.observe(&json!({
            "choices": [{"index": 0, "delta": {"content": "Hello"}, "finish_reason": null}],
            "usage": {"prompt_tokens": 400, "completion_tokens": 0}
        }));
        let zero_usage = early_zero
            .take_final_usage(StreamUsageFinalization::ProviderDone)
            .expect("zero-completion frame must not suppress delta estimation");
        assert_usage(zero_usage, 400, count_tokens("Hello") as i32, None);
    }

    #[test]
    fn fragmented_sse_deltas_produce_same_estimated_tokens_as_unfragmented_output() {
        // Single-chunk "Hello" vs fragmented "He" + "llo" (both must estimate 1 token).
        let mut single = StreamUsageAccumulator::with_fallback_prompt_tokens(50);
        single.observe(&json!({
            "choices": [{"index": 0, "delta": {"content": "Hello"}, "finish_reason": null}]
        }));
        let mut fragmented = StreamUsageAccumulator::with_fallback_prompt_tokens(50);
        for piece in ["H", "e", "l", "l", "o"] {
            fragmented.observe(&json!({
                "choices": [{"index": 0, "delta": {"content": piece}, "finish_reason": null}]
            }));
        }
        let u_single = single
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .unwrap();
        let u_frag = fragmented
            .take_final_usage(StreamUsageFinalization::ConsumerDropped)
            .unwrap();
        assert_eq!(u_single.completion_tokens, count_tokens("Hello") as i32);
        assert_eq!(u_frag.completion_tokens, u_single.completion_tokens);

        // Split tool arguments and multibyte Unicode produce identical estimates.
        let args = r#"{"city":"München","units":"metric"}"#;
        let mut single_tool = StreamUsageAccumulator::with_fallback_prompt_tokens(50);
        single_tool.observe(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{"function": {"name": "get_weather", "arguments": args}}]}}]
        }));
        let mut split_tool = StreamUsageAccumulator::with_fallback_prompt_tokens(50);
        split_tool.observe(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{"function": {"name": "get_weather", "arguments": "{\"city\":\"Mün"}}]}}]
        }));
        split_tool.observe(&json!({
            "choices": [{"index": 0, "delta": {"tool_calls": [{"function": {"arguments": "chen\",\"units\":\"metric\"}"}}]}}]
        }));
        assert_eq!(
            single_tool
                .take_final_usage(StreamUsageFinalization::ConsumerDropped)
                .unwrap()
                .completion_tokens,
            split_tool
                .take_final_usage(StreamUsageFinalization::ConsumerDropped)
                .unwrap()
                .completion_tokens
        );
    }

    #[test]
    fn fallback_prompt_estimation_counts_all_accepted_representations_equivalently() {
        let phrase = "Confidential enclave prompt equivalence test payload.";
        let expected = count_tokens(phrase) as i32;
        assert!(expected > 0);

        let bodies = [
            json!({"messages": [{"role": "user", "content": phrase}]}),
            json!({"messages": [{"role": "user", "content": [phrase]}]}),
            json!({"messages": [{"role": "user", "content": [{"type": "text", "text": phrase}]}]}),
            json!({"messages": [{"role": "assistant", "content": [{"type": "thinking", "thinking": phrase}]}]}),
            json!({"messages": [{"role": "assistant", "content": [{"type": "refusal", "refusal": phrase}]}]}),
            json!({"messages": [{"role": "assistant", "content": null, "reasoning": phrase}]}),
            json!({"messages": [{"role": "assistant", "content": null, "reasoning_content": phrase}]}),
            // When both `reasoning` and `reasoning_content` appear, vLLM precedence
            // uses `reasoning` without double-counting.
            json!({"messages": [{"role": "assistant", "content": null, "reasoning": phrase, "reasoning_content": phrase}]}),
        ];

        for body in bodies {
            let map = body.as_object().unwrap();
            assert_eq!(
                estimate_fallback_prompt_tokens(map),
                expected,
                "representation must match expected prompt tokens: {body}"
            );
        }
    }

    #[tokio::test]
    async fn explicit_responses_cancellation_is_timing_independent_with_nonzero_fallback_prompt() {
        let pinned = pinned_test_completion();
        let registry = crate::web::responses::ResponseExecutionRegistry::default();

        // 1. Cancelled BEFORE worker entry (nonzero fallback_prompt_tokens = 1234) -> None.
        let (trace, server) = call_mock_provider(static_sse_app(
            "data: {\"choices\":[{\"delta\":{\"content\":\"ignored\"}}]}\n\ndata: [DONE]\n\n",
        ))
        .await;
        let reg1 = registry
            .register(Uuid::new_v4(), pinned.intent.account_uuid)
            .unwrap();
        let exec1 = reg1.execution();
        exec1.cancel();
        let (tx1, _rx1) = mpsc::channel(4);
        let res1 = process_completion_stream_with_options(
            trace.result.unwrap(),
            "deepseek-v4-1-flash-1214",
            pinned
                .begin_execution()
                .begin_attempt(pinned.route.identity()),
            &tx1,
            Duration::from_secs(10),
            Some(&exec1),
            None,
            1234,
            PublicStreamUsageMode::FinalAggregateOnly,
        )
        .await;
        server.abort();
        assert_eq!(
            res1.finalization,
            StreamUsageFinalization::ExplicitCancellation
        );
        assert!(res1.usage.is_none());

        // 2. Cancelled IN-LOOP before first provider chunk arrives (same nonzero fallback = 1234) -> None.
        let gate = Arc::new(tokio::sync::Notify::new());
        let gate_provider = Arc::clone(&gate);
        let app = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let gate = Arc::clone(&gate_provider);
                async move {
                    let body = async_stream::stream! {
                        gate.notified().await;
                        yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                            b"data: {\"choices\":[{\"delta\":{\"content\":\"late\"}}]}\n\n"
                        ));
                    };
                    axum::http::Response::builder()
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(axum::body::Body::from_stream(body))
                        .unwrap()
                }
            }),
        );
        let (trace2, server2) = call_mock_provider(app).await;
        let reg2 = registry
            .register(Uuid::new_v4(), pinned.intent.account_uuid)
            .unwrap();
        let exec2 = reg2.execution();
        let exec2_cancel = exec2.clone();
        let (tx2, _rx2) = mpsc::channel(4);
        let attempt2 = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let worker2 = tokio::spawn(async move {
            process_completion_stream_with_options(
                trace2.result.unwrap(),
                "deepseek-v4-1-flash-1214",
                attempt2,
                &tx2,
                Duration::from_secs(10),
                Some(&exec2),
                None,
                1234,
                PublicStreamUsageMode::FinalAggregateOnly,
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        exec2_cancel.cancel();
        let res2 = timeout(Duration::from_secs(2), worker2)
            .await
            .unwrap()
            .unwrap();
        server2.abort();
        assert_eq!(
            res2.finalization,
            StreamUsageFinalization::ExplicitCancellation
        );
        assert!(
            res2.usage.is_none(),
            "in-loop cancel before first chunk must match pre-entry cancel"
        );

        // 3. Cancelled MID-STREAM after chunks arrived -> bills prompt + generated tokens.
        let gate3 = Arc::new(tokio::sync::Notify::new());
        let gate3_provider = Arc::clone(&gate3);
        let app3 = Router::new().route(
            "/v1/chat/completions",
            post(move || {
                let gate = Arc::clone(&gate3_provider);
                async move {
                    let body = async_stream::stream! {
                        yield Ok::<_, std::io::Error>(bytes::Bytes::from_static(
                            b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"streamed output\"}}]}\n\n"
                        ));
                        gate.notified().await;
                        yield Ok(bytes::Bytes::from_static(b"data: [DONE]\n\n"));
                    };
                    axum::http::Response::builder()
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(axum::body::Body::from_stream(body))
                        .unwrap()
                }
            }),
        );
        let (trace3, server3) = call_mock_provider(app3).await;
        let reg3 = registry
            .register(Uuid::new_v4(), pinned.intent.account_uuid)
            .unwrap();
        let exec3 = reg3.execution();
        let exec3_cancel = exec3.clone();
        let (tx3, mut rx3) = mpsc::channel(4);
        let attempt3 = pinned
            .begin_execution()
            .begin_attempt(pinned.route.identity());
        let worker3 = tokio::spawn(async move {
            process_completion_stream_with_options(
                trace3.result.unwrap(),
                "deepseek-v4-1-flash-1214",
                attempt3,
                &tx3,
                Duration::from_secs(10),
                Some(&exec3),
                None,
                1234,
                PublicStreamUsageMode::FinalAggregateOnly,
            )
            .await
        });
        let _chunk = rx3.recv().await.expect("first streamed chunk");
        exec3_cancel.cancel();
        let res3 = timeout(Duration::from_secs(2), worker3)
            .await
            .unwrap()
            .unwrap();
        server3.abort();
        assert_eq!(
            res3.finalization,
            StreamUsageFinalization::ExplicitCancellation
        );
        let usage3 = res3
            .usage
            .expect("mid-stream cancel after chunks must bill consumed tokens");
        assert_usage(usage3, 1234, count_tokens("streamed output") as i32, None);
    }

    #[test]
    fn default_non_streaming_response_limit_is_capped_at_32_mib() {
        assert_eq!(
            CompletionExecutionOptions::default().non_streaming_body_limit,
            Some(32 * 1024 * 1024)
        );
        assert_eq!(
            MAX_NON_STREAMING_COMPLETION_RESPONSE_BYTES,
            32 * 1024 * 1024
        );
    }

    #[test]
    fn invalid_completion_request_error_maps_to_http_400_openai_shape() {
        let mut bad =
            json!({"model": "deepseek-v4-1-flash-1214", "stream": "true", "messages": []});
        let err = request_policy::validate_and_sanitize_chat_completion_request(&mut bad)
            .expect_err("non-boolean stream must fail");
        let response = err.into_response();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert_eq!(
            response
                .headers()
                .get(crate::ERROR_CODE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some("invalid_request")
        );
    }

    fn auto_requirements() -> AutoModelRequirements<'static> {
        AutoModelRequirements {
            vision: false,
            kimi_tool_history_compatible: true,
            thinking_off: false,
            prompt_tokens: PromptTokenEstimate::Known(16),
        }
    }

    fn resolve_for_test(
        provider_router: &ProviderRouter,
        proxy_router: &ProxyRouter,
        account: Uuid,
        surface: InferenceSurface,
        requested: &str,
        plan: ModelPlan,
    ) -> Result<ResolvedInferenceModel, ApiError> {
        resolve_excluding_for_test(
            provider_router,
            proxy_router,
            account,
            surface,
            requested,
            plan,
            None,
        )
    }

    fn resolve_excluding_for_test(
        provider_router: &ProviderRouter,
        proxy_router: &ProxyRouter,
        account: Uuid,
        surface: InferenceSurface,
        requested: &str,
        plan: ModelPlan,
        excluded: Option<&ExcludedAutoCandidate>,
    ) -> Result<ResolvedInferenceModel, ApiError> {
        let alias_target = ModelAliasTargets::for_plan(plan).resolve(requested);
        resolve_inference_model(
            provider_router,
            proxy_router,
            ModelResolutionRequest {
                account_uuid: account,
                surface,
                requested_model_id: requested,
                alias_target,
                model_plan: plan,
                excluded,
            },
            auto_requirements,
        )
    }

    fn model_dispatching_quick_mock(count_by_model: Arc<std::sync::Mutex<Vec<String>>>) -> Router {
        Router::new().route(
            "/v1/chat/completions",
            post(move |Json(body): Json<Value>| {
                let count_by_model = Arc::clone(&count_by_model);
                async move {
                    let model = body["model"].as_str().unwrap_or_default().to_string();
                    count_by_model
                        .lock()
                        .expect("model log lock")
                        .push(model.clone());
                    if matches!(
                        model.as_str(),
                        "deepseek-v4-1-flash-1214" | "deepseek-v4-1-flash"
                    ) {
                        return axum::http::Response::builder()
                            .status(StatusCode::SERVICE_UNAVAILABLE)
                            .header(header::RETRY_AFTER, "40")
                            .body(axum::body::Body::empty())
                            .expect("mock DeepSeek 503");
                    }
                    axum::http::Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(axum::body::Body::from(format!(
                            r#"{{"model":"{model}","choices":[{{"message":{{"role":"assistant","content":"ok"}}}}],"usage":{{"prompt_tokens":3,"completion_tokens":1}}}}"#
                        )))
                        .expect("mock success")
                }
            }),
        )
    }

    #[tokio::test]
    async fn auto_quick_uses_continuum_flash_after_deepseek_fails_without_replaying() {
        use crate::inference::auto_model::{AutoCandidateRejection, AutoModelReason};
        use crate::inference::sticky_routes::StickyRoute;
        use crate::model_config::{
            AUTO_POWERFUL_MODEL_ID, AUTO_QUICK_MODEL_ID, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
            DEEPSEEK_V4_1_FLASH_MODEL_ID, GLM_5_3_FLASH_MODEL_ID, QUICK_MODEL_ID,
        };
        use crate::provider_registry::MapleInstanceId;

        let maple_sends = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let tinfoil_sends = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let continuum_sends = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (maple_url, maple_server) =
            start_mock_provider(model_dispatching_quick_mock(Arc::clone(&maple_sends))).await;
        let (tinfoil_url, tinfoil_server) =
            start_mock_provider(model_dispatching_quick_mock(Arc::clone(&tinfoil_sends))).await;
        let (continuum_url, continuum_server) =
            start_mock_provider(model_dispatching_quick_mock(Arc::clone(&continuum_sends))).await;
        let provider_client = ProviderClient::for_test(tinfoil_url.clone())
            .expect("test provider client")
            .with_test_maple(MapleInstanceId::I04, maple_url)
            .expect("test maple client");
        let proxy_router = ProxyRouter::new(continuum_url, None, tinfoil_url)
            .with_maple_api_key(Some("test-key".to_string()))
            .with_maple_readiness(provider_client.maple_readiness());
        let provider_router = ProviderRouter::default();
        let account = Uuid::from_u128(0);
        let surface = InferenceSurface::ChatCompletions;
        let plan = ModelPlan::Paid;

        // Each row is a distinct logical request. Its actual 503 is surfaced;
        // only the following request can use another provider or public model.
        for (index, (expected_model, expected_provider)) in [
            (
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                ProviderId::Maple(MapleInstanceId::I04),
            ),
            (DEEPSEEK_V4_1_FLASH_MODEL_ID, ProviderId::Tinfoil),
            (GLM_5_3_FLASH_MODEL_ID, ProviderId::Continuum),
        ]
        .into_iter()
        .enumerate()
        {
            let resolved = resolve_for_test(
                &provider_router,
                &proxy_router,
                account,
                surface,
                AUTO_QUICK_MODEL_ID,
                plan,
            )
            .expect("Auto Quick resolution");
            assert_eq!(resolved.public_model_id(), expected_model);
            let decision = resolved.auto_decision().expect("Auto decision");
            assert_eq!(
                decision.preferred_model_id,
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
            );
            let expected_reason = if index == 0 {
                AutoModelReason::Primary
            } else {
                AutoModelReason::HealthFallback
            };
            assert_eq!(decision.reason, expected_reason);
            if index == 1 {
                assert!(matches!(
                    decision.rejected.as_slice(),
                    [(model, AutoCandidateRejection::Unavailable { retry_after })]
                        if *model == DEEPSEEK_V4_1_FLASH_1214_MODEL_ID && !retry_after.is_zero()
                ));
            } else if index == 2 {
                assert!(matches!(
                    decision.rejected.as_slice(),
                    [
                        (first, AutoCandidateRejection::Unavailable { .. }),
                        (second, AutoCandidateRejection::Unavailable { .. }),
                    ] if *first == DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
                        && *second == DEEPSEEK_V4_1_FLASH_MODEL_ID
                ));
            }
            let intent = resolved.intent(
                account,
                AUTO_QUICK_MODEL_ID,
                plan,
                surface,
                WorkloadClass::Interactive,
            );
            assert_eq!(intent.requested_model_id, AUTO_QUICK_MODEL_ID);
            assert_eq!(
                intent.preferred_model_id(),
                DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
            );
            assert_eq!(intent.public_model_id, expected_model);
            assert_eq!(intent.auto_model_reason(), Some(expected_reason));
            let baseline = provider_router.shadow_completion_plan(&proxy_router, &intent);
            let selected = select_prepared_completion_route(
                &provider_router,
                &proxy_router,
                &intent,
                baseline,
            )
            .expect("prepared route");
            assert_eq!(selected.provider, expected_provider);
            assert_eq!(selected.public_model_id, expected_model);
            let pinned = PinnedCompletionRequest::new(intent.clone(), selected);
            let claim = claim_completion_turn(&provider_router, &proxy_router, &pinned)
                .expect("first-send claim");
            // Selection and claims do not warm route memory.
            assert_eq!(
                provider_router.sticky_route(account, surface, AUTO_QUICK_MODEL_ID),
                None
            );
            let trace = try_provider(
                &provider_client,
                &claim.route.proxy,
                json!({
                    "model": claim.route.provider_model_id,
                    "messages": [{"role": "user", "content": "hello"}]
                })
                .to_string(),
                &HeaderMap::new(),
            )
            .await;
            assert!(trace.prior_failures.is_empty());
            let attempt = intent
                .begin_execution()
                .begin_attempt(claim.route.identity());
            if index < 2 {
                let error = match trace.result {
                    Err(error) => error,
                    Ok(_) => panic!("mock DeepSeek unexpectedly succeeded"),
                };
                let failure = attempt_failure_from_provider_error(&error);
                assert_eq!(failure.kind, AttemptFailureKind::CapacityRejected);
                assert_eq!(failure.status, Some(503));
                let public_error = public_completion_error(&error, &failure);
                let surfaced =
                    failed_completion_execution(&provider_router, attempt, failure, public_error);
                assert!(matches!(
                    surfaced.into_pre_persistence_api_error(),
                    ApiError::InferenceCapacity {
                        client_replay_safe: false,
                        ..
                    }
                ));
                assert_eq!(
                    provider_router.sticky_route(account, surface, AUTO_QUICK_MODEL_ID),
                    None
                );
            } else {
                let response = trace.result.expect("mock GLM Flash succeeds");
                remember_started_route(&provider_router, &pinned, &claim.route);
                let canonical = read_non_streaming_completion_response(
                    response,
                    &claim.route.response_model_id,
                    &attempt,
                    None,
                )
                .await
                .expect("canonical response");
                assert_eq!(canonical["model"], GLM_5_3_FLASH_MODEL_ID);
                assert_eq!(attempt.route.public_model_id, GLM_5_3_FLASH_MODEL_ID);
                assert_eq!(attempt.route.provider, ProviderId::Continuum);
                assert_eq!(
                    provider_router.sticky_route(account, surface, AUTO_QUICK_MODEL_ID),
                    Some(StickyRoute {
                        public_model_id: GLM_5_3_FLASH_MODEL_ID.to_string(),
                        provider: ProviderId::Continuum,
                        provider_model_id: "glm-5.3-flash".to_string(),
                    })
                );
            }
            drop(claim);
            assert_eq!(
                maple_sends.lock().expect("Maple sends").as_slice(),
                &[DEEPSEEK_V4_1_FLASH_1214_MODEL_ID]
            );
            let expected_tinfoil: &[&str] = match index {
                0 => &[],
                _ => &[DEEPSEEK_V4_1_FLASH_MODEL_ID],
            };
            assert_eq!(
                tinfoil_sends.lock().expect("Tinfoil sends").as_slice(),
                expected_tinfoil
            );
            let expected_continuum: &[&str] = match index {
                0 | 1 => &[],
                _ => &["glm-5.3-flash"],
            };
            assert_eq!(
                continuum_sends.lock().expect("Continuum sends").as_slice(),
                expected_continuum
            );
        }

        // DeepSeek 1214's route is open. Explicit 1214 remains 1214 and makes
        // zero additional sends even though the Auto alternate is healthy.
        let explicit = resolve_for_test(
            &provider_router,
            &proxy_router,
            account,
            surface,
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
            plan,
        )
        .expect("explicit resolution");
        assert!(explicit.auto_decision().is_none());
        assert_eq!(
            explicit.public_model_id(),
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
        );
        let explicit_intent = explicit.intent(
            account,
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
            plan,
            surface,
            WorkloadClass::Interactive,
        );
        let baseline = provider_router.shadow_completion_plan(&proxy_router, &explicit_intent);
        let error = select_prepared_completion_route(
            &provider_router,
            &proxy_router,
            &explicit_intent,
            baseline,
        )
        .expect_err("explicit DeepSeek 1214 stays unavailable");
        assert!(matches!(
            error,
            ApiError::InferenceCapacity {
                status: StatusCode::SERVICE_UNAVAILABLE,
                client_replay_safe: true,
                ..
            }
        ));
        assert_eq!(maple_sends.lock().expect("Maple sends").len(), 1);
        assert_eq!(continuum_sends.lock().expect("Continuum sends").len(), 1);
        assert_eq!(tinfoil_sends.lock().expect("Tinfoil sends").len(), 1);

        let retained = resolve_for_test(
            &provider_router,
            &proxy_router,
            account,
            surface,
            AUTO_QUICK_MODEL_ID,
            plan,
        )
        .expect("retained resolution");
        assert_eq!(retained.public_model_id(), GLM_5_3_FLASH_MODEL_ID);
        assert_eq!(
            retained.auto_decision().expect("decision").reason,
            AutoModelReason::RetainedHealthyChoice
        );
        let other_surface = resolve_for_test(
            &provider_router,
            &proxy_router,
            account,
            InferenceSurface::Responses,
            AUTO_QUICK_MODEL_ID,
            plan,
        )
        .expect("independent Responses resolution");
        assert_eq!(
            other_surface.auto_decision().expect("decision").reason,
            AutoModelReason::HealthFallback
        );
        assert_eq!(
            provider_router.sticky_route(account, surface, AUTO_POWERFUL_MODEL_ID),
            None
        );
        assert!(matches!(
            resolve_for_test(
                &provider_router,
                &proxy_router,
                account,
                surface,
                AUTO_POWERFUL_MODEL_ID,
                ModelPlan::Free
            ),
            Err(ApiError::ModelNotAvailableOnPlan)
        ));
        // Free Quick has 1214 -> 1017 and no paid alternate, so once both
        // DeepSeek routes are open it reports capacity.
        assert_eq!(QUICK_MODEL_ID, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
        assert!(matches!(
            resolve_for_test(
                &provider_router,
                &proxy_router,
                account,
                surface,
                AUTO_QUICK_MODEL_ID,
                ModelPlan::Free,
            ),
            Err(ApiError::InferenceCapacity { .. })
        ));

        maple_server.abort();
        tinfoil_server.abort();
        continuum_server.abort();
    }

    #[test]
    fn auto_quick_remembers_glm_flash_until_idle_expiry_after_deepseek_recovers() {
        use crate::inference::auto_model::AutoModelReason;
        use crate::inference::sticky_routes::{StickyRoute, STICKY_ROUTE_IDLE_TTL};
        use crate::model_config::{
            AUTO_QUICK_MODEL_ID, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, GLM_5_3_FLASH_MODEL_ID,
        };
        use crate::provider_registry::MapleInstanceId;

        let router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let account = Uuid::from_u128(0);
        for surface in [
            InferenceSurface::ChatCompletions,
            InferenceSurface::Responses,
        ] {
            let flash = StickyRoute {
                public_model_id: GLM_5_3_FLASH_MODEL_ID.to_string(),
                provider: ProviderId::Continuum,
                provider_model_id: "glm-5.3-flash".to_string(),
            };
            // DeepSeek 1214 is healthy again, but the last accepted Auto request
            // warmed GLM Flash. A recent entry must retain that model.
            router
                .sticky_routes()
                .record(account, surface, AUTO_QUICK_MODEL_ID, flash.clone());
            let retained = resolve_for_test(
                &router,
                &proxy_router,
                account,
                surface,
                AUTO_QUICK_MODEL_ID,
                ModelPlan::Paid,
            )
            .expect("retained GLM Flash");
            assert_eq!(retained.public_model_id(), GLM_5_3_FLASH_MODEL_ID);
            assert_eq!(
                retained.auto_decision().expect("decision").reason,
                AutoModelReason::RetainedHealthyChoice
            );

            // Expiration is deterministic: no sleeps or provider traffic. The
            // full idle interval since acceptance restores normal model policy.
            router.sticky_routes().record_at(
                account,
                surface,
                AUTO_QUICK_MODEL_ID,
                flash,
                std::time::Instant::now() - STICKY_ROUTE_IDLE_TTL,
            );
            let primary = resolve_for_test(
                &router,
                &proxy_router,
                account,
                surface,
                AUTO_QUICK_MODEL_ID,
                ModelPlan::Paid,
            )
            .expect("DeepSeek 1214 primary after idle");
            assert_eq!(primary.public_model_id(), DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
            assert_eq!(
                primary.auto_decision().expect("decision").reason,
                AutoModelReason::Primary
            );
            let intent = primary.intent(
                account,
                AUTO_QUICK_MODEL_ID,
                ModelPlan::Paid,
                surface,
                WorkloadClass::Interactive,
            );
            let selected = router
                .select_active_completion_route(&proxy_router, &intent)
                .expect("DeepSeek 1214 route");
            assert!(matches!(
                selected.provider,
                ProviderId::Maple(MapleInstanceId::I02 | MapleInstanceId::I04)
            ));
        }
    }

    #[test]
    fn auto_selection_with_every_candidate_open_returns_the_capacity_contract_without_sends() {
        use crate::model_config::{
            AUTO_QUICK_MODEL_ID, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, DEEPSEEK_V4_1_FLASH_MODEL_ID,
            GLM_5_3_FLASH_MODEL_ID,
        };
        use crate::provider_registry::MapleInstanceId;
        let provider_router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let account = Uuid::from_u128(3);
        let open =
            |public_model: &str, provider_model: &str, provider: ProviderId, seconds: u64| {
                let mut failure = AttemptFailure::new(
                    AttemptFailureKind::CapacityRejected,
                    AttemptStage::AwaitingResponse,
                    ReplaySafety::NotProvenPreAcceptance,
                );
                failure.status = Some(503);
                failure.retry_after = Some(Duration::from_secs(seconds));
                let intent = InferenceIntent::new(
                    account,
                    public_model,
                    public_model,
                    ModelPlan::Paid,
                    InferenceSurface::ChatCompletions,
                    WorkloadClass::Interactive,
                );
                let route = crate::inference::RouteIdentity::new(
                    provider,
                    public_model,
                    provider_model,
                    public_model,
                    crate::provider_registry::RouteSelectionSource::StaticSplit,
                    None,
                );
                provider_router.observe_attempt_terminal(
                    &AttemptTerminal::Failed {
                        attempt: intent.begin_execution().begin_attempt(route),
                        failure,
                    },
                    ShadowObservationMode::Update,
                );
            };
        open(
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
            ProviderId::Maple(MapleInstanceId::I02),
            85,
        );
        open(
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
            ProviderId::Maple(MapleInstanceId::I04),
            95,
        );
        open(
            DEEPSEEK_V4_1_FLASH_MODEL_ID,
            DEEPSEEK_V4_1_FLASH_MODEL_ID,
            ProviderId::Tinfoil,
            90,
        );
        open(
            GLM_5_3_FLASH_MODEL_ID,
            "glm-5.3-flash",
            ProviderId::Continuum,
            70,
        );

        let resolve = || {
            resolve_for_test(
                &provider_router,
                &proxy_router,
                account,
                InferenceSurface::ChatCompletions,
                AUTO_QUICK_MODEL_ID,
                ModelPlan::Paid,
            )
        };
        match resolve().expect_err("no eligible Quick candidate") {
            ApiError::InferenceCapacity {
                status,
                retry_after,
                client_replay_safe,
            } => {
                assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                assert_eq!(retry_after, Some(Duration::from_secs(70)));
                assert!(client_replay_safe);
            }
            other => panic!("unexpected error {other:?}"),
        }
        let response = resolve()
            .expect_err("no eligible Quick candidate")
            .into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[crate::CLIENT_REPLAY_HEADER], "safe");
        assert_eq!(
            response.headers()[crate::ERROR_CODE_HEADER],
            crate::INFERENCE_CAPACITY_ERROR_CODE
        );
        assert_eq!(response.headers()[header::RETRY_AFTER], "70");
        assert_eq!(
            provider_router.sticky_routes().len(),
            0,
            "a failed decision records nothing"
        );
    }

    #[test]
    fn an_overflowing_remembered_alternate_yields_to_the_healthy_preferred_model() {
        use crate::inference::auto_model::{AutoCandidateRejection, AutoModelReason};
        use crate::inference::sticky_routes::StickyRoute;
        use crate::model_config::{
            AUTO_QUICK_MODEL_ID, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, GLM_5_3_FLASH_MODEL_ID,
        };
        let provider_router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let account = Uuid::from_u128(21);
        let surface = InferenceSurface::Responses;
        provider_router.sticky_routes().record(
            account,
            surface,
            AUTO_QUICK_MODEL_ID,
            StickyRoute {
                public_model_id: GLM_5_3_FLASH_MODEL_ID.to_string(),
                provider: ProviderId::Continuum,
                provider_model_id: "glm-5.3-flash".to_string(),
            },
        );

        let first = resolve_for_test(
            &provider_router,
            &proxy_router,
            account,
            surface,
            AUTO_QUICK_MODEL_ID,
            ModelPlan::Paid,
        )
        .expect("retained alternate");
        assert_eq!(first.public_model_id(), GLM_5_3_FLASH_MODEL_ID);
        assert_eq!(
            first.auto_decision().expect("decision").reason,
            AutoModelReason::RetainedHealthyChoice
        );

        // The Responses context builder could not hold the conversation on the
        // alternate: the bounded second decision excludes it and the healthy
        // preferred model takes the request instead of a capacity error.
        let overflowed = ExcludedAutoCandidate::context_overflow(GLM_5_3_FLASH_MODEL_ID);
        let second = resolve_excluding_for_test(
            &provider_router,
            &proxy_router,
            account,
            surface,
            AUTO_QUICK_MODEL_ID,
            ModelPlan::Paid,
            Some(&overflowed),
        )
        .expect("preferred model after overflow");
        assert_eq!(second.public_model_id(), DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
        let decision = second.auto_decision().expect("decision");
        assert_eq!(decision.reason, AutoModelReason::Primary);
        assert_eq!(
            decision.rejected,
            vec![(
                GLM_5_3_FLASH_MODEL_ID,
                AutoCandidateRejection::ContextOverflow
            )]
        );
        // The memory still names the alternate until a provider accepts the
        // preferred model; it does not lock the account out on its own.
        assert_eq!(
            provider_router
                .sticky_route(account, surface, AUTO_QUICK_MODEL_ID)
                .map(|route| route.public_model_id),
            Some(GLM_5_3_FLASH_MODEL_ID.to_string())
        );
    }

    #[test]
    fn reselection_without_an_alternate_keeps_the_capacity_contract_and_zero_sends() {
        use crate::model_config::{
            AUTO_POWERFUL_MODEL_ID, AUTO_QUICK_MODEL_ID, DEEPSEEK_V4_1_FLASH_MODEL_ID,
            GLM_5_3_MODEL_ID, KIMI_K3_1_PRO_MODEL_ID, QUICK_MODEL_ID,
        };
        let provider_router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let account = Uuid::from_u128(31);

        // Open Free Quick's 1017 alternate with a longer cooldown so when
        // primary 1214 loses its route before first send, no Free alternate
        // remains and 1214's own 20s capacity hint survives.
        let mut alt_failure = AttemptFailure::new(
            AttemptFailureKind::CapacityRejected,
            AttemptStage::AwaitingResponse,
            ReplaySafety::ProvenPreAcceptance,
        );
        alt_failure.status = Some(503);
        alt_failure.retry_after = Some(Duration::from_secs(45));
        let alt_intent = InferenceIntent::new(
            account,
            DEEPSEEK_V4_1_FLASH_MODEL_ID,
            DEEPSEEK_V4_1_FLASH_MODEL_ID,
            ModelPlan::Free,
            InferenceSurface::ChatCompletions,
            WorkloadClass::Interactive,
        );
        let alt_route = crate::inference::RouteIdentity::new(
            ProviderId::Tinfoil,
            DEEPSEEK_V4_1_FLASH_MODEL_ID,
            DEEPSEEK_V4_1_FLASH_MODEL_ID,
            DEEPSEEK_V4_1_FLASH_MODEL_ID,
            crate::provider_registry::RouteSelectionSource::StaticSplit,
            None,
        );
        provider_router.observe_attempt_terminal(
            &AttemptTerminal::Failed {
                attempt: alt_intent.begin_execution().begin_attempt(alt_route),
                failure: alt_failure,
            },
            ShadowObservationMode::Update,
        );

        for surface in [
            InferenceSurface::ChatCompletions,
            InferenceSurface::Responses,
        ] {
            // Free Quick: the sole candidate was chosen, then lost its route
            // before the first send. The request's own capacity hint survives
            // the bounded second decision; nothing was sent or remembered.
            let lost =
                ExcludedAutoCandidate::unavailable(QUICK_MODEL_ID, Some(Duration::from_secs(20)));
            let error = resolve_excluding_for_test(
                &provider_router,
                &proxy_router,
                account,
                surface,
                AUTO_QUICK_MODEL_ID,
                ModelPlan::Free,
                Some(&lost),
            )
            .expect_err("no alternate for free quick");
            match error {
                ApiError::InferenceCapacity {
                    status,
                    retry_after,
                    client_replay_safe,
                } => {
                    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
                    assert_eq!(retry_after, Some(Duration::from_secs(20)));
                    assert!(client_replay_safe, "{surface:?}");
                }
                other => panic!("{surface:?}: unexpected error {other:?}"),
            }
            let response = resolve_excluding_for_test(
                &provider_router,
                &proxy_router,
                account,
                surface,
                AUTO_QUICK_MODEL_ID,
                ModelPlan::Free,
                Some(&lost),
            )
            .expect_err("no alternate for free quick")
            .into_response();
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(response.headers()[crate::CLIENT_REPLAY_HEADER], "safe");
            assert_eq!(
                response.headers()[crate::ERROR_CODE_HEADER],
                crate::INFERENCE_CAPACITY_ERROR_CODE
            );
            assert_eq!(response.headers()[header::RETRY_AFTER], "20");

            // Paid Powerful whose only alternate rejects the tool history keeps the
            // preferred model's capacity result and hint.
            let lost =
                ExcludedAutoCandidate::unavailable(GLM_5_3_MODEL_ID, Some(Duration::from_secs(35)));
            let error = resolve_inference_model(
                &provider_router,
                &proxy_router,
                ModelResolutionRequest {
                    account_uuid: account,
                    surface,
                    requested_model_id: AUTO_POWERFUL_MODEL_ID,
                    alias_target: GLM_5_3_MODEL_ID,
                    model_plan: ModelPlan::Paid,
                    excluded: Some(&lost),
                },
                || AutoModelRequirements {
                    vision: false,
                    kimi_tool_history_compatible: false,
                    thinking_off: false,
                    prompt_tokens: PromptTokenEstimate::Known(0),
                },
            )
            .expect_err("alternate is incompatible");
            assert!(matches!(
                error,
                ApiError::InferenceCapacity {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    retry_after: Some(retry_after),
                    client_replay_safe: true,
                } if retry_after == Duration::from_secs(35)
            ));

            // A compatible alternate is still taken, exactly once.
            let moved = resolve_excluding_for_test(
                &provider_router,
                &proxy_router,
                account,
                surface,
                AUTO_POWERFUL_MODEL_ID,
                ModelPlan::Paid,
                Some(&lost),
            )
            .expect("alternate takes the request");
            assert_eq!(moved.public_model_id(), KIMI_K3_1_PRO_MODEL_ID);
        }
        // The decision stage has no provider client and records nothing.
        assert_eq!(provider_router.sticky_routes().len(), 0);
    }

    #[test]
    fn started_routes_are_remembered_per_surface() {
        let provider_router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let intent = InferenceIntent::new(
            Uuid::from_u128(11),
            crate::model_config::AUTO_POWERFUL_MODEL_ID,
            crate::model_config::GLM_5_3_MODEL_ID,
            ModelPlan::Paid,
            InferenceSurface::Responses,
            WorkloadClass::Interactive,
        );
        let v2_route = provider_router
            .select_active_completion_route(&proxy_router, &intent)
            .expect("v2 route");
        let v2_pinned = PinnedCompletionRequest::new(intent.clone(), v2_route.clone());
        let claimed = claim_completion_turn(&provider_router, &proxy_router, &v2_pinned)
            .expect("first v2 claim");
        assert_eq!(
            provider_router.sticky_route(
                intent.account_uuid,
                intent.surface,
                crate::model_config::AUTO_POWERFUL_MODEL_ID
            ),
            None,
            "claims do not warm caches"
        );
        remember_started_route(&provider_router, &v2_pinned, &claimed.route);
        let remembered = provider_router
            .sticky_route(
                intent.account_uuid,
                intent.surface,
                crate::model_config::AUTO_POWERFUL_MODEL_ID,
            )
            .expect("remembered after the provider accepted the send");
        assert_eq!(remembered.public_model_id, claimed.route.public_model_id);
        assert_eq!(remembered.provider, claimed.route.provider);
        assert_eq!(
            remembered.provider_model_id,
            claimed.route.provider_model_id
        );
        assert_eq!(
            provider_router.sticky_route(
                intent.account_uuid,
                InferenceSurface::ChatCompletions,
                crate::model_config::AUTO_POWERFUL_MODEL_ID
            ),
            None,
            "memory is per surface"
        );
        assert_eq!(provider_router.sticky_routes().len(), 1);
    }

    #[test]
    fn chat_auto_requirements_detect_images_and_measure_text_only() {
        let body = json!({
            "model": "auto:quick",
            "max_tokens": 250,
            "tools": [{"type": "function", "function": {"name": "web_search", "parameters": {"type": "object"}}}],
            "messages": [
                {"role": "system", "content": "You are terse."},
                {"role": "user", "content": [
                    {"type": "text", "text": "What is in this picture?"},
                    {"type": "image_url", "image_url": {"url": format!("data:image/png;base64,{}", "A".repeat(200_000))}}
                ]},
                {"role": "assistant", "reasoning": "thinking", "tool_calls": [
                    {"id": "call_1", "type": "function", "function": {"name": "web_search", "arguments": "{\"query\":\"cats\"}"}}
                ]},
                {"role": "tool", "tool_call_id": "call_1", "content": "results"}
            ]
        });
        let chat = ChatAutoRequirements::from_body(&body);
        assert_eq!(chat.max_tokens, 250);
        let newer_limit =
            json!({"model": "auto:quick", "max_completion_tokens": 900, "messages": []});
        assert_eq!(
            ChatAutoRequirements::from_body(&newer_limit).max_tokens,
            900
        );
        assert!(chat_messages_include_images(chat.messages));
        assert!(!chat_messages_include_images(Some(&vec![
            json!({"role": "user", "content": [{"type": "text", "text": "hi"}]}),
            json!({"role": "user", "content": "plain"}),
        ])));
        assert!(!chat_messages_include_images(None));

        let bytes = chat_prompt_text_bytes(chat.messages, chat.tools);
        let tokens = estimate_chat_prompt_tokens(chat.messages, chat.tools);
        assert!(
            tokens > 0 && bytes >= tokens,
            "bytes {bytes} bound tokens {tokens}"
        );
        assert!(
            bytes < 2_000,
            "image data must not count toward the estimate: {bytes}"
        );
        let without_tools = chat_prompt_text_bytes(chat.messages, None);
        assert!(
            without_tools < bytes,
            "tool schemas count toward the prompt"
        );
        assert_eq!(estimate_chat_prompt_tokens(None, None), 0);
        assert_eq!(chat.exact_tokens(), tokens + 250);

        let exact = || chat.exact_tokens();
        let requirements = chat.requirements(&exact);
        assert!(requirements.vision);
        assert!(!requirements.kimi_tool_history_compatible);
        match requirements.prompt_tokens {
            PromptTokenEstimate::Bounded { upper_bound, exact } => {
                assert_eq!(upper_bound, bytes + 250);
                assert_eq!(exact(), tokens + 250);
            }
            PromptTokenEstimate::Known(_) => panic!("chat must use a bounded estimate"),
        }

        let plain = json!({"model": "auto:quick", "messages": [{"role": "user", "content": "hi"}]});
        let plain_chat = ChatAutoRequirements::from_body(&plain);
        let plain_exact = || plain_chat.exact_tokens();
        let plain_requirements = plain_chat.requirements(&plain_exact);
        assert!(!plain_requirements.vision);
        assert!(plain_requirements.kimi_tool_history_compatible);
        assert!(needs_auto_model_decision("auto:quick"));
        assert!(!needs_auto_model_decision("glm-5-3"));
        // Requirements are never evaluated for explicit selections.
        let provider_router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let evaluated = std::cell::Cell::new(false);
        let resolved = resolve_inference_model(
            &provider_router,
            &proxy_router,
            ModelResolutionRequest {
                account_uuid: Uuid::nil(),
                surface: InferenceSurface::ChatCompletions,
                requested_model_id: crate::model_config::DEEPSEEK_V4_1_FLASH_MODEL_ID,
                alias_target: crate::model_config::DEEPSEEK_V4_1_FLASH_MODEL_ID,
                model_plan: ModelPlan::Paid,
                excluded: None,
            },
            || {
                evaluated.set(true);
                auto_requirements()
            },
        )
        .expect("explicit selection");
        assert!(resolved.auto_decision().is_none());
        assert!(!evaluated.get());
    }

    #[test]
    fn paid_chat_auto_quick_with_reasoning_effort_none_uses_deepseek_without_sticky_pollution() {
        use crate::inference::sticky_routes::StickyRoute;
        use crate::model_config::{
            AUTO_QUICK_MODEL_ID, DEEPSEEK_V4_1_FLASH_1214_MODEL_ID, GLM_5_3_FLASH_MODEL_ID,
        };
        use crate::provider_registry::MapleInstanceId;
        let provider_router = ProviderRouter::default();
        let proxy_router = probe_test_proxy_router();
        let account = Uuid::from_u128(42);
        let surface = InferenceSurface::ChatCompletions;

        // Even when the account's sticky auto:quick route is mandatory-reasoning
        // GLM-5.3 Flash, an explicit reasoning_effort="none" request routes to
        // DeepSeek 1214 without overwriting sticky memory.
        let sticky_flash = StickyRoute {
            public_model_id: GLM_5_3_FLASH_MODEL_ID.to_string(),
            provider: ProviderId::Continuum,
            provider_model_id: "glm-5.3-flash".to_string(),
        };
        provider_router.sticky_routes().record(
            account,
            surface,
            AUTO_QUICK_MODEL_ID,
            sticky_flash.clone(),
        );

        let title_body = json!({
            "model": AUTO_QUICK_MODEL_ID,
            "reasoning_effort": "none",
            "max_tokens": 15,
            "messages": [{"role": "user", "content": "Summarize this"}]
        });
        let chat_req = ChatAutoRequirements::from_body(&title_body);
        assert!(chat_req.thinking_off);
        let exact = || chat_req.exact_tokens();
        let resolved = resolve_inference_model(
            &provider_router,
            &proxy_router,
            ModelResolutionRequest {
                account_uuid: account,
                surface,
                requested_model_id: AUTO_QUICK_MODEL_ID,
                alias_target: DEEPSEEK_V4_1_FLASH_1214_MODEL_ID,
                model_plan: ModelPlan::Paid,
                excluded: None,
            },
            || chat_req.requirements(&exact),
        )
        .expect("thinking-off Paid Quick resolution");
        assert_eq!(
            resolved.public_model_id(),
            DEEPSEEK_V4_1_FLASH_1214_MODEL_ID
        );
        assert_eq!(
            resolved.auto_decision().expect("decision").reason,
            AutoModelReason::ThinkingOffCompatibility
        );

        let intent = resolved.intent(
            account,
            AUTO_QUICK_MODEL_ID,
            ModelPlan::Paid,
            surface,
            WorkloadClass::Interactive,
        );
        let selected = provider_router
            .select_active_completion_route(&proxy_router, &intent)
            .expect("Dedicated Maple DeepSeek 1214 route");
        assert!(matches!(
            selected.provider,
            ProviderId::Maple(MapleInstanceId::I02 | MapleInstanceId::I04)
        ));
        let pinned = PinnedCompletionRequest::new(intent, selected.clone());
        remember_started_route(&provider_router, &pinned, &selected);
        assert_eq!(
            provider_router.sticky_route(account, surface, AUTO_QUICK_MODEL_ID),
            Some(sticky_flash),
            "thinking-off compatibility redirect must not pollute sticky auto:quick memory"
        );

        // Next normal auto:quick request still retains sticky GLM Flash, while
        // a fresh account lands on primary DeepSeek 1214.
        let normal = resolve_for_test(
            &provider_router,
            &proxy_router,
            account,
            surface,
            AUTO_QUICK_MODEL_ID,
            ModelPlan::Paid,
        )
        .expect("normal Quick with sticky alternate");
        assert_eq!(normal.public_model_id(), GLM_5_3_FLASH_MODEL_ID);
        assert_eq!(
            normal.auto_decision().expect("decision").reason,
            AutoModelReason::RetainedHealthyChoice
        );

        let fresh = resolve_for_test(
            &provider_router,
            &proxy_router,
            Uuid::from_u128(43),
            surface,
            AUTO_QUICK_MODEL_ID,
            ModelPlan::Paid,
        )
        .expect("normal Quick primary");
        assert_eq!(fresh.public_model_id(), DEEPSEEK_V4_1_FLASH_1214_MODEL_ID);
        assert_eq!(
            fresh.auto_decision().expect("decision").reason,
            AutoModelReason::Primary
        );
    }

    #[test]
    fn non_streaming_chat_completions_start_timeout_is_route_health_neutral_and_keeps_504() {
        let timeout_err = ProviderRequestError::Timeout(Duration::from_secs(
            NON_STREAMING_CHAT_COMPLETION_RESPONSE_START_TIMEOUT_SECS,
        ));

        for raw_body in [
            json!({ "model": "kimi-k3-1-pro", "messages": [] }),
            json!({ "model": "kimi-k3-1-pro", "messages": [], "stream": false }),
        ] {
            let is_streaming =
                request_policy::parse_strict_stream_flag(raw_body.as_object().unwrap()).unwrap();
            assert!(!is_streaming);
            let failure = classify_completion_provider_error(
                &timeout_err,
                is_streaming,
                InferenceSurface::ChatCompletions,
            );
            assert_eq!(failure.kind, AttemptFailureKind::ResponseStartTimeout);
            assert!(failure.route_health_neutral);
            match public_completion_error(&timeout_err, &failure) {
                ApiError::InferenceProvider(public) => {
                    assert_eq!(public.status(), StatusCode::GATEWAY_TIMEOUT);
                }
                other => panic!("expected 504 InferenceProvider error, got {other:?}"),
            }
        }

        // Streaming Chat Completions timeouts still penalize shared route health.
        let streaming_body = json!({ "model": "kimi-k3-1-pro", "messages": [], "stream": true });
        let is_streaming =
            request_policy::parse_strict_stream_flag(streaming_body.as_object().unwrap()).unwrap();
        assert!(is_streaming);
        let streaming_failure = classify_completion_provider_error(
            &timeout_err,
            is_streaming,
            InferenceSurface::ChatCompletions,
        );
        assert_eq!(
            streaming_failure.kind,
            AttemptFailureKind::ResponseStartTimeout
        );
        assert!(!streaming_failure.route_health_neutral);

        // Internal non-streaming callers (e.g. Responses background title gen) remain non-neutral.
        let internal_failure =
            classify_completion_provider_error(&timeout_err, false, InferenceSurface::Internal);
        assert_eq!(
            internal_failure.kind,
            AttemptFailureKind::ResponseStartTimeout
        );
        assert!(!internal_failure.route_health_neutral);
    }
}
