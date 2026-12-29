//! Maple's model provider: Pi's Chat Completions API and System One
//! classifier over OpenSecret's encrypted transport, and Maple's model catalog
//! as Pi models.
//!
//! Pi's session owns retries and context-overflow recovery, and it decides
//! both by reading the error text of a failed response. This adapter turns
//! every OpenSecret and HTTP failure into one fixed Maple message per
//! category, worded so those checks classify it: a rate limit or a server or
//! network failure reads as transient, an oversized request as an overflow,
//! and authentication, credit and secure-connection failures as neither. The
//! fixed wording also keeps response bodies, which may echo decrypted
//! content, out of the timeline and the logs.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::stream::BoxStream;
use futures_util::{FutureExt, StreamExt};
use maple_sdk::{InferenceRequest, InferenceResponse, OpenSecretClient, OpenSecretResponseBody};
use pi_ai::openai::{HttpRequest, HttpResponse, HttpTransport, OpenAiCompletions};
use pi_ai::system_one::{self, SystemOne};
use pi_ai::{
    AssistantContent, AssistantMessageEvent, AssistantMessageStream, ClassifierContext,
    ClassifierModel, ClassifierOptions, ClassifierResult, ClassifierStopReason, ClassifyFn,
    Content, Context, InputModality, MaxTokensField, Message, Model, ModelCompat, StreamFn,
    StreamOptions, ThinkingLevel,
};
use pi_coding_agent::{ApiKeySource, DEFAULT_THINKING_LEVEL, ModelRegistry};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

/// The provider name Maple's models carry in Pi.
pub const MAPLE_PROVIDER: &str = "maple";
/// The API name Maple's stream function is registered under.
pub const MAPLE_API: &str = "maple";
/// The base URL of Maple's models. OpenSecret routes by path, so the
/// transport only ever sends to [`CHAT_COMPLETIONS_PATH`] and
/// [`SYSTEM_ONE_PATH`].
const MAPLE_BASE_URL: &str = "/v1";
const CHAT_COMPLETIONS_PATH: &str = "/v1/chat/completions";
/// Where Pi's System One classifier posts: `{base_url}/systemone`.
pub const SYSTEM_ONE_PATH: &str = "/v1/systemone";
/// The model System One answers with by default.
pub const SYSTEM_ONE_MODEL_ID: &str = "glm-5-3-flash";
/// The decision models Maple's System One API also serves (Tinfoil's), with
/// their names: text only, at most 26 options per choice, and a 32,768-token
/// context per question.
const SYSTEM_ONE_DECISION_MODELS: [(&str, &str); 3] = [
    ("decision-small", "Decision Small"),
    ("decision-medium", "Decision Medium"),
    ("decision-large", "Decision Large"),
];
const DECISION_MODEL_CONTEXT_WINDOW: u64 = 32_768;

pub const AUTHENTICATION_ERROR_MESSAGE: &str = "Maple authentication failed";
pub const CREDITS_EXHAUSTED_MESSAGE: &str = "Maple credits are exhausted";
/// Shown when OpenSecret refuses a turn with `usage_limit_reached`.
/// The wording stays clear of Pi's overflow and retry phrases. "Billing"
/// also matches Pi's account-limit check, so the turn is not retried.
pub const USAGE_LIMIT_MESSAGE: &str =
    "You've run out of usage. See your options in Billing so you can keep working.";
const USAGE_LIMIT_ERROR_CODE: &str = "usage_limit_reached";
/// Pi's overflow check recognizes "exceeds the context window".
pub const CONTEXT_OVERFLOW_MESSAGE: &str = "The request exceeds the context window of this model";
pub const RATE_LIMIT_MESSAGE: &str = "Maple rate limit exceeded";
/// Shown when OpenSecret rejects a request with `inference_capacity` (HTTP 429).
/// Contains "at capacity" so Pi's chat-completion retry loop treats it as
/// transient, while staying distinct from [`RATE_LIMIT_MESSAGE`] so the
/// permission classifier falls back to `glm-5-3-flash` instead of retrying the
/// saturated decision model.
pub const INFERENCE_CAPACITY_MESSAGE: &str = "Maple model is temporarily at capacity";
pub const ENDPOINT_NOT_FOUND_MESSAGE: &str = "The Maple inference endpoint was not found";
pub const REQUEST_TIMEOUT_MESSAGE: &str = "The Maple request timed out";
pub const CONNECT_ERROR_MESSAGE: &str = "Network error: could not connect to Maple";
pub const NETWORK_ERROR_MESSAGE: &str = "Network error: the Maple request failed";
pub const STREAM_TIMEOUT_MESSAGE: &str = "Maple's response stream timed out";
pub const STREAM_ERROR_MESSAGE: &str = "Network error: Maple's encrypted response stream failed";
pub const ATTESTATION_VERIFICATION_ERROR_MESSAGE: &str =
    "Maple could not verify the secure server connection";
pub const DEVICE_CLOCK_ERROR_MESSAGE: &str = "Maple could not verify the secure server connection because this device's date or time looks wrong. Check the device's date, time and time zone settings, then try again";
pub const SECURE_CONNECTION_ERROR_MESSAGE: &str =
    "Maple's encrypted connection could not be recovered";
const PREPARE_ERROR_MESSAGE: &str = "Maple could not prepare the encrypted request";
const CANCELLED_MESSAGE: &str = "Maple request cancelled";

const ERROR_CONTRACT_HEADER: &str = "x-opensecret-error-contract";
const ERROR_CODE_HEADER: &str = "x-opensecret-error-code";
const ERROR_CONTRACT_VERSION: &[u8] = b"1";
const SESSION_NOT_FOUND_ERROR_CODE: &[u8] = b"session_not_found";
const INFERENCE_CAPACITY_ERROR_CODE: &str = "inference_capacity";

const MAX_ERROR_BODY_BYTES: usize = 16 * 1024;
#[cfg(not(test))]
const RESPONSE_START_TIMEOUT: Duration = Duration::from_secs(300);
#[cfg(test)]
const RESPONSE_START_TIMEOUT: Duration = Duration::from_millis(200);
#[cfg(not(test))]
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
#[cfg(test)]
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_millis(200);

/// Context window for a model the catalog says nothing about.
pub const DEFAULT_CONTEXT_WINDOW: u64 = 128_000;

/// How many tool-produced images the newest turns may still carry as pixels.
///
/// A desktop task calls an observation tool on nearly every step, and each
/// result holds a full screenshot. The transcript keeps tool results
/// verbatim, so without a bound every screenshot would be re-uploaded on
/// every later turn.
const MAX_RETAINED_TOOL_RESULT_IMAGES: usize = 3;
pub const SUPERSEDED_IMAGE_MARKER: &str = "[Earlier screenshot omitted from this request. Take a new observation if the current screen matters.]";

/// Maximum length sent in OpenAI-compatible `prompt_cache_key` fields.
const PROMPT_CACHE_KEY_CHARS: usize = 64;

const KIMI_K3_MODEL_ID: &str = "kimi-k3";

/// Authenticated, encrypted delivery for a caller-owned OpenSecret inference request.
///
/// The provider knows nothing about token storage or refresh. The account's
/// auth session implements this trait and selects its current SDK client at
/// the start of every call, retries included.
#[async_trait]
pub trait MapleInferenceTransport: Send + Sync {
    async fn send_inference_request(
        self: Arc<Self>,
        request: InferenceRequest,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<InferenceResponse>;
}

/// A direct SDK client is also a valid transport.
#[async_trait]
impl MapleInferenceTransport for OpenSecretClient {
    async fn send_inference_request(
        self: Arc<Self>,
        request: InferenceRequest,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<InferenceResponse> {
        tokio::select! {
            biased;
            _ = cancel_token.cancelled() => {
                Err(maple_sdk::Error::Other("Inference request was cancelled".to_string()))
            }
            response = OpenSecretClient::send_inference_request(&self, request) => response,
        }
    }
}

/// Shared cooldown after an HTTP 429 when the server omits `Retry-After`.
const DEFAULT_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(2);
/// Upper bound on a server-supplied `Retry-After` cooldown (matches
/// OpenSecret's 60-second per-account RPM window).
const MAX_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60);
/// Upper bound on per-waiter random jitter added after a 429 cooldown so
/// concurrent turns do not stampede the server on the same millisecond.
const MAX_RATE_LIMIT_JITTER: Duration = Duration::from_millis(500);

/// The registry of Maple's models for one account: Maple's stream function
/// and System One over that account's transport, the catalog's models, and
/// System One's model.
pub fn maple_model_registry(
    transport: Arc<dyn MapleInferenceTransport>,
    models: impl IntoIterator<Item = Model>,
) -> ModelRegistry {
    let cooldown = Arc::new(RateLimitCooldown::new());
    let completions_http = Arc::new(MapleTransport::with_cooldown(
        Arc::clone(&transport),
        Arc::clone(&cooldown),
        true,
    ));
    let classifier_http = Arc::new(MapleTransport::with_cooldown(
        transport,
        Arc::clone(&cooldown),
        false,
    ));
    let registry = ModelRegistry::new(Arc::new(NoKeys));
    registry.register_api(
        MAPLE_API,
        Arc::new(MapleStreamFn::with_http(completions_http)),
    );
    registry.register_models(models);
    registry.register_classifier_api(
        system_one::API,
        Arc::new(MapleSystemOne::new(classifier_http, cooldown)),
    );
    registry.register_classifier_models(
        std::iter::once(system_one_model()).chain(system_one_decision_models()),
    );
    registry
}

/// Derive a single session's provider view without changing the account's
/// registry. The inner stream retains the account's API, live overrides,
/// refresh path and rate limits. Classifiers use the account registry.
pub fn task_model_registry(
    account: &ModelRegistry,
    ready: impl Fn() -> bool + Send + Sync + 'static,
    bind: impl FnOnce(Arc<dyn StreamFn>) -> Arc<dyn StreamFn>,
) -> ModelRegistry {
    let session = ModelRegistry::new(Arc::new(NoKeys));
    session.register_models(account.models());
    session.register_api(
        MAPLE_API,
        Arc::new(SessionStream {
            inner: bind(account.stream_fn()),
            ready,
        }),
    );
    session
}

/// Pi can ask for one more reply after a cancelled tool batch. Check
/// cancellation and host readiness before even preparing attachments.
struct SessionStream<F> {
    inner: Arc<dyn StreamFn>,
    ready: F,
}
impl<F: Fn() -> bool + Send + Sync> StreamFn for SessionStream<F> {
    fn stream(
        &self,
        model: &Model,
        context: Context,
        options: StreamOptions,
    ) -> AssistantMessageStream {
        if options.cancel.is_cancelled() || !(self.ready)() {
            let (sender, stream) = AssistantMessageStream::channel();
            pi_ai::AssistantMessageBuilder::new(sender, model)
                .fail(pi_ai::StopReason::Aborted, "Request cancelled");
            return stream;
        }
        self.inner.stream(model, context, options)
    }
}

/// Maple's System One as a Pi classifier model: it judges text and images.
/// The context window is only described; System One's requests are bounded
/// by its question and image limits instead.
pub fn system_one_model() -> ClassifierModel {
    ClassifierModel {
        id: SYSTEM_ONE_MODEL_ID.to_string(),
        name: "System One".to_string(),
        api: system_one::API.to_string(),
        provider: MAPLE_PROVIDER.to_string(),
        base_url: MAPLE_BASE_URL.to_string(),
        input: vec![InputModality::Text, InputModality::Image],
        cost: Default::default(),
        context_window: DEFAULT_CONTEXT_WINDOW,
        headers: Default::default(),
    }
}

/// The decision models as Pi classifier models: they judge text only.
pub fn system_one_decision_models() -> impl Iterator<Item = ClassifierModel> {
    SYSTEM_ONE_DECISION_MODELS
        .into_iter()
        .map(|(id, name)| ClassifierModel {
            id: id.to_string(),
            name: name.to_string(),
            api: system_one::API.to_string(),
            provider: MAPLE_PROVIDER.to_string(),
            base_url: MAPLE_BASE_URL.to_string(),
            input: vec![InputModality::Text],
            cost: Default::default(),
            context_window: DECISION_MODEL_CONTEXT_WINDOW,
            headers: Default::default(),
        })
}

/// OpenSecret authenticates the account itself; Pi passes no key.
pub struct NoKeys;

#[async_trait]
impl ApiKeySource for NoKeys {
    async fn api_key(&self, _provider: &str) -> Option<String> {
        None
    }
}

fn selectable_agent_model_id(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    ![
        "whisper",
        "embed",
        "rerank",
        "transcription",
        "text-to-speech",
        "tts",
        "image-generation",
    ]
    .iter()
    .any(|marker| model.contains(marker))
}

/// The model a new task starts on when the user has not picked one and the
/// catalog suggests none it offers.
pub const DEFAULT_AGENT_MODEL: &str = "deepseek-v4-1-flash-1214";
/// The model a new task starts on: the user's last pick, then the server's
/// suggestion, then the built-in default, then the catalog's first model;
/// each only while the catalog offers it. With no catalog to check against,
/// the pick or `unchecked`, the model the runtime started on.
pub fn resolve_default_model(
    models: &[String],
    choice: Option<&str>,
    suggested: Option<&str>,
    unchecked: &str,
) -> String {
    let offered = |model: &&str| models.iter().any(|candidate| candidate == model);
    if models.is_empty() {
        return choice.unwrap_or(unchecked).to_string();
    }
    choice
        .filter(offered)
        .or(suggested.filter(offered))
        .or(Some(DEFAULT_AGENT_MODEL).filter(offered))
        .unwrap_or(&models[0])
        .to_string()
}

/// The catalog's chat models a task may pick, in catalog order. Aliases are
/// left out: the server may retarget one, which would change a task's
/// context window or vision without a switch the task records. A model
/// without `available_in_agent` is offered, since older servers do not
/// send it.
pub fn selectable_catalog_models(catalog: &maple_sdk::ModelCatalogResponse) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    catalog
        .data
        .iter()
        .filter(|model| {
            model.enabled != Some(false)
                && model.deprecated != Some(true)
                && model.available_in_agent != Some(false)
                && model
                    .capabilities
                    .as_ref()
                    .is_none_or(|capabilities| capabilities.chat)
                && !model.id.trim().is_empty()
                && selectable_agent_model_id(&model.id)
        })
        .filter(|model| seen.insert(model.id.clone()))
        .map(|model| model.id.clone())
        .collect()
}

/// Consult the offered catalog again at a switch. A restored, historical
/// model id in the registry alone does not grant permission to use it.
pub fn offered_catalog_model(
    catalog: &maple_sdk::ModelCatalogResponse,
    id: &str,
    context_override: Option<u64>,
) -> Option<Model> {
    if !selectable_catalog_models(catalog)
        .iter()
        .any(|item| item == id)
    {
        return None;
    }
    let entry = catalog_entry(catalog, id);
    Some(maple_model(id, entry.as_ref(), context_override))
}

/// What the catalog says about one model, after resolving an alias.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CatalogEntry {
    /// The context window in tokens; `None` when the catalog does not say.
    pub context_window: Option<u64>,
    /// Whether the model sees images; `None` when the catalog does not say.
    pub vision: Option<bool>,
    /// The model's reasoning controls, including alias overrides.
    pub reasoning: Option<maple_sdk::ModelReasoning>,
}

/// The catalog's view of `model_id`. An alias resolves to its target; an
/// explicit alias capability, `false` included, overrides the target's.
pub fn catalog_entry(
    catalog: &maple_sdk::ModelCatalogResponse,
    model_id: &str,
) -> Option<CatalogEntry> {
    let mut concrete_id = model_id;
    let mut alias_vision = None;
    let mut alias_reasoning = None;
    for alias in &catalog.aliases {
        if alias.id == model_id {
            alias_reasoning = alias.reasoning.clone();
            alias_vision = alias
                .capabilities
                .as_ref()
                .map(|capabilities| capabilities.vision);
            if let Some(target) = alias.target_model.as_deref()
                && !target.trim().is_empty()
            {
                concrete_id = target;
            }
            break;
        }
    }
    let model = catalog.data.iter().find(|model| model.id == concrete_id)?;
    let mut reasoning = alias_reasoning.or_else(|| model.reasoning.clone());
    // K3 currently keeps reasoning on, including when selected through an alias.
    if concrete_id == KIMI_K3_MODEL_ID
        && let Some(reasoning) = &mut reasoning
    {
        reasoning.mandatory = true;
    }
    Some(CatalogEntry {
        reasoning,
        context_window: reconcile_context_limit(model.context_window, model.max_context_tokens),
        vision: alias_vision.or_else(|| {
            model
                .capabilities
                .as_ref()
                .map(|capabilities| capabilities.vision)
        }),
    })
}

/// Maple's context-limit rule: both fields present and equal is the value,
/// exactly one present wins, and absent or disagreeing metadata is unknown.
pub fn reconcile_context_limit(
    context_window: Option<u64>,
    max_context_tokens: Option<u64>,
) -> Option<u64> {
    let context_window = context_window.filter(|value| *value > 0);
    let max_context_tokens = max_context_tokens.filter(|value| *value > 0);
    match (context_window, max_context_tokens) {
        (None, None) => None,
        (Some(value), None) | (None, Some(value)) => Some(value),
        (Some(a), Some(b)) if a == b => Some(a),
        (Some(_), Some(_)) => None,
    }
}

/// The Pi model for a Maple model id.
///
/// Reasoning controls come from the catalog. Callers that omit reasoning
/// metadata, such as Maple's side calls, send no thinking control. No output
/// cap is sent; the server applies its own.
/// `context_override` is the developer's `MAPLE_CONTEXT_LIMIT`.
pub fn maple_model(
    model_id: &str,
    entry: Option<&CatalogEntry>,
    context_override: Option<u64>,
) -> Model {
    let context_window = context_override
        .or_else(|| entry.and_then(|entry| entry.context_window))
        .unwrap_or(DEFAULT_CONTEXT_WINDOW);
    let mut input = vec![InputModality::Text];
    if entry.and_then(|entry| entry.vision).unwrap_or(false) {
        input.push(InputModality::Image);
    }
    let reasoning = entry.and_then(|entry| entry.reasoning.as_ref());
    let mut thinking_levels = BTreeMap::new();
    if let Some(reasoning) = reasoning {
        thinking_levels.insert(
            ThinkingLevel::Off,
            (!reasoning.mandatory && model_id != KIMI_K3_MODEL_ID).then(|| "none".into()),
        );
        if let Some(efforts) = &reasoning.supported_efforts {
            for level in ThinkingLevel::ALL
                .into_iter()
                .filter(|level| *level != ThinkingLevel::Off)
            {
                thinking_levels.insert(
                    level,
                    efforts
                        .iter()
                        .find(|effort| effort.as_str() == level.as_str())
                        .cloned(),
                );
            }
        }
    }
    Model {
        id: model_id.to_string(),
        name: model_id.to_string(),
        api: MAPLE_API.to_string(),
        provider: MAPLE_PROVIDER.to_string(),
        base_url: MAPLE_BASE_URL.to_string(),
        reasoning: reasoning.is_some(),
        input,
        cost: Default::default(),
        context_window,
        max_tokens: 0,
        thinking_levels,
        compat: ModelCompat {
            supports_developer_role: false,
            max_tokens_field: MaxTokensField::MaxTokens,
            supports_usage_in_streaming: true,
            supports_reasoning_effort: reasoning.is_some(),
            supports_mid_conversation_system_messages: false,
            // Maple's backends do not advertise strict tool schemas.
            supports_strict_mode: false,
            send_session_affinity_headers: false,
            session_affinity_format: Default::default(),
        },
        headers: Default::default(),
        sampling_params: Default::default(),
        sampling_params_by_thinking_level: Default::default(),
    }
}

/// The level `model` runs at when nobody picked one: the catalog's
/// `default_effort`, which follows the model maker's recommendation, when
/// the model accepts it; else Pi's default clamped to the model.
pub fn recommended_thinking_level(model: &Model, entry: Option<&CatalogEntry>) -> ThinkingLevel {
    entry
        .and_then(|entry| entry.reasoning.as_ref()?.default_effort.as_deref())
        .and_then(|effort| {
            model
                .thinking_levels()
                .into_iter()
                .find(|level| model.provider_thinking_value(*level).as_deref() == Some(effort))
        })
        .unwrap_or_else(|| model.clamp_thinking_level(DEFAULT_THINKING_LEVEL))
}

/// What the catalog alone settles about `model_id`'s thinking control: the
/// levels it accepts and the one it recommends, as the runtime derives
/// them. `level` is a level known to be picked or recorded for the model,
/// clamped to it; without one the model runs at the recommendation. `None`
/// for a model the catalog does not list.
///
/// A surface that holds the catalog shows this at once for a task or model
/// it has just selected, while the desktop host
/// reads the task's own level.
pub fn catalog_thinking_state(
    catalog: &maple_sdk::ModelCatalogResponse,
    model_id: &str,
    level: Option<ThinkingLevel>,
) -> Option<super::AgentThinkingState> {
    let entry = catalog_entry(catalog, model_id)?;
    let model = maple_model(model_id, Some(&entry), None);
    let recommended = recommended_thinking_level(&model, Some(&entry));
    Some(super::AgentThinkingState {
        levels: model.thinking_levels(),
        current: level.map_or(recommended, |level| model.clamp_thinking_level(level)),
        recommended: Some(recommended),
    })
}

/// Pi's Chat Completions provider over the account's transport, plus the
/// request and response adjustments Maple's models need.
pub struct MapleStreamFn {
    completions: OpenAiCompletions,
}

impl MapleStreamFn {
    #[cfg(any(test, feature = "test-support"))]
    pub fn new(transport: Arc<dyn MapleInferenceTransport>) -> Self {
        Self::with_http(Arc::new(MapleTransport::new(transport)))
    }

    fn with_http(http: Arc<MapleTransport>) -> Self {
        Self {
            completions: OpenAiCompletions::new(http),
        }
    }
}

impl StreamFn for MapleStreamFn {
    fn stream(
        &self,
        model: &Model,
        mut context: Context,
        mut options: StreamOptions,
    ) -> AssistantMessageStream {
        bound_tool_result_images(&mut context.messages);
        attach_prompt_cache_key(&mut options);
        let stream = self.completions.stream(model, context, options);
        if model.id == KIMI_K3_MODEL_ID {
            return replace_legacy_kimi_k3_tool_ids(stream);
        }
        stream
    }
}

/// Forward a task's stable `session_id` as `prompt_cache_key` in the request
/// body so OpenSecret pins all turns of a task (including compaction and `/btw`
/// side questions) to the same DP rank on dedicated Maple DEP deployments.
///
/// Pi's OpenAI adapter only emits `prompt_cache_key` when `base_url` contains
/// `api.openai.com`; Maple routes by `/v1`, so the Maple adapter attaches it
/// through `on_payload` without modifying `crates/pi-ai`.
fn attach_prompt_cache_key(options: &mut StreamOptions) {
    let Some(session_id) = options
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return;
    };
    let key: String = session_id.chars().take(PROMPT_CACHE_KEY_CHARS).collect();
    let existing = options.on_payload.take();
    options.on_payload = Some(Arc::new(move |payload| {
        let key = key.clone();
        let existing = existing.clone();
        async move {
            let mut payload = if let Some(hook) = existing {
                hook(payload).await
            } else {
                payload
            };
            if let Some(body) = payload.as_object_mut() {
                body.entry("prompt_cache_key".to_string())
                    .or_insert_with(|| json!(key));
            }
            payload
        }
        .boxed()
    }));
}

#[cfg(any(test, feature = "test-support"))]
pub async fn serialized_request_body(
    model: &Model,
    context: &Context,
    mut options: StreamOptions,
) -> Result<Value, String> {
    attach_prompt_cache_key(&mut options);
    let body = pi_ai::openai::build_request_body(model, context, &options)?;
    if let Some(hook) = options.on_payload {
        Ok(hook(body).await)
    } else {
        Ok(body)
    }
}

/// Replace all but the newest tool-result images with a short text marker.
///
/// Only tool output is bounded. An image the user attached stays a real image
/// for as long as the conversation does, and the stored transcript keeps
/// every screenshot; this bounds only what one request carries.
pub fn bound_tool_result_images(messages: &mut [Message]) {
    let mut retained = 0usize;
    for message in messages.iter_mut().rev() {
        let Message::ToolResult(result) = message else {
            continue;
        };
        for block in result.content.iter_mut().rev() {
            if !matches!(block, Content::Image(_)) {
                continue;
            }
            if retained < MAX_RETAINED_TOOL_RESULT_IMAGES {
                retained += 1;
                continue;
            }
            *block = Content::text(SUPERSEDED_IMAGE_MARKER);
        }
    }
}

/// Temporary compatibility for Kimi K3 deployments built before vLLM
/// ab98034d4, where tool IDs are scoped to one assistant message and repeat
/// across turns. Each distinct legacy ID in one response gets a random
/// `chatcmpl-tool-` ID, the way current vLLM names calls, while a repeat of
/// the same ID within the response stays a repeat. Remove this once the
/// attested K3 image includes vLLM #50420.
fn replace_legacy_kimi_k3_tool_ids(mut inner: AssistantMessageStream) -> AssistantMessageStream {
    let (sender, stream) = AssistantMessageStream::channel();
    tokio::spawn(async move {
        let mut replacements: HashMap<String, String> = HashMap::new();
        let mut names: HashMap<usize, String> = HashMap::new();
        while let Some(mut event) = inner.next().await {
            match &mut event {
                AssistantMessageEvent::ToolCallStart { index, id, name } => {
                    names.insert(*index, name.clone());
                    if is_legacy_kimi_tool_id(id, name) {
                        *id = kimi_replacement(&mut replacements, id);
                    }
                }
                AssistantMessageEvent::ToolCallEnd { tool_call, .. } => {
                    if is_legacy_kimi_tool_id(&tool_call.id, &tool_call.name) {
                        tool_call.id = kimi_replacement(&mut replacements, &tool_call.id);
                    }
                }
                AssistantMessageEvent::Start { message }
                | AssistantMessageEvent::Done { message }
                | AssistantMessageEvent::Error { message } => {
                    for block in &mut message.content {
                        if let AssistantContent::ToolCall(call) = block
                            && is_legacy_kimi_tool_id(&call.id, &call.name)
                        {
                            call.id = kimi_replacement(&mut replacements, &call.id);
                        }
                    }
                }
                _ => {}
            }
            if sender.send(event).is_err() {
                return;
            }
        }
    });
    stream
}

/// A response-local K3 ID names its tool: `shell` or `shell:3`. Current
/// servers send `chatcmpl-tool-…`, which is left alone.
fn is_legacy_kimi_tool_id(id: &str, name: &str) -> bool {
    if id.starts_with("chatcmpl-tool-") {
        return false;
    }
    if name.is_empty() {
        return true;
    }
    id == name
        || id
            .strip_prefix(name)
            .is_some_and(|suffix| suffix.starts_with(':') && suffix.len() > 1)
}

fn kimi_replacement(replacements: &mut HashMap<String, String>, id: &str) -> String {
    replacements
        .entry(id.to_string())
        .or_insert_with(|| format!("chatcmpl-tool-{:032x}", rand::random::<u128>()))
        .clone()
}

/// Reactive 429 cooldown for one Maple account.
///
/// No proactive concurrency limits are imposed on the happy path. When a 429
/// arrives, an account-wide RPM limit (`rate_limit_exceeded` or unlabelled)
/// pauses sibling requests across completions and System One, while an
/// upstream `inference_capacity` 429 pauses only requests targeting that same
/// model so System One and other models stay unblocked.
#[derive(Default)]
struct CooldownState {
    account_until: Option<Instant>,
    model_until: HashMap<String, Instant>,
}

struct RateLimitCooldown {
    state: StdMutex<CooldownState>,
    default_cooldown: Duration,
}

impl RateLimitCooldown {
    fn new() -> Self {
        Self::with_default(DEFAULT_RATE_LIMIT_COOLDOWN)
    }

    fn with_default(default_cooldown: Duration) -> Self {
        Self {
            state: StdMutex::new(CooldownState::default()),
            default_cooldown,
        }
    }

    async fn wait(&self, model: Option<&str>, cancel: &CancellationToken) -> Result<(), String> {
        let mut last_target: Option<Instant> = None;
        loop {
            let now = Instant::now();
            let target = {
                let state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let account = state.account_until.filter(|until| *until > now);
                let per_model = model
                    .and_then(|id| state.model_until.get(id).copied())
                    .filter(|until| *until > now);
                account.max(per_model)
            };
            let Some(target) = target else {
                return Ok(());
            };
            let base_wait = target.duration_since(now);
            let jitter = if last_target.is_none_or(|prev| target > prev) {
                last_target = Some(target);
                rate_limit_jitter(base_wait)
            } else {
                Duration::ZERO
            };
            let sleep_for = base_wait + jitter;
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return Err(CANCELLED_MESSAGE.to_string()),
                _ = tokio::time::sleep(sleep_for) => {}
            }
        }
    }

    fn note_rate_limit(&self, model: Option<&str>, headers: &[(String, String)], body: &[u8]) {
        let delay = parse_rate_limit_delay(headers)
            .unwrap_or(self.default_cooldown)
            .min(MAX_RATE_LIMIT_COOLDOWN);
        if delay.is_zero() {
            return;
        }
        let now = Instant::now();
        let target = now + delay;
        let is_capacity = is_inference_capacity(headers, body);
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.model_until.retain(|_, until| *until > now);
        if is_capacity {
            if let Some(model) = model {
                let entry = state.model_until.entry(model.to_string()).or_insert(target);
                if target > *entry {
                    *entry = target;
                }
            }
            return;
        }
        state.account_until = Some(match state.account_until {
            Some(existing) if existing > target => existing,
            _ => target,
        });
    }
}

fn rate_limit_jitter(base_wait: Duration) -> Duration {
    let cap_ms = (base_wait / 4).min(MAX_RATE_LIMIT_JITTER).as_millis() as u64;
    if cap_ms == 0 {
        return Duration::ZERO;
    }
    Duration::from_millis(rand::random::<u64>() % (cap_ms + 1))
}

fn is_inference_capacity(headers: &[(String, String)], body: &[u8]) -> bool {
    rate_limit_error_code(headers, body).is_some_and(|code| code == INFERENCE_CAPACITY_ERROR_CODE)
}

fn rate_limit_error_code(headers: &[(String, String)], body: &[u8]) -> Option<String> {
    if let [code] = header_values(headers, ERROR_CODE_HEADER).as_slice() {
        let trimmed = code.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    error_code(body)
}

fn parse_rate_limit_delay(headers: &[(String, String)]) -> Option<Duration> {
    if let Some(ms) = header_values(headers, "retry-after-ms")
        .into_iter()
        .find_map(parse_non_negative_f64)
    {
        return Duration::try_from_secs_f64(ms / 1000.0).ok();
    }
    for header in header_values(headers, "retry-after") {
        let header = header.trim();
        if let Some(seconds) = parse_non_negative_f64(header)
            && let Ok(delay) = Duration::try_from_secs_f64(seconds)
        {
            return Some(delay);
        }
        if let Ok(date) = chrono::DateTime::parse_from_rfc2822(header) {
            return Some(
                date.signed_duration_since(chrono::Utc::now())
                    .to_std()
                    .unwrap_or_default(),
            );
        }
    }
    None
}

fn parse_non_negative_f64(text: &str) -> Option<f64> {
    let value = text.trim().parse::<f64>().ok()?;
    (value.is_finite() && value >= 0.0).then_some(value)
}

#[derive(serde::Deserialize)]
struct ModelOnly {
    model: Option<String>,
}

fn request_model(body: &[u8]) -> Option<String> {
    serde_json::from_slice::<ModelOnly>(body)
        .ok()?
        .model
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

/// System One classifier wrapper that waits out any reactive 429 cooldown
/// *before* entering `SystemOne`'s per-attempt HTTP timeout.
struct MapleSystemOne {
    inner: SystemOne,
    cooldown: Arc<RateLimitCooldown>,
}

impl MapleSystemOne {
    fn new(http: Arc<MapleTransport>, cooldown: Arc<RateLimitCooldown>) -> Self {
        Self {
            inner: SystemOne::new(http),
            cooldown,
        }
    }
}

#[async_trait]
impl ClassifyFn for MapleSystemOne {
    async fn classify(
        &self,
        model: &ClassifierModel,
        context: ClassifierContext,
        options: ClassifierOptions,
    ) -> ClassifierResult {
        if let Err(error) = self.cooldown.wait(Some(&model.id), &options.cancel).await {
            let stop_reason = if options.cancel.is_cancelled() {
                ClassifierStopReason::Aborted
            } else {
                ClassifierStopReason::Error
            };
            return ClassifierResult::failed(model, stop_reason, error);
        }
        self.inner.classify(model, context, options).await
    }
}

/// Sends Pi's requests as OpenSecret inference requests.
struct MapleTransport {
    response_start_timeout: Duration,
    transport: Arc<dyn MapleInferenceTransport>,
    cooldown: Arc<RateLimitCooldown>,
    /// `MapleSystemOne` awaits the cooldown before `SystemOne`'s per-attempt
    /// timeout starts, so its inner transport skips the pre-wait on
    /// `SYSTEM_ONE_PATH` while still recording any 429 it receives.
    wait_on_system_one: bool,
}

impl MapleTransport {
    #[cfg(any(test, feature = "test-support"))]
    fn new(transport: Arc<dyn MapleInferenceTransport>) -> Self {
        // Desktop test targets now build this module as a dependency.
        // A dropped reader waits for the response timer unless its owner
        // cancels. Keep the short fixture clock local to this constructor.
        Self {
            response_start_timeout: Duration::from_millis(200),
            ..Self::with_cooldown(transport, Arc::new(RateLimitCooldown::new()), true)
        }
    }

    fn with_cooldown(
        transport: Arc<dyn MapleInferenceTransport>,
        cooldown: Arc<RateLimitCooldown>,
        wait_on_system_one: bool,
    ) -> Self {
        Self {
            transport,
            cooldown,
            wait_on_system_one,
            response_start_timeout: RESPONSE_START_TIMEOUT,
        }
    }
}

#[async_trait]
impl HttpTransport for MapleTransport {
    async fn post(
        &self,
        request: HttpRequest,
        cancel: CancellationToken,
    ) -> Result<HttpResponse, String> {
        // A completion streams its events; System One answers with one JSON body.
        let (path, accept) = match request.url.as_str() {
            CHAT_COMPLETIONS_PATH => (CHAT_COMPLETIONS_PATH, "text/event-stream"),
            SYSTEM_ONE_PATH => (SYSTEM_ONE_PATH, "application/json"),
            _ => return Err(PREPARE_ERROR_MESSAGE.to_string()),
        };
        let model = request_model(&request.body);
        if path != SYSTEM_ONE_PATH || self.wait_on_system_one {
            self.cooldown.wait(model.as_deref(), &cancel).await?;
        }
        let inference = inference_request(path, accept, request.body);
        // The send runs in its own task. The transport owns credential
        // reconciliation and must get to finish it even when the run is
        // stopped, or a rotated token would be stranded in the SDK's memory:
        // on a stop or a timeout the task cancels the transport and still
        // waits for it to settle, also after this future is dropped.
        let transport = Arc::clone(&self.transport);
        let cooldown = Arc::clone(&self.cooldown);
        let response_start_timeout = self.response_start_timeout;
        let send = tokio::spawn(async move {
            let transport_cancel = cancel.child_token();
            let response = transport.send_inference_request(inference, transport_cancel.clone());
            tokio::pin!(response);
            let start_timeout = tokio::time::sleep(response_start_timeout);
            tokio::pin!(start_timeout);
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    transport_cancel.cancel();
                    let _ = response.await;
                    Err(CANCELLED_MESSAGE.to_string())
                }
                _ = &mut start_timeout => {
                    transport_cancel.cancel();
                    let _ = response.await;
                    Err(REQUEST_TIMEOUT_MESSAGE.to_string())
                }
                response = &mut response => match response {
                    Ok(response) => {
                        into_http_response_with_cooldown(
                            response,
                            cancel,
                            model.as_deref(),
                            Some(&cooldown),
                        )
                        .await
                    }
                    Err(error) => Err(opensecret_error_message(error)),
                },
            }
        });
        send.await
            .unwrap_or_else(|_| Err(NETWORK_ERROR_MESSAGE.to_string()))
    }
}

pub fn inference_request(
    path: &'static str,
    accept: &'static str,
    body: Vec<u8>,
) -> InferenceRequest {
    let mut request = InferenceRequest::new(body.into());
    *request.method_mut() = http::Method::POST;
    *request.uri_mut() = http::Uri::from_static(path);
    request
        .headers_mut()
        .insert(http::header::ACCEPT, http::HeaderValue::from_static(accept));
    request.headers_mut().insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/json"),
    );
    request
}

/// A successful response streams on; a failed one becomes its fixed Maple
/// message, which Pi reports after the status.
#[cfg(any(test, feature = "test-support"))]
pub async fn into_http_response(
    response: InferenceResponse,
    cancel: CancellationToken,
) -> Result<HttpResponse, String> {
    into_http_response_with_cooldown(response, cancel, None, None).await
}

async fn into_http_response_with_cooldown(
    response: InferenceResponse,
    cancel: CancellationToken,
    model: Option<&str>,
    cooldown: Option<&RateLimitCooldown>,
) -> Result<HttpResponse, String> {
    let status = response.status();
    let headers = response_headers(response.headers());
    if status.is_success() {
        return Ok(HttpResponse {
            status: status.as_u16(),
            headers,
            body: guarded_body(response.into_body(), cancel),
        });
    }
    if has_exact_session_not_found_contract(status, response.headers()) {
        return Err(SECURE_CONNECTION_ERROR_MESSAGE.to_string());
    }
    let body = collect_bounded_body(response.into_body(), &cancel).await?;
    if status == http::StatusCode::TOO_MANY_REQUESTS
        && let Some(cooldown) = cooldown
    {
        cooldown.note_rate_limit(model, &headers, &body);
    }
    let message = map_inference_error(status, &headers, &body, error_message(&body).as_deref());
    Ok(HttpResponse {
        status: status.as_u16(),
        headers,
        body: futures_util::stream::once(async move {
            Ok(Bytes::from(
                json!({ "error": { "message": message } }).to_string(),
            ))
        })
        .boxed(),
    })
}

/// The response's headers, for Pi's response hook and its retries: names in
/// lowercase, values that are text.
fn response_headers(headers: &http::HeaderMap) -> Vec<(String, String)> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
        })
        .collect()
}

/// The decrypted body with an idle timeout per chunk and fixed error texts.
fn guarded_body(
    body: OpenSecretResponseBody,
    cancel: CancellationToken,
) -> BoxStream<'static, Result<Bytes, String>> {
    futures_util::stream::unfold(
        (body, cancel, false),
        |(mut body, cancel, finished)| async move {
            if finished {
                return None;
            }
            let item = tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(CANCELLED_MESSAGE.to_string()),
                next = tokio::time::timeout(STREAM_IDLE_TIMEOUT, body.next()) => match next {
                    Ok(Some(Ok(chunk))) => Ok(chunk),
                    Ok(Some(Err(error))) => Err(stream_error_message(error)),
                    Ok(None) => return None,
                    Err(_) => Err(STREAM_TIMEOUT_MESSAGE.to_string()),
                },
            };
            let finished = item.is_err();
            Some((item, (body, cancel, finished)))
        },
    )
    .boxed()
}

fn has_exact_session_not_found_contract(
    status: http::StatusCode,
    headers: &http::HeaderMap,
) -> bool {
    if status != http::StatusCode::BAD_REQUEST {
        return false;
    }
    let mut contract_values = headers.get_all(ERROR_CONTRACT_HEADER).iter();
    let Some(contract_version) = contract_values.next() else {
        return false;
    };
    if contract_values.next().is_some() || contract_version.as_bytes() != ERROR_CONTRACT_VERSION {
        return false;
    }
    let mut code_values = headers.get_all(ERROR_CODE_HEADER).iter();
    let Some(code) = code_values.next() else {
        return false;
    };
    code_values.next().is_none() && code.as_bytes() == SESSION_NOT_FOUND_ERROR_CODE
}

async fn collect_bounded_body(
    mut body: OpenSecretResponseBody,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, String> {
    let mut collected = Vec::new();
    loop {
        let next = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(CANCELLED_MESSAGE.to_string()),
            next = tokio::time::timeout(STREAM_IDLE_TIMEOUT, body.next()) => {
                next.map_err(|_| STREAM_TIMEOUT_MESSAGE.to_string())?
            }
        };
        let Some(chunk) = next else {
            break;
        };
        let chunk = chunk.map_err(|error| {
            log::warn!(
                "Failed to read an encrypted Maple error response ({})",
                opensecret_error_category(&error)
            );
            STREAM_ERROR_MESSAGE.to_string()
        })?;
        let remaining = MAX_ERROR_BODY_BYTES.saturating_sub(collected.len());
        if chunk.len() >= remaining {
            collected.extend_from_slice(&chunk[..remaining]);
            break;
        }
        collected.extend_from_slice(&chunk);
    }
    Ok(collected)
}

/// A fixed Maple message for this failure. A 403 is an out-of-usage refusal
/// only when the decrypted body says `usage_limit_reached` and a present
/// `x-opensecret-error-code` header agrees. Any other 403 keeps the generic
/// rejection, including a model the plan does not include and the free-tier
/// length limit.
fn map_inference_error(
    status: http::StatusCode,
    headers: &[(String, String)],
    body: &[u8],
    provider_message: Option<&str>,
) -> String {
    if usage_limit_reached(status, headers, body) {
        log::warn!(
            "Maple inference request failed (http_status_{})",
            status.as_u16()
        );
        return USAGE_LIMIT_MESSAGE.to_string();
    }
    if status == http::StatusCode::TOO_MANY_REQUESTS && is_inference_capacity(headers, body) {
        log::warn!(
            "Maple inference request failed (http_status_{})",
            status.as_u16()
        );
        return INFERENCE_CAPACITY_MESSAGE.to_string();
    }
    http_error_message(status, provider_message)
}

/// Whether this 403 is the account spending refusal, not another forbidden
/// response that shares the status.
fn usage_limit_reached(
    status: http::StatusCode,
    headers: &[(String, String)],
    body: &[u8],
) -> bool {
    if status != http::StatusCode::FORBIDDEN {
        return false;
    }
    if error_code(body).as_deref() != Some(USAGE_LIMIT_ERROR_CODE) {
        return false;
    }
    match header_values(headers, ERROR_CODE_HEADER).as_slice() {
        [] => true,
        [code] => *code == USAGE_LIMIT_ERROR_CODE,
        _ => false,
    }
}

fn header_values<'a>(headers: &'a [(String, String)], name: &str) -> Vec<&'a str> {
    headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
        .collect()
}

fn error_code(body: &[u8]) -> Option<String> {
    let payload: Value = serde_json::from_slice(body).ok()?;
    payload
        .pointer("/error/code")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// The provider's own message from an error body, used only to classify it.
fn error_message(body: &[u8]) -> Option<String> {
    let payload: Value = serde_json::from_slice(body).ok()?;
    payload
        .pointer("/error/message")
        .or_else(|| payload.get("message"))
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn http_error_message(status: http::StatusCode, provider_message: Option<&str>) -> String {
    log::warn!(
        "Maple inference request failed (http_status_{})",
        status.as_u16()
    );
    match status {
        http::StatusCode::UNAUTHORIZED => AUTHENTICATION_ERROR_MESSAGE.to_string(),
        http::StatusCode::PAYMENT_REQUIRED => CREDITS_EXHAUSTED_MESSAGE.to_string(),
        http::StatusCode::NOT_FOUND => ENDPOINT_NOT_FOUND_MESSAGE.to_string(),
        http::StatusCode::PAYLOAD_TOO_LARGE => CONTEXT_OVERFLOW_MESSAGE.to_string(),
        http::StatusCode::BAD_REQUEST
            if provider_message.is_some_and(is_context_length_exceeded_message) =>
        {
            CONTEXT_OVERFLOW_MESSAGE.to_string()
        }
        http::StatusCode::TOO_MANY_REQUESTS => RATE_LIMIT_MESSAGE.to_string(),
        _ if status.is_server_error() => {
            format!("Maple server error (status {})", status.as_u16())
        }
        _ => format!(
            "Maple rejected the inference request (status {})",
            status.as_u16()
        ),
    }
}

/// The fixed message for a failed OpenSecret send.
fn opensecret_error_message(error: maple_sdk::Error) -> String {
    log::warn!(
        "OpenSecret inference transport failed ({})",
        opensecret_error_category(&error)
    );
    opensecret_error_kind_message(error)
}

fn opensecret_error_kind_message(error: maple_sdk::Error) -> String {
    match error {
        maple_sdk::Error::Authentication(_) | maple_sdk::Error::Api { status: 401, .. } => {
            AUTHENTICATION_ERROR_MESSAGE.to_string()
        }
        maple_sdk::Error::Api { status, message } => {
            let status =
                http::StatusCode::from_u16(status).unwrap_or(http::StatusCode::BAD_GATEWAY);
            map_inference_error(status, &[], message.as_bytes(), Some(&message))
        }
        maple_sdk::Error::Http(error) => {
            if error.is_timeout() {
                REQUEST_TIMEOUT_MESSAGE.to_string()
            } else if error.is_connect() {
                CONNECT_ERROR_MESSAGE.to_string()
            } else {
                NETWORK_ERROR_MESSAGE.to_string()
            }
        }
        maple_sdk::Error::AttestationVerificationFailed(_) if error.is_device_clock_problem() => {
            DEVICE_CLOCK_ERROR_MESSAGE.to_string()
        }
        maple_sdk::Error::AttestationVerificationFailed(_) => {
            ATTESTATION_VERIFICATION_ERROR_MESSAGE.to_string()
        }
        maple_sdk::Error::Session(_)
        | maple_sdk::Error::Encryption(_)
        | maple_sdk::Error::Decryption(_)
        | maple_sdk::Error::InvalidResponse(_)
        | maple_sdk::Error::Crypto(_)
        | maple_sdk::Error::Cbor(_)
        | maple_sdk::Error::Io(_)
        | maple_sdk::Error::Utf8(_)
        | maple_sdk::Error::Base64Decode(_) => SECURE_CONNECTION_ERROR_MESSAGE.to_string(),
        maple_sdk::Error::Serialization(_)
        | maple_sdk::Error::Configuration(_)
        | maple_sdk::Error::Other(_) => PREPARE_ERROR_MESSAGE.to_string(),
    }
}

/// A failure while the encrypted response streams. A broken secure session
/// cannot be retried; anything else reads as a transient network failure.
fn stream_error_message(error: maple_sdk::Error) -> String {
    log::warn!(
        "Failed to read the encrypted Maple response stream ({})",
        opensecret_error_category(&error)
    );
    match opensecret_error_kind_message(error) {
        message if message == SECURE_CONNECTION_ERROR_MESSAGE => message,
        message if message == AUTHENTICATION_ERROR_MESSAGE => message,
        _ => STREAM_ERROR_MESSAGE.to_string(),
    }
}

/// Whether a provider's 400 text says the input was too long.
pub fn is_context_length_exceeded_message(text: &str) -> bool {
    let text_lower = text.to_lowercase();

    let direct_context_phrases = [
        "context length",
        "context_length_exceeded",
        "context window",
        "context_window_exceeded",
        "context limit",
        "maximum context",
        "max context",
        "maximum prompt length",
        "max prompt length",
    ];
    if direct_context_phrases
        .iter()
        .any(|phrase| text_lower.contains(phrase))
    {
        return true;
    }

    if text_lower.contains("reduce the length")
        && ["message", "messages", "input", "prompt"]
            .iter()
            .any(|word| text_lower.contains(word))
    {
        return true;
    }

    if [
        "input is too long",
        "input too long",
        "prompt is too long",
        "prompt too long",
    ]
    .iter()
    .any(|phrase| text_lower.contains(phrase))
    {
        return true;
    }

    let mentions_prompt_input_tokens = [
        "input token",
        "input length",
        "prompt token",
        "prompt length",
        "message token",
        "messages token",
        "request token",
        "total token",
    ]
    .iter()
    .any(|phrase| text_lower.contains(phrase));
    let mentions_limit = [
        "model limit",
        "model's limit",
        "maximum allowed",
        "max allowed",
        "maximum number of tokens",
        "token limit",
        "tokens limit",
    ]
    .iter()
    .any(|phrase| text_lower.contains(phrase));
    let mentions_overflow = ["exceed", "too long", "too large", "over the limit"]
        .iter()
        .any(|phrase| text_lower.contains(phrase));

    let words = text_lower.split(|character: char| !character.is_ascii_alphanumeric());
    let mentions_request = words.clone().any(|word| word == "request");
    let mentions_bytes = words.clone().any(|word| matches!(word, "byte" | "bytes"));
    let mentions_content_length = ["content length", "content-length"]
        .iter()
        .any(|phrase| text_lower.contains(phrase));
    let mentions_request_data_size = [
        "request size",
        "requestsize",
        "request body size",
        "request payload size",
        "payload size",
        "body size",
    ]
    .iter()
    .any(|phrase| text_lower.contains(phrase));
    let request_data_too_large = [
        "request body is too large",
        "request body too large",
        "request payload is too large",
        "request payload too large",
        "payload is too large",
        "payload too large",
    ]
    .iter()
    .any(|phrase| text_lower.contains(phrase));
    let mentions_byte_limit = mentions_request_data_size
        || request_data_too_large
        || (mentions_content_length && (mentions_request || mentions_bytes));
    if mentions_byte_limit && mentions_overflow {
        return true;
    }

    mentions_prompt_input_tokens && mentions_limit && mentions_overflow
}

/// A stable category for an SDK failure, safe to log.
pub fn opensecret_error_category(error: &maple_sdk::Error) -> &'static str {
    match error {
        maple_sdk::Error::Http(_) => "http",
        maple_sdk::Error::Serialization(_) => "serialization",
        maple_sdk::Error::Cbor(_) => "cbor",
        maple_sdk::Error::Crypto(_) => "crypto",
        maple_sdk::Error::AttestationVerificationFailed(_) => "attestation",
        maple_sdk::Error::Session(_) => "session",
        maple_sdk::Error::Encryption(_) => "encryption",
        maple_sdk::Error::Decryption(_) => "decryption",
        maple_sdk::Error::Authentication(_) => "authentication",
        maple_sdk::Error::InvalidResponse(_) => "invalid_response",
        maple_sdk::Error::Api { .. } => "api",
        maple_sdk::Error::Configuration(_) => "configuration",
        maple_sdk::Error::Io(_) => "io",
        maple_sdk::Error::Utf8(_) => "utf8",
        maple_sdk::Error::Base64Decode(_) => "base64",
        maple_sdk::Error::Other(_) => "other",
    }
}

#[cfg(test)]
mod tests;

/// Source-owned presentation codes for our diagnostics, including Pi wrappers.
/// The original diagnostic remains unchanged for retry/overflow classifiers.
pub fn error_presentation(message: &str) -> Option<&'static str> {
    if message.contains(DEVICE_CLOCK_ERROR_MESSAGE) {
        return Some("clock");
    }
    if message.contains(AUTHENTICATION_ERROR_MESSAGE) {
        return Some("authentication");
    }
    if message.contains(CREDITS_EXHAUSTED_MESSAGE) {
        return Some("credits");
    }
    if message.contains(CONTEXT_OVERFLOW_MESSAGE) {
        return Some("context");
    }
    if message.contains(RATE_LIMIT_MESSAGE) || message.contains(INFERENCE_CAPACITY_MESSAGE) {
        return Some("rate-limit");
    }
    if message.contains(ENDPOINT_NOT_FOUND_MESSAGE) {
        return Some("endpoint");
    }
    if message.contains(REQUEST_TIMEOUT_MESSAGE) {
        return Some("timeout");
    }
    if message.contains(CONNECT_ERROR_MESSAGE) {
        return Some("connect");
    }
    if message.contains(NETWORK_ERROR_MESSAGE) {
        return Some("network");
    }
    if message.contains(STREAM_TIMEOUT_MESSAGE) {
        return Some("stream-timeout");
    }
    if message.contains(STREAM_ERROR_MESSAGE) {
        return Some("stream");
    }
    if message.contains(ATTESTATION_VERIFICATION_ERROR_MESSAGE) {
        return Some("attestation");
    }
    if message.contains(SECURE_CONNECTION_ERROR_MESSAGE) {
        return Some("secure-connection");
    }
    if message.contains(PREPARE_ERROR_MESSAGE) {
        return Some("prepare");
    }
    if message.contains(CANCELLED_MESSAGE) {
        return Some("cancelled");
    }
    None
}
