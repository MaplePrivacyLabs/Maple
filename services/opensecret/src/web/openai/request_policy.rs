//! Strict `/v1/chat/completions` request validator and sanitizer enforced across
//! ALL inference providers (Maple dedicated, shared Tinfoil, Continuum) before
//! billing, routing, or upstream forwarding.
//!
//! Closes:
//! - **C-1**: GPU worker fatal `ValueError` crashes (`logit_bias`, `allowed_token_ids`,
//!   `stop_token_ids`).
//! - **C-2**: Strict JSON boolean `stream` enforcement (preventing Pydantic string/int
//!   coercion OOM and 0-billing bypass).
//! - **C-3**: Amplification bounds (`n`, `max_tokens`/`max_completion_tokens`,
//!   `ignore_eos`, `min_tokens`, `use_beam_search`, `best_of`).
//! - **H-1**: `kv_transfer_params` tokenizer / anti-injection bypass.
//! - **H-2 / M-2**: Unbounded `structured_outputs`, `guided_*`, `response_format`
//!   schemas/regexes, `chat_template_kwargs`, `repetition_detection`, `bad_words`,
//!   `prompt_logprobs`, remote/non-image media parts, and caller routing/cache IDs.

use crate::model_config::{model_config, MAX_COMPLETION_TOKENS_CEILING};
use crate::ApiError;
use serde_json::{Map, Value};
use std::fmt;
use std::io;

/// Maximum number of entries in `logit_bias` (half of vLLM's 1024-entry GPU buffer).
pub(crate) const MAX_LOGIT_BIAS_ENTRIES: usize = 512;
pub(crate) const MIN_LOGIT_BIAS: f64 = -100.0;
pub(crate) const MAX_LOGIT_BIAS: f64 = 100.0;

/// Bounds on `n` (number of completions per request).
pub(crate) const MIN_CHAT_COMPLETION_CHOICES: u64 = 1;
pub(crate) const MAX_CHAT_COMPLETION_CHOICES: u64 = 8;

/// Hard upper cap on `max_tokens` / `max_completion_tokens` across all models,
/// sourced from the same ceiling published in the public model catalog.
pub(crate) const MAX_CHAT_COMPLETION_OUTPUT_TOKENS: usize = MAX_COMPLETION_TOKENS_CEILING;

/// Bounds on OpenAI `top_logprobs`.
pub(crate) const MAX_TOP_LOGPROBS: u64 = 20;

/// Bounds on OpenAI `stop` sequences.
pub(crate) const MAX_STOP_SEQUENCES: usize = 4;
pub(crate) const MAX_STOP_SEQUENCE_BYTES: usize = 256;

/// Bound on `prompt_cache_key`.
pub(crate) const MAX_PROMPT_CACHE_KEY_BYTES: usize = 256;

/// Bounds on vLLM `repetition_detection` parameters.
pub(crate) const MAX_REPETITION_PATTERN_SIZE: u64 = 64;
pub(crate) const MIN_REPETITION_COUNT: u64 = 2;
pub(crate) const MAX_REPETITION_COUNT: u64 = 64;

/// Bounds on `response_format` `json_schema` and schema regular expressions
/// (matching `tinfoilsh/inference/sidecar/policy.go`).
pub(crate) const MAX_RESPONSE_FORMAT_SCHEMA_BYTES: usize = 256 * 1024;
pub(crate) const MAX_RESPONSE_FORMAT_SCHEMA_NESTING: usize = 64;
pub(crate) const MAX_REGEX_PATTERN_BYTES: usize = 1024;
pub(crate) const MAX_REGEX_GROUP_NESTING: usize = 64;

/// Bounds on `tools` schemas (vLLM compiles `tools[*].function.parameters` into
/// xgrammar when `tool_choice` is `"required"`, a named tool, or strict mode).
pub(crate) const MAX_TOOL_SCHEMA_BYTES: usize = 256 * 1024;
pub(crate) const MAX_TOOL_SCHEMA_NESTING: usize = 64;
pub(crate) const MAX_TOOLS_REQUIRED_TOTAL_BYTES: usize = 256 * 1024;
pub(crate) const MAX_TOOLS_TOTAL_BYTES: usize = 1024 * 1024;

/// Maximum total inline image parts across all messages in one request.
pub(crate) const MAX_CHAT_MEDIA_ITEMS: usize = 64;

/// Top-level fields refused with HTTP 400 on any presence (including `null`).
pub(crate) const REFUSED_TOP_LEVEL_FIELDS: &[&str] = &[
    "kv_transfer_params",
    "ec_transfer_params",
    "chat_template",
    "prompt_embeds",
    "media_io_kwargs",
    "mm_processor_kwargs",
    "vllm_xargs",
    "priority",
    "best_of",
    "use_beam_search",
    "ignore_eos",
    "min_tokens",
    "prompt_logprobs",
    "prompt_logprob_token_ids",
    "prompt_logprob_start",
    "allowed_token_ids",
    "stop_token_ids",
    "logprob_token_ids",
    "bad_words",
    "guided_regex",
    "guided_json",
    "guided_grammar",
    "guided_choice",
    "guided_decoding_backend",
    "guided_whitespace_pattern",
    "structured_outputs",
    "return_prompt_text",
    "return_token_ids",
    "return_tokens_as_token_ids",
    "return_weight_versions",
    "routed_experts_prompt_start",
    "echo",
    "continue_final_message",
    "add_special_tokens",
    "documents",
    "mm_payload",
    "return_mm_kwargs",
    "stream_interval",
    "skip_reading_prefix_cache",
    "thinking_token_budget",
];

/// Top-level caller identifiers stripped across all providers.
pub(crate) const STRIPPED_TOP_LEVEL_FIELDS: &[&str] = &["request_id", "session_id"];

/// Exact case-sensitive `chat_template_kwargs` boolean keys allowed.
pub(crate) const ALLOWED_CHAT_TEMPLATE_KWARGS: &[&str] = &[
    "enable_thinking",
    "clear_thinking",
    "preserve_thinking",
    "thinking",
];

/// Allowed text content-part types in `messages[*].content[*]`.
pub(crate) const ALLOWED_TEXT_PART_TYPES: &[&str] = &[
    "text",
    "input_text",
    "output_text",
    "reasoning_text",
    "refusal",
    "summary_text",
    "thinking",
    "tool_reference",
];

/// Allowed image content-part types (must carry inline `data:image/` URLs only).
pub(crate) const ALLOWED_IMAGE_PART_TYPES: &[&str] = &["image_url", "input_image"];

/// Media/embedding fields forbidden on any content part regardless of `type`.
pub(crate) const FORBIDDEN_MEDIA_FIELDS: &[&str] = &[
    "audio_url",
    "input_audio",
    "video_url",
    "image_pil",
    "image_embeds",
    "audio_embeds",
    "video_embeds",
];

/// Keys carrying regular expressions inside JSON schemas (`response_format`, `tools`).
const PATTERN_FIELDS: &[&str] = &["pattern", "regex", "whitespace_pattern"];

/// Sanitized HTTP 400 rejection from the `/v1/chat/completions` request policy.
/// Never echoes untrusted caller values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatRequestPolicyError {
    param: Option<&'static str>,
    message: &'static str,
}

impl ChatRequestPolicyError {
    pub(crate) const fn new(param: Option<&'static str>, message: &'static str) -> Self {
        Self { param, message }
    }

    pub(crate) const fn param(&self) -> Option<&'static str> {
        self.param
    }
}

impl fmt::Display for ChatRequestPolicyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

fn reject(param: Option<&'static str>, message: &'static str) -> ApiError {
    ApiError::InvalidCompletionRequest(ChatRequestPolicyError::new(param, message))
}

/// Strictly parses the optional top-level `stream` field as a JSON boolean.
/// Absent means `false`; any non-boolean value (including `"true"`, `1`, `null`)
/// is rejected with HTTP 400.
pub(crate) fn parse_strict_stream_flag(body: &Map<String, Value>) -> Result<bool, ApiError> {
    match body.get("stream") {
        None => Ok(false),
        Some(Value::Bool(flag)) => Ok(*flag),
        Some(_) => Err(reject(Some("stream"), "Field 'stream' must be a boolean.")),
    }
}

/// Validates and sanitizes an inbound `/v1/chat/completions` JSON request body
/// before billing, model routing, or provider forwarding.
pub(crate) fn validate_and_sanitize_chat_completion_request(
    body: &mut Value,
) -> Result<(), ApiError> {
    let Some(obj) = body.as_object_mut() else {
        return Err(reject(None, "Request body must be a JSON object."));
    };

    for &field in REFUSED_TOP_LEVEL_FIELDS {
        if obj.contains_key(field) {
            return Err(reject(
                Some(field),
                "Unsupported inference request parameter.",
            ));
        }
    }

    strip_top_level_caller_identifiers(obj);

    let _ = parse_strict_stream_flag(obj)?;

    if let Some(stream_options) = obj.get("stream_options") {
        validate_stream_options(stream_options)?;
    }

    if let Some(logit_bias) = obj.get("logit_bias") {
        validate_logit_bias(logit_bias)?;
    }

    if let Some(n) = obj.get("n") {
        validate_choices(n)?;
    }

    validate_output_token_field(obj, "max_tokens", MAX_CHAT_COMPLETION_OUTPUT_TOKENS)?;
    validate_output_token_field(
        obj,
        "max_completion_tokens",
        MAX_CHAT_COMPLETION_OUTPUT_TOKENS,
    )?;

    if let Some(top_logprobs) = obj.get("top_logprobs") {
        validate_top_logprobs(top_logprobs)?;
    }

    if let Some(stop) = obj.get("stop") {
        validate_stop(stop)?;
    }

    if let Some(prompt_cache_key) = obj.get("prompt_cache_key") {
        validate_prompt_cache_key(prompt_cache_key)?;
    }

    if let Some(include_reasoning) = obj.get("include_reasoning") {
        if !include_reasoning.is_null() && !include_reasoning.is_boolean() {
            return Err(reject(
                Some("include_reasoning"),
                "Field 'include_reasoning' must be a boolean.",
            ));
        }
    }

    if let Some(repetition_detection) = obj.get("repetition_detection") {
        validate_repetition_detection(repetition_detection)?;
    }

    if let Some(chat_template_kwargs) = obj.get("chat_template_kwargs") {
        validate_chat_template_kwargs(chat_template_kwargs)?;
    }

    if let Some(response_format) = obj.get("response_format") {
        validate_response_format(response_format)?;
    }

    if let Some(tools) = obj.get("tools") {
        validate_tools(tools, obj.get("tool_choice"))?;
    }

    if let Some(messages) = obj.get_mut("messages") {
        validate_and_sanitize_messages(messages)?;
    }

    Ok(())
}

/// Effective maximum completion/output tokens allowed for `resolved_model`,
/// aligned with the public catalog's `max_completion_tokens` and hard-capped
/// at [`MAX_CHAT_COMPLETION_OUTPUT_TOKENS`].
pub(crate) fn model_output_token_limit(resolved_model: &str) -> u64 {
    model_config(resolved_model)
        .max_completion_tokens
        .min(MAX_CHAT_COMPLETION_OUTPUT_TOKENS) as u64
}

/// Enforces the resolved model's catalog `max_completion_tokens` ceiling (capped
/// at [`MAX_CHAT_COMPLETION_OUTPUT_TOKENS`]) on `max_tokens` and
/// `max_completion_tokens`.
pub(crate) fn validate_model_output_token_limits(
    body: &Value,
    resolved_model: &str,
) -> Result<(), ApiError> {
    let Some(obj) = body.as_object() else {
        return Ok(());
    };
    let max_allowed = model_output_token_limit(resolved_model) as usize;
    validate_output_token_field(obj, "max_tokens", max_allowed)?;
    validate_output_token_field(obj, "max_completion_tokens", max_allowed)?;
    Ok(())
}

/// Applies the shared effective output-token ceiling before provider
/// serialization across all surfaces (Chat Completions, Responses, and internal
/// helpers):
/// - Strips explicit `null` `max_tokens` / `max_completion_tokens` fields.
/// - Clamps any explicit positive limit to [`model_output_token_limit`].
/// - When neither limit is present (e.g. Maple Work or SDK callers omitting
///   `max_tokens`), injects a safe default `max_tokens <= model_output_token_limit`
///   clamped against remaining context (`context_window - conservative_prompt`)
///   so long prompts near `max_model_len` never fail vLLM with HTTP 400 while
///   shorter prompts cannot exceed the 131,072 output ceiling.
pub(crate) fn apply_effective_output_token_cap(
    body: &mut Map<String, Value>,
    resolved_model: &str,
    estimated_prompt_tokens: i32,
) {
    let hard_cap = model_output_token_limit(resolved_model);
    if hard_cap == 0 {
        return;
    }

    for field in ["max_tokens", "max_completion_tokens"] {
        if body.get(field).is_some_and(Value::is_null) {
            body.remove(field);
        } else if let Some(val) = body.get_mut(field) {
            if let Some(n) = val.as_u64() {
                if n > hard_cap {
                    *val = Value::from(hard_cap);
                }
            }
        }
    }

    if body.contains_key("max_tokens") || body.contains_key("max_completion_tokens") {
        return;
    }

    let context_window = model_config(resolved_model).context_window as u64;
    let prompt_tokens = u64::try_from(estimated_prompt_tokens.max(0)).unwrap_or(0);
    // Add a 25% + 1024-token margin for tokenizer differences between
    // cl100k_base and model-specific BPE vocabularies / chat templates.
    let conservative_prompt = prompt_tokens
        .saturating_add(prompt_tokens / 4)
        .saturating_add(1024);
    let safe_remaining = context_window.saturating_sub(conservative_prompt);

    if safe_remaining >= hard_cap {
        body.insert("max_tokens".to_string(), Value::from(hard_cap));
    }
    // Otherwise the prompt is close enough to `context_window` that injecting a
    // conservative default could either falsely trigger HTTP 400 or collapse to
    // a tiny limit (e.g. `max_tokens: 1`), so leave `max_tokens` omitted and let
    // the provider enforce its own exact `max_model_len - exact_prompt_len`
    // ceiling.
}

/// Defense-in-depth sanitizer applied across ALL providers right before upstream
/// serialization: strips top-level `request_id`/`session_id` and `uuid` on every
/// message content part (both media and non-media).
pub(crate) fn strip_caller_identifiers_across_providers(body: &mut Value) {
    let Some(obj) = body.as_object_mut() else {
        return;
    };
    strip_top_level_caller_identifiers(obj);
    let Some(messages) = obj.get_mut("messages").and_then(Value::as_array_mut) else {
        return;
    };
    for message in messages {
        let Some(parts) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for part in parts {
            if let Some(part_obj) = part.as_object_mut() {
                part_obj.remove("uuid");
            }
        }
    }
}

fn strip_top_level_caller_identifiers(obj: &mut Map<String, Value>) {
    for &field in STRIPPED_TOP_LEVEL_FIELDS {
        obj.remove(field);
    }
}

fn validate_stream_options(value: &Value) -> Result<(), ApiError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(opts) = value.as_object() else {
        return Err(reject(
            Some("stream_options"),
            "Field 'stream_options' must be an object.",
        ));
    };
    for &bool_field in &["include_usage", "continuous_usage_stats"] {
        if let Some(flag) = opts.get(bool_field) {
            if !flag.is_null() && !flag.is_boolean() {
                return Err(reject(
                    Some("stream_options"),
                    "Boolean fields in 'stream_options' must be booleans.",
                ));
            }
        }
    }
    Ok(())
}

fn validate_logit_bias(value: &Value) -> Result<(), ApiError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(map) = value.as_object() else {
        return Err(reject(
            Some("logit_bias"),
            "Field 'logit_bias' must be an object.",
        ));
    };
    if map.len() > MAX_LOGIT_BIAS_ENTRIES {
        return Err(reject(
            Some("logit_bias"),
            "Field 'logit_bias' exceeds maximum of 512 entries.",
        ));
    }
    for (token_id, bias_value) in map {
        if !is_canonical_token_id(token_id) {
            return Err(reject(
                Some("logit_bias"),
                "Keys in 'logit_bias' must be non-negative integer token IDs.",
            ));
        }
        let Some(bias) = bias_value.as_f64() else {
            return Err(reject(
                Some("logit_bias"),
                "Values in 'logit_bias' must be finite numbers in [-100, 100].",
            ));
        };
        if !bias.is_finite() || !(MIN_LOGIT_BIAS..=MAX_LOGIT_BIAS).contains(&bias) {
            return Err(reject(
                Some("logit_bias"),
                "Values in 'logit_bias' must be finite numbers in [-100, 100].",
            ));
        }
    }
    Ok(())
}

fn is_canonical_token_id(key: &str) -> bool {
    // vLLM's GPU LogitBiasState stores token IDs in signed `torch.int32`.
    !key.is_empty()
        && key.bytes().all(|b| b.is_ascii_digit())
        && !(key.len() > 1 && key.starts_with('0'))
        && key.parse::<i32>().is_ok()
}

fn validate_choices(value: &Value) -> Result<(), ApiError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(n) = value.as_u64() else {
        return Err(reject(
            Some("n"),
            "Field 'n' must be an integer between 1 and 8.",
        ));
    };
    if !(MIN_CHAT_COMPLETION_CHOICES..=MAX_CHAT_COMPLETION_CHOICES).contains(&n) {
        return Err(reject(
            Some("n"),
            "Field 'n' must be an integer between 1 and 8.",
        ));
    }
    Ok(())
}

fn validate_output_token_field(
    obj: &Map<String, Value>,
    field: &'static str,
    max_allowed: usize,
) -> Result<(), ApiError> {
    let Some(value) = obj.get(field) else {
        return Ok(());
    };
    if value.is_null() {
        return Ok(());
    }
    let Some(tokens) = value.as_u64() else {
        return Err(reject(
            Some(field),
            "Output token limit must be a positive integer within the model limit.",
        ));
    };
    if tokens == 0 || tokens > max_allowed as u64 {
        return Err(reject(
            Some(field),
            "Output token limit must be a positive integer within the model limit.",
        ));
    }
    Ok(())
}

fn validate_top_logprobs(value: &Value) -> Result<(), ApiError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(top_logprobs) = value.as_u64() else {
        return Err(reject(
            Some("top_logprobs"),
            "Field 'top_logprobs' must be an integer between 0 and 20.",
        ));
    };
    if top_logprobs > MAX_TOP_LOGPROBS {
        return Err(reject(
            Some("top_logprobs"),
            "Field 'top_logprobs' must be an integer between 0 and 20.",
        ));
    }
    Ok(())
}

fn validate_stop(value: &Value) -> Result<(), ApiError> {
    if value.is_null() {
        return Ok(());
    }
    match value {
        Value::String(s) => {
            if s.len() > MAX_STOP_SEQUENCE_BYTES {
                return Err(reject(
                    Some("stop"),
                    "Field 'stop' entries must not exceed 256 bytes.",
                ));
            }
            Ok(())
        }
        Value::Array(items) => {
            if items.len() > MAX_STOP_SEQUENCES {
                return Err(reject(
                    Some("stop"),
                    "Field 'stop' must contain at most 4 strings.",
                ));
            }
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(reject(
                        Some("stop"),
                        "Field 'stop' must be a string or array of strings.",
                    ));
                };
                if s.len() > MAX_STOP_SEQUENCE_BYTES {
                    return Err(reject(
                        Some("stop"),
                        "Field 'stop' entries must not exceed 256 bytes.",
                    ));
                }
            }
            Ok(())
        }
        _ => Err(reject(
            Some("stop"),
            "Field 'stop' must be a string or array of strings.",
        )),
    }
}

fn validate_prompt_cache_key(value: &Value) -> Result<(), ApiError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(key) = value.as_str() else {
        return Err(reject(
            Some("prompt_cache_key"),
            "Field 'prompt_cache_key' must be a string of at most 256 bytes.",
        ));
    };
    if key.len() > MAX_PROMPT_CACHE_KEY_BYTES {
        return Err(reject(
            Some("prompt_cache_key"),
            "Field 'prompt_cache_key' must be a string of at most 256 bytes.",
        ));
    }
    Ok(())
}

fn validate_repetition_detection(value: &Value) -> Result<(), ApiError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(settings) = value.as_object() else {
        return Err(reject(
            Some("repetition_detection"),
            "Field 'repetition_detection' must be an object.",
        ));
    };
    for key in settings.keys() {
        if !matches!(
            key.as_str(),
            "max_pattern_size" | "min_pattern_size" | "min_count"
        ) {
            return Err(reject(
                Some("repetition_detection"),
                "Field 'repetition_detection' contains an unsupported key.",
            ));
        }
    }

    let max_pattern_size = parse_optional_u64(settings.get("max_pattern_size")).map_err(|()| {
        reject(
            Some("repetition_detection"),
            "Invalid 'repetition_detection.max_pattern_size'.",
        )
    })?;
    if let Some(max_size) = max_pattern_size {
        if max_size > MAX_REPETITION_PATTERN_SIZE {
            return Err(reject(
                Some("repetition_detection"),
                "Field 'repetition_detection.max_pattern_size' must be <= 64.",
            ));
        }
    }

    let min_pattern_size = parse_optional_u64(settings.get("min_pattern_size")).map_err(|()| {
        reject(
            Some("repetition_detection"),
            "Invalid 'repetition_detection.min_pattern_size'.",
        )
    })?;
    if let Some(min_size) = min_pattern_size {
        let effective_max = max_pattern_size.unwrap_or(0);
        if min_size > MAX_REPETITION_PATTERN_SIZE || min_size > effective_max {
            return Err(reject(
                Some("repetition_detection"),
                "Field 'repetition_detection.min_pattern_size' must be <= max_pattern_size.",
            ));
        }
    }

    let min_count = parse_optional_u64(settings.get("min_count")).map_err(|()| {
        reject(
            Some("repetition_detection"),
            "Invalid 'repetition_detection.min_count'.",
        )
    })?;
    if let Some(count) = min_count {
        if count != 0 && !(MIN_REPETITION_COUNT..=MAX_REPETITION_COUNT).contains(&count) {
            return Err(reject(
                Some("repetition_detection"),
                "Field 'repetition_detection.min_count' must be 0 or between 2 and 64.",
            ));
        }
    }
    if max_pattern_size.unwrap_or(0) > 0 && min_count.unwrap_or(0) < MIN_REPETITION_COUNT {
        return Err(reject(
            Some("repetition_detection"),
            "Field 'repetition_detection.min_count' must be >= 2 when max_pattern_size > 0.",
        ));
    }

    Ok(())
}

fn parse_optional_u64(value: Option<&Value>) -> Result<Option<u64>, ()> {
    match value {
        None => Ok(None),
        // Explicit `null` on individual repetition_detection subfields is
        // rejected because vLLM's RepetitionDetectionParams declares
        // non-optional `int = 0` fields.
        Some(v) => v.as_u64().map(Some).ok_or(()),
    }
}

fn validate_chat_template_kwargs(value: &Value) -> Result<(), ApiError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(kwargs) = value.as_object() else {
        return Err(reject(
            Some("chat_template_kwargs"),
            "Field 'chat_template_kwargs' must be an object.",
        ));
    };
    for (key, val) in kwargs {
        if !ALLOWED_CHAT_TEMPLATE_KWARGS.contains(&key.as_str()) {
            return Err(reject(
                Some("chat_template_kwargs"),
                "Unsupported key in 'chat_template_kwargs'.",
            ));
        }
        if !val.is_boolean() {
            return Err(reject(
                Some("chat_template_kwargs"),
                "Allowed keys in 'chat_template_kwargs' must have boolean values.",
            ));
        }
    }
    Ok(())
}

fn validate_response_format(value: &Value) -> Result<(), ApiError> {
    if value.is_null() {
        return Ok(());
    }
    let Some(obj) = value.as_object() else {
        return Err(reject(
            Some("response_format"),
            "Field 'response_format' must be an object.",
        ));
    };
    let Some(format_type) = obj.get("type").and_then(Value::as_str) else {
        return Err(reject(
            Some("response_format"),
            "Field 'response_format.type' must be 'text', 'json_object', or 'json_schema'.",
        ));
    };
    match format_type {
        "text" | "json_object" => {
            if obj.keys().any(|k| k != "type") {
                return Err(reject(
                    Some("response_format"),
                    "Unexpected extra field in 'response_format'.",
                ));
            }
            Ok(())
        }
        "json_schema" => {
            if obj.keys().any(|k| k != "type" && k != "json_schema") {
                return Err(reject(
                    Some("response_format"),
                    "Unexpected extra field in 'response_format'.",
                ));
            }
            let Some(json_schema) = obj.get("json_schema").and_then(Value::as_object) else {
                return Err(reject(
                    Some("response_format"),
                    "Field 'response_format.json_schema' must be an object.",
                ));
            };
            let json_schema_val = obj.get("json_schema").expect("checked above");
            if !json_value_within_bytes(json_schema_val, MAX_RESPONSE_FORMAT_SCHEMA_BYTES) {
                return Err(reject(
                    Some("response_format"),
                    "Field 'response_format.json_schema' exceeds 256 KiB limit.",
                ));
            }
            if let Some(schema) = json_schema.get("schema") {
                if !schema.is_null() {
                    if !schema.is_object() {
                        return Err(reject(
                            Some("response_format"),
                            "Field 'response_format.json_schema.schema' must be an object.",
                        ));
                    }
                    if json_nesting_depth(schema) > MAX_RESPONSE_FORMAT_SCHEMA_NESTING {
                        return Err(reject(
                            Some("response_format"),
                            "Field 'response_format.json_schema.schema' exceeds nesting limit of 64.",
                        ));
                    }
                }
            }
            // Also bound outer json_schema nesting in case nested data sits outside `schema`.
            if json_nesting_depth(json_schema_val) > MAX_RESPONSE_FORMAT_SCHEMA_NESTING + 1 {
                return Err(reject(
                    Some("response_format"),
                    "Field 'response_format.json_schema' exceeds nesting limit.",
                ));
            }
            inspect_patterns(json_schema_val, Some("response_format"))?;
            Ok(())
        }
        _ => Err(reject(
            Some("response_format"),
            "Field 'response_format.type' must be 'text', 'json_object', or 'json_schema'.",
        )),
    }
}

/// Checks whether serializing `value` fits within `max_bytes`, stopping as soon
/// as the limit is exceeded so huge schemas cannot consume O(body) CPU.
fn json_value_within_bytes(value: &Value, max_bytes: usize) -> bool {
    struct BoundedCounter {
        written: usize,
        limit: usize,
    }

    impl io::Write for BoundedCounter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let next = self.written.saturating_add(buf.len());
            if next > self.limit {
                return Err(io::Error::other("byte limit exceeded"));
            }
            self.written = next;
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut counter = BoundedCounter {
        written: 0,
        limit: max_bytes,
    };
    serde_json::to_writer(&mut counter, value).is_ok()
}

fn json_nesting_depth(value: &Value) -> usize {
    match value {
        Value::Array(items) => 1 + items.iter().map(json_nesting_depth).max().unwrap_or(0),
        Value::Object(map) => 1 + map.values().map(json_nesting_depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// Recursively inspects all `pattern` / `regex` / `whitespace_pattern` string
/// values and `patternProperties` keys in a JSON value (matching
/// `tinfoilsh/inference/sidecar/policy.go`).
fn inspect_patterns(value: &Value, param: Option<&'static str>) -> Result<(), ApiError> {
    match value {
        Value::Array(items) => {
            for item in items {
                inspect_patterns(item, param)?;
            }
            Ok(())
        }
        Value::Object(map) => {
            for (key, child) in map {
                if PATTERN_FIELDS.contains(&key.as_str()) {
                    if let Some(pattern) = child.as_str() {
                        bound_regex_pattern(pattern, param)?;
                    }
                }
                if key == "patternProperties" {
                    if let Some(properties) = child.as_object() {
                        for pattern in properties.keys() {
                            bound_regex_pattern(pattern, param)?;
                        }
                    }
                }
                inspect_patterns(child, param)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

fn bound_regex_pattern(pattern: &str, param: Option<&'static str>) -> Result<(), ApiError> {
    if pattern.len() > MAX_REGEX_PATTERN_BYTES {
        return Err(reject(
            param,
            "Regular expression pattern exceeds 1024 byte limit.",
        ));
    }
    if pattern
        .chars()
        .any(|ch| ch.is_control() && !ch.is_whitespace())
    {
        return Err(reject(
            param,
            "Regular expression pattern must not contain control characters.",
        ));
    }
    bound_regex_groups(pattern, param)
}

/// Bounds regular expression group nesting depth, matching
/// `tinfoilsh/inference/sidecar/policy.go`'s `boundGroups`: escaped brackets and
/// brackets inside `[...]` classes do not open groups; a class closes at the
/// first unescaped `]`.
fn bound_regex_groups(pattern: &str, param: Option<&'static str>) -> Result<(), ApiError> {
    let mut depth = 0usize;
    let mut escaped = false;
    let mut in_class = false;
    for ch in pattern.chars() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if in_class {
            if ch == ']' {
                in_class = false;
            }
        } else if ch == '[' {
            in_class = true;
        } else if ch == '(' {
            depth += 1;
            if depth > MAX_REGEX_GROUP_NESTING {
                return Err(reject(
                    param,
                    "Regular expression pattern exceeds group nesting limit of 64.",
                ));
            }
        } else if ch == ')' && depth > 0 {
            depth -= 1;
        }
    }
    Ok(())
}

fn is_forced_tool_choice(tool_choice: Option<&Value>) -> bool {
    match tool_choice {
        Some(Value::String(choice)) => choice == "required",
        Some(Value::Object(_)) => true,
        _ => false,
    }
}

fn validate_tools(tools_value: &Value, tool_choice: Option<&Value>) -> Result<(), ApiError> {
    if tools_value.is_null() {
        return Ok(());
    }
    let Some(tools) = tools_value.as_array() else {
        return Err(reject(Some("tools"), "Field 'tools' must be an array."));
    };
    let total_limit = if is_forced_tool_choice(tool_choice) {
        MAX_TOOLS_REQUIRED_TOTAL_BYTES
    } else {
        MAX_TOOLS_TOTAL_BYTES
    };
    if !json_value_within_bytes(tools_value, total_limit) {
        return Err(reject(
            Some("tools"),
            "Field 'tools' exceeds maximum allowed serialized size.",
        ));
    }
    for tool in tools {
        let Some(tool_obj) = tool.as_object() else {
            return Err(reject(
                Some("tools"),
                "Each entry in 'tools' must be an object.",
            ));
        };
        if json_nesting_depth(tool) > MAX_TOOL_SCHEMA_NESTING + 4 {
            return Err(reject(
                Some("tools"),
                "Tool definition exceeds maximum JSON nesting depth.",
            ));
        }
        let parameters = tool_obj
            .get("function")
            .and_then(Value::as_object)
            .and_then(|func| func.get("parameters"))
            .or_else(|| tool_obj.get("parameters"));
        if let Some(params) = parameters {
            if !params.is_null() {
                if !params.is_object() {
                    return Err(reject(
                        Some("tools"),
                        "Tool 'parameters' schema must be an object.",
                    ));
                }
                if !json_value_within_bytes(params, MAX_TOOL_SCHEMA_BYTES) {
                    return Err(reject(
                        Some("tools"),
                        "Tool 'parameters' schema exceeds 256 KiB limit.",
                    ));
                }
                if json_nesting_depth(params) > MAX_TOOL_SCHEMA_NESTING {
                    return Err(reject(
                        Some("tools"),
                        "Tool 'parameters' schema exceeds nesting limit of 64.",
                    ));
                }
            }
        }
    }
    inspect_patterns(tools_value, Some("tools"))
}

fn validate_and_sanitize_messages(messages_value: &mut Value) -> Result<(), ApiError> {
    let Some(messages) = messages_value.as_array_mut() else {
        return Err(reject(
            Some("messages"),
            "Field 'messages' must be an array.",
        ));
    };
    let mut media_count = 0usize;
    for message in messages {
        let Some(message_obj) = message.as_object_mut() else {
            return Err(reject(
                Some("messages"),
                "Each entry in 'messages' must be an object.",
            ));
        };
        // vLLM v0.35.0 renames `reasoning_content` -> `reasoning` and passes
        // dict values (`{"type": "prompt_embeds", ...}`) to content-part parsing.
        // Restrict both fields strictly to string or null.
        for &reasoning_field in &["reasoning", "reasoning_content"] {
            if let Some(val) = message_obj.get(reasoning_field) {
                if !val.is_null() && !val.is_string() {
                    return Err(reject(
                        Some("messages"),
                        "Message reasoning fields must be strings or null.",
                    ));
                }
            }
        }
        let Some(content) = message_obj.get_mut("content") else {
            continue;
        };
        match content {
            Value::Null | Value::String(_) => {}
            Value::Array(parts) => {
                for part in parts {
                    if part.is_string() {
                        continue;
                    }
                    let Some(part_obj) = part.as_object_mut() else {
                        return Err(reject(
                            Some("messages"),
                            "Message content parts must be objects or strings.",
                        ));
                    };
                    let is_media = validate_and_sanitize_content_part(part_obj)?;
                    if is_media {
                        media_count += 1;
                        if media_count > MAX_CHAT_MEDIA_ITEMS {
                            return Err(reject(
                                Some("messages"),
                                "Request exceeds maximum of 64 inline media items.",
                            ));
                        }
                    }
                }
            }
            _ => {
                return Err(reject(
                    Some("messages"),
                    "Message 'content' must be a string, array, or null.",
                ));
            }
        }
    }
    Ok(())
}

/// Validates one object content part, strips `uuid` unconditionally, and returns
/// `Ok(true)` if the part carries an inline image.
fn validate_and_sanitize_content_part(part: &mut Map<String, Value>) -> Result<bool, ApiError> {
    // Always strip caller-supplied content part `uuid` on both media and non-media parts.
    part.remove("uuid");

    // Reject any forbidden media or tensor-embedding field regardless of `type`.
    for key in part.keys() {
        if FORBIDDEN_MEDIA_FIELDS.contains(&key.as_str()) || key.ends_with("_embeds") {
            return Err(reject(
                Some("messages"),
                "Unsupported media or embedding content part.",
            ));
        }
    }

    let effective_type: &str = match part.get("type") {
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => {
            return Err(reject(
                Some("messages"),
                "Content part 'type' must be a string.",
            ));
        }
        None => {
            // Untyped shorthand is accepted only when the part is solely `image_url`.
            if part.len() == 1 && part.contains_key("image_url") {
                "image_url"
            } else {
                return Err(reject(
                    Some("messages"),
                    "Content part type is missing or not accepted.",
                ));
            }
        }
    };

    if ALLOWED_TEXT_PART_TYPES.contains(&effective_type) {
        if part.contains_key("image_url") {
            return Err(reject(
                Some("messages"),
                "Text content parts must not carry media references.",
            ));
        }
        return Ok(false);
    }

    if ALLOWED_IMAGE_PART_TYPES.contains(&effective_type) {
        if part.contains_key("file_id") {
            return Err(reject(
                Some("messages"),
                "Image content parts must use inline 'data:image/' URLs.",
            ));
        }
        let url = extract_image_url(part).ok_or_else(|| {
            reject(
                Some("messages"),
                "Image content parts must use inline 'data:image/' URLs.",
            )
        })?;
        validate_inline_image_data_url(url)?;
        return Ok(true);
    }

    Err(reject(
        Some("messages"),
        "Content part type is not accepted.",
    ))
}

fn extract_image_url(part: &Map<String, Value>) -> Option<&str> {
    let reference = part.get("image_url")?;
    match reference {
        Value::String(url) => Some(url.as_str()),
        Value::Object(obj) => obj.get("url").and_then(Value::as_str),
        _ => None,
    }
}

fn validate_inline_image_data_url(url: &str) -> Result<(), ApiError> {
    let Some(rest) = url.strip_prefix("data:image/") else {
        return Err(reject(
            Some("messages"),
            "Image URLs must be inline 'data:image/' URLs.",
        ));
    };
    let Some((header, payload)) = rest.split_once(',') else {
        return Err(reject(
            Some("messages"),
            "Image data URL must include a non-empty payload.",
        ));
    };
    if payload.is_empty()
        || header.is_empty()
        || header
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err(reject(Some("messages"), "Image data URL is malformed."));
    }
    let mut header_parts = header.split(';');
    let subtype = header_parts.next().unwrap_or_default();
    let valid_subtype = !subtype.is_empty()
        && subtype.len() <= 64
        && subtype
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'+'));
    let has_base64 = header_parts.any(|segment| segment.eq_ignore_ascii_case("base64"));
    if !valid_subtype || !has_base64 {
        return Err(reject(
            Some("messages"),
            "Image data URL must be a valid base64 'data:image/' URL.",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn base_chat_body() -> Value {
        json!({
            "model": "deepseek-v4-1-flash-1214",
            "messages": [{"role": "user", "content": "Hello"}],
            "stream": true
        })
    }

    fn assert_rejected(mut body: Value, context: &str) {
        let err = match validate_and_sanitize_chat_completion_request(&mut body) {
            Err(err) => err,
            Ok(()) => panic!("expected 400 rejection for: {context}"),
        };
        assert!(
            matches!(err, ApiError::InvalidCompletionRequest(_)),
            "expected InvalidCompletionRequest for {context}, got {err:?}"
        );
    }

    #[test]
    fn admits_maple_work_responses_and_standard_openai_requests() {
        // Maple Work side_models.rs (image description with thinking off + inline image)
        let mut work_side_model = json!({
            "model": "auto:vision",
            "messages": [
                {"role": "system", "content": "Describe the image."},
                {"role": "user", "content": [
                    {"type": "text", "text": "What is shown?"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA==", "detail": "auto"}}
                ]}
            ],
            "stream": true,
            "stream_options": {"include_usage": true},
            "max_tokens": 2048,
            "temperature": 0.0,
            "reasoning_effort": "none",
            "include_reasoning": false,
            "chat_template_kwargs": {"enable_thinking": false}
        });
        validate_and_sanitize_chat_completion_request(&mut work_side_model).unwrap();

        // Maple Work task turn with prompt_cache_key + tools
        let mut work_task = json!({
            "model": "deepseek-v4-1-flash-1214",
            "messages": [
                {"role": "developer", "content": "You are a coding agent."},
                {"role": "user", "content": "Fix bug"},
                {"role": "assistant", "content": null, "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {"name": "grep", "arguments": "{\"pattern\":\"foo\"}"}
                }]},
                {"role": "tool", "tool_call_id": "call_1", "content": "ok"}
            ],
            "stream": true,
            "stream_options": {"include_usage": true},
            "prompt_cache_key": "task-uuid-1234567890",
            "max_completion_tokens": 16384,
            "tools": [{
                "type": "function",
                "function": {
                    "name": "grep",
                    "parameters": {
                        "type": "object",
                        "properties": {
                            "pattern": {"type": "string"}
                        }
                    }
                }
            }],
            "tool_choice": "auto"
        });
        validate_and_sanitize_chat_completion_request(&mut work_task).unwrap();
        validate_model_output_token_limits(&work_task, "deepseek-v4-1-flash-1214").unwrap();

        // Maple Chat /v1/responses translated chat request
        let mut responses_translated = json!({
            "model": "glm-5-3",
            "messages": [{"role": "user", "content": [{"type": "text", "text": "Hi"}]}],
            "max_tokens": null,
            "stream": true,
            "stream_options": {"include_usage": true},
            "repetition_detection": {
                "max_pattern_size": 64,
                "min_pattern_size": 4,
                "min_count": 16
            },
            "temperature": 1.0,
            "top_p": 0.95,
            "reasoning_effort": "high",
            "include_reasoning": true,
            "chat_template_kwargs": {
                "enable_thinking": true,
                "clear_thinking": true
            }
        });
        validate_and_sanitize_chat_completion_request(&mut responses_translated).unwrap();

        // Standard OpenAI SDK / Proxy request with response_format json_schema, logit_bias, stop, n, top_logprobs
        let mut openai_sdk = json!({
            "model": "gpt-oss-120b",
            "messages": [{"role": "user", "content": "Return JSON"}],
            "stream": false,
            "n": 4,
            "max_tokens": 4096,
            "stop": ["END", "STOP"],
            "logprobs": true,
            "top_logprobs": 5,
            "logit_bias": {"0": -100, "42": 1.5, "12345": 100.0},
            "seed": 7,
            "response_format": {
                "type": "json_schema",
                "json_schema": {
                    "name": "record",
                    "strict": true,
                    "schema": {
                        "type": "object",
                        "properties": {
                            "slug": {"type": "string", "pattern": "^[a-z]{1,8}(-[0-9]+)?$"},
                            "pattern": {"type": "string"}
                        },
                        "patternProperties": {
                            "^x-[a-z]+$": {"type": "string"}
                        }
                    }
                }
            }
        });
        validate_and_sanitize_chat_completion_request(&mut openai_sdk).unwrap();
    }

    #[test]
    fn refuses_every_blocked_top_level_field_even_when_null() {
        for &field in REFUSED_TOP_LEVEL_FIELDS {
            for val in [json!(true), json!(1), json!({}), json!([]), Value::Null] {
                let mut body = base_chat_body();
                body[field] = val;
                assert_rejected(body, field);
            }
        }
    }

    #[test]
    fn strips_request_id_session_id_and_all_content_part_uuids() {
        let mut body = json!({
            "model": "deepseek-v4-1-flash-1214",
            "request_id": "caller-req-id",
            "session_id": "caller-sess-id",
            "messages": [{
                "role": "user",
                "content": [
                    {"type": "text", "text": "hello", "uuid": "non-media-uuid"},
                    {"type": "tool_reference", "name": "lookup", "uuid": "tool-ref-uuid"},
                    {"type": "image_url", "uuid": "media-uuid", "image_url": {"url": "data:image/png;base64,AA=="}},
                    {"image_url": "data:image/jpeg;base64,AA==", "uuid": "shorthand-uuid"}
                ]
            }]
        });
        validate_and_sanitize_chat_completion_request(&mut body).unwrap();
        assert!(body.get("request_id").is_none());
        assert!(body.get("session_id").is_none());
        let parts = body["messages"][0]["content"].as_array().unwrap();
        for (idx, part) in parts.iter().enumerate() {
            assert!(part.get("uuid").is_none(), "part {idx} retained uuid");
        }
    }

    #[test]
    fn enforces_strict_json_boolean_stream_closing_c2() {
        for valid in [None, Some(json!(true)), Some(json!(false))] {
            let mut body = json!({"model": "deepseek-v4-1-flash-1214", "messages": []});
            if let Some(v) = valid {
                body["stream"] = v;
            }
            validate_and_sanitize_chat_completion_request(&mut body).unwrap();
        }
        for invalid in [
            json!("true"),
            json!("false"),
            json!("yes"),
            json!("on"),
            json!("1"),
            json!(1),
            json!(0),
            Value::Null,
            json!([]),
            json!({}),
        ] {
            let body = json!({
                "model": "deepseek-v4-1-flash-1214",
                "messages": [],
                "stream": invalid
            });
            assert_rejected(body, "non-boolean stream");
        }
    }

    #[test]
    fn bounds_logit_bias_closing_c1() {
        // 512 entries accepted.
        let mut ok_map = Map::new();
        for i in 0..MAX_LOGIT_BIAS_ENTRIES {
            ok_map.insert(i.to_string(), json!(1.0));
        }
        let mut body = base_chat_body();
        body["logit_bias"] = Value::Object(ok_map.clone());
        validate_and_sanitize_chat_completion_request(&mut body).unwrap();

        // 513 entries rejected.
        ok_map.insert(MAX_LOGIT_BIAS_ENTRIES.to_string(), json!(1.0));
        let mut too_many = base_chat_body();
        too_many["logit_bias"] = Value::Object(ok_map);
        assert_rejected(too_many, "logit_bias > 512");

        // i32::MAX token ID accepted; i32::MAX + 1 rejected (torch.int32 bound).
        let mut max_i32_bias = base_chat_body();
        max_i32_bias["logit_bias"] = json!({"2147483647": 1.0});
        validate_and_sanitize_chat_completion_request(&mut max_i32_bias).unwrap();

        // Out of range, non-numeric values, non-numeric / malformed / > i32::MAX keys rejected.
        for bad_bias in [
            json!({"1": 100.1}),
            json!({"1": -100.1}),
            json!({"1": "NaN"}),
            json!({"1": "Infinity"}),
            json!({"1": "5"}),
            json!({"1": true}),
            json!({"1": null}),
            json!({"abc": 1.0}),
            json!({"-1": 1.0}),
            json!({"": 1.0}),
            json!({"01": 1.0}),
            json!({"1.0": 1.0}),
            json!({" 1": 1.0}),
            json!({"2147483648": 1.0}),
            json!({"4294967295": 1.0}),
            json!({"99999999999999999999": 1.0}),
            json!([1, 2]),
            json!("bias"),
        ] {
            let mut b = base_chat_body();
            b["logit_bias"] = bad_bias;
            assert_rejected(b, "malformed logit_bias");
        }
    }

    #[test]
    fn bounds_choices_output_tokens_logprobs_stop_cache_key_and_repetition() {
        // n bounds: 1..=8
        for ok_n in [1, 8] {
            let mut b = base_chat_body();
            b["n"] = json!(ok_n);
            validate_and_sanitize_chat_completion_request(&mut b).unwrap();
        }
        for bad_n in [
            json!(0),
            json!(-1),
            json!(9),
            json!(1.5),
            json!(1.0),
            json!("1"),
            json!(true),
        ] {
            let mut b = base_chat_body();
            b["n"] = bad_n;
            assert_rejected(b, "bad n");
        }

        // max_tokens / max_completion_tokens bounds
        for field in ["max_tokens", "max_completion_tokens"] {
            let mut ok = base_chat_body();
            ok[field] = json!(MAX_CHAT_COMPLETION_OUTPUT_TOKENS);
            validate_and_sanitize_chat_completion_request(&mut ok).unwrap();
            validate_model_output_token_limits(&ok, "deepseek-v4-1-flash-1214").unwrap();
            // Uncataloged model has 64_000 default ceiling.
            assert!(validate_model_output_token_limits(&ok, "unknown-model").is_err());

            for bad in [
                json!(0),
                json!(-5),
                json!(MAX_CHAT_COMPLETION_OUTPUT_TOKENS + 1),
                json!(1_048_576),
                json!(128.5),
                json!("128"),
            ] {
                let mut b = base_chat_body();
                b[field] = bad;
                assert_rejected(b, field);
            }
        }

        // top_logprobs bounds: 0..=20
        for ok in [0, 20] {
            let mut b = base_chat_body();
            b["top_logprobs"] = json!(ok);
            validate_and_sanitize_chat_completion_request(&mut b).unwrap();
        }
        for bad in [json!(-1), json!(21), json!(1.5), json!("5")] {
            let mut b = base_chat_body();
            b["top_logprobs"] = bad;
            assert_rejected(b, "bad top_logprobs");
        }

        // stop bounds: string <= 256B or array <= 4 strings <= 256B
        let mut ok_stop = base_chat_body();
        ok_stop["stop"] = json!(["a".repeat(256), "b", "c", "d"]);
        validate_and_sanitize_chat_completion_request(&mut ok_stop).unwrap();
        for bad_stop in [
            json!("a".repeat(257)),
            json!(["a", "b", "c", "d", "e"]),
            json!(["a".repeat(257)]),
            json!([1]),
            json!(123),
        ] {
            let mut b = base_chat_body();
            b["stop"] = bad_stop;
            assert_rejected(b, "bad stop");
        }

        // prompt_cache_key bounds: <= 256B
        let mut ok_key = base_chat_body();
        ok_key["prompt_cache_key"] = json!("k".repeat(256));
        validate_and_sanitize_chat_completion_request(&mut ok_key).unwrap();
        for bad_key in [json!("k".repeat(257)), json!(123), json!(true)] {
            let mut b = base_chat_body();
            b["prompt_cache_key"] = bad_key;
            assert_rejected(b, "bad prompt_cache_key");
        }

        // include_reasoning strict bool
        for bad in [json!("false"), json!(0), json!(1)] {
            let mut b = base_chat_body();
            b["include_reasoning"] = bad;
            assert_rejected(b, "bad include_reasoning");
        }

        // repetition_detection bounds
        for ok_rep in [
            json!({"max_pattern_size": 64, "min_pattern_size": 4, "min_count": 16}),
            json!({"max_pattern_size": 0, "min_pattern_size": 0, "min_count": 0}),
            json!({"max_pattern_size": 0}),
            json!({"max_pattern_size": 32, "min_count": 2}),
            json!({"max_pattern_size": 64, "min_pattern_size": 64, "min_count": 64}),
        ] {
            let mut b = base_chat_body();
            b["repetition_detection"] = ok_rep;
            validate_and_sanitize_chat_completion_request(&mut b).unwrap();
        }
        for bad_rep in [
            json!({"max_pattern_size": 65, "min_count": 2}),
            json!({"max_pattern_size": 10, "min_pattern_size": 11, "min_count": 2}),
            json!({"min_pattern_size": 4, "min_count": 2}),
            json!({"max_pattern_size": 16}),
            json!({"max_pattern_size": 16, "min_count": 0}),
            json!({"max_pattern_size": 16, "min_count": null}),
            json!({"max_pattern_size": null, "min_count": 2}),
            json!({"max_pattern_size": 16, "min_pattern_size": null, "min_count": 2}),
            json!({"max_pattern_size": 0, "min_pattern_size": null}),
            json!({"max_pattern_size": 16, "min_count": 1}),
            json!({"max_pattern_size": 16, "min_count": 65}),
            json!({"max_pattern_size": -1, "min_count": 2}),
            json!({"max_pattern_size": 16, "min_count": 2, "unknown_key": 1}),
            json!("invalid"),
        ] {
            let mut b = base_chat_body();
            b["repetition_detection"] = bad_rep;
            assert_rejected(b, "bad repetition_detection");
        }
    }

    #[test]
    fn allowlists_chat_template_kwargs_and_blocks_case_or_type_bypasses() {
        let mut ok = base_chat_body();
        ok["chat_template_kwargs"] = json!({
            "enable_thinking": false,
            "clear_thinking": true,
            "preserve_thinking": true,
            "thinking": false
        });
        validate_and_sanitize_chat_completion_request(&mut ok).unwrap();

        for bad in [
            json!({"chat_template": "{{ 7*7 }}"}),
            json!({"tokenize": false}),
            json!({"reasoning_effort": "none"}),
            json!({"drop_thinking": true}),
            json!({"truncation": true}),
            json!({"max_length": 100}),
            json!({"tools": []}),
            json!({"Enable_Thinking": false}),
            json!({"THINKING": false}),
            json!({"enable_thinking": 0}),
            json!({"enable_thinking": "false"}),
            json!({"enable_thinking": null}),
            json!({"thinking": []}),
            json!({"unknown_flag": true}),
            json!(["enable_thinking"]),
        ] {
            let mut b = base_chat_body();
            b["chat_template_kwargs"] = bad;
            assert_rejected(b, "bad chat_template_kwargs");
        }
    }

    #[test]
    fn bounds_response_format_schemas_and_regex_patterns() {
        for ok_rf in [
            json!({"type": "text"}),
            json!({"type": "json_object"}),
            json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "ok",
                    "schema": {"type": "string", "pattern": format!("{}{}{}", "(".repeat(64), "a", ")".repeat(64))}
                }
            }),
        ] {
            let mut b = base_chat_body();
            b["response_format"] = ok_rf;
            validate_and_sanitize_chat_completion_request(&mut b).unwrap();
        }

        // structural_tag & unknown types rejected
        for bad_rf in [
            json!({"type": "structural_tag", "structures": []}),
            json!({"type": "grammar", "grammar": "root ::= \"a\""}),
            json!({"type": "text", "structural_tag": {}}),
            json!({"type": "json_schema", "json_schema": "not-an-object"}),
            json!({"type": "json_schema", "json_schema": {"name": "x", "schema": "not-an-object"}}),
            // > 1024 B pattern
            json!({"type": "json_schema", "json_schema": {"name": "x", "schema": {"type": "string", "pattern": "a".repeat(1025)}}}),
            // control char in pattern
            json!({"type": "json_schema", "json_schema": {"name": "x", "schema": {"type": "string", "pattern": "abc\x00def"}}}),
            json!({"type": "json_schema", "json_schema": {"name": "x", "schema": {"type": "string", "pattern": "abc\x07def"}}}),
            // > 64 group nesting in pattern
            json!({"type": "json_schema", "json_schema": {"name": "x", "schema": {"type": "string", "pattern": format!("{}{}{}", "(".repeat(65), "a", ")".repeat(65))}}}),
            // > 64 group nesting in patternProperties key
            json!({"type": "json_schema", "json_schema": {"name": "x", "schema": {"type": "object", "patternProperties": {format!("{}{}{}", "(".repeat(65), "a", ")".repeat(65)): {"type": "string"}}}}}),
            // > 256 KiB schema
            json!({"type": "json_schema", "json_schema": {"name": "big", "schema": {"type": "string", "description": "x".repeat(257 * 1024)}}}),
        ] {
            let mut b = base_chat_body();
            b["response_format"] = bad_rf;
            assert_rejected(b, "bad response_format");
        }

        // Deeply nested JSON schema (> 64 levels) rejected, exactly 64 accepted.
        let mut depth_64 = json!("leaf");
        for _ in 0..64 {
            depth_64 = json!({"a": depth_64});
        }
        let mut ok_depth = base_chat_body();
        ok_depth["response_format"] = json!({"type": "json_schema", "json_schema": {"name": "d64", "schema": depth_64.clone()}});
        validate_and_sanitize_chat_completion_request(&mut ok_depth).unwrap();

        let depth_65 = json!({"a": depth_64});
        let mut bad_depth = base_chat_body();
        bad_depth["response_format"] =
            json!({"type": "json_schema", "json_schema": {"name": "d65", "schema": depth_65}});
        assert_rejected(bad_depth, "schema nesting > 64");

        // ReDoS pattern inside tool schema also rejected.
        let mut bad_tool = base_chat_body();
        bad_tool["tools"] = json!([{
            "type": "function",
            "function": {
                "name": "f",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "x": {"type": "string", "pattern": format!("{}{}{}", "(".repeat(65), "a", ")".repeat(65))}
                    }
                }
            }
        }]);
        assert_rejected(bad_tool, "nested tool pattern > 64");

        // Oversized (> 256 KiB) or deeply nested (> 64) tool parameters schema rejected.
        let mut big_tool_params = base_chat_body();
        big_tool_params["tools"] = json!([{
            "type": "function",
            "function": {
                "name": "big",
                "parameters": {"type": "object", "description": "x".repeat(257 * 1024)}
            }
        }]);
        assert_rejected(big_tool_params, "tool parameters > 256 KiB");

        let mut deep_tool_params = base_chat_body();
        deep_tool_params["tools"] = json!([{
            "type": "function",
            "function": {
                "name": "deep",
                "parameters": depth_65.clone()
            }
        }]);
        assert_rejected(deep_tool_params, "tool parameters nesting > 64");

        // Multi-tool combined size > 256 KiB allowed under `auto` (within 1 MiB)
        // for Maple Work compatibility, but rejected under `tool_choice: "required"`
        // or named tool_choice where vLLM compiles combined tool schemas into xgrammar.
        let medium_tools = json!([
            {"type": "function", "function": {"name": "t1", "parameters": {"type": "object", "description": "a".repeat(150 * 1024)}}},
            {"type": "function", "function": {"name": "t2", "parameters": {"type": "object", "description": "b".repeat(150 * 1024)}}}
        ]);
        let mut ok_auto_tools = base_chat_body();
        ok_auto_tools["tools"] = medium_tools.clone();
        ok_auto_tools["tool_choice"] = json!("auto");
        validate_and_sanitize_chat_completion_request(&mut ok_auto_tools).unwrap();

        for forced_choice in [
            json!("required"),
            json!({"type": "function", "function": {"name": "t1"}}),
        ] {
            let mut bad_forced = base_chat_body();
            bad_forced["tools"] = medium_tools.clone();
            bad_forced["tool_choice"] = forced_choice;
            assert_rejected(bad_forced, "forced tool_choice combined tools > 256 KiB");
        }
    }

    #[test]
    fn rejects_non_string_message_reasoning_and_reasoning_content_prompt_embeds_bypass() {
        let mut ok = json!({
            "model": "deepseek-v4-1-flash-1214",
            "messages": [
                {"role": "assistant", "content": "ok", "reasoning": "plain thinking text"},
                {"role": "assistant", "content": "ok", "reasoning": null, "reasoning_content": "legacy text"}
            ]
        });
        validate_and_sanitize_chat_completion_request(&mut ok).unwrap();

        for field in ["reasoning", "reasoning_content"] {
            for bad_val in [
                json!({"type": "prompt_embeds", "data": "AAAA"}),
                json!([{"type": "image_url", "image_url": {"url": "http://127.0.0.1:18001/metrics"}}]),
                json!(42),
                json!(true),
            ] {
                let mut msg = json!({"role": "assistant", "content": "hi"});
                msg[field] = bad_val;
                let body = json!({
                    "model": "deepseek-v4-1-flash-1214",
                    "messages": [msg]
                });
                assert_rejected(body, field);
            }
        }
    }

    #[test]
    fn pattern_group_nesting_matches_tinfoil_policy() {
        let deep = |n: usize| format!("{}{}{}", "(".repeat(n), "a", ")".repeat(n));
        // Escaped brackets and character classes do not count toward nesting.
        for ok in [
            deep(64),
            format!("{}{}", r"\(\[\{".repeat(20), "a"),
            format!("{}{}", r"[(\[{]\w+ ".repeat(20), "a"),
            format!(r"[\]{}", deep(65)), // unclosed class hides opens
            format!("{}{}", ")".repeat(40), deep(64)),
        ] {
            if let Err(err) = bound_regex_pattern(&ok, None) {
                panic!("expected ok: {ok}, got {err:?}");
            }
        }
        for bad in [
            deep(65),
            format!("{}{}{}", "(?:".repeat(65), "a", ")".repeat(65)),
            format!("[]{}", deep(65)),
            format!("[(]{}", deep(65)),
            format!(r"\\{}", deep(65)),
            format!(r"[\\]{}", deep(65)),
            format!("{}a", "([a])?(".repeat(65)),
        ] {
            assert!(
                bound_regex_pattern(&bad, None).is_err(),
                "expected rejection: {bad}"
            );
        }
    }

    #[test]
    fn enforces_content_part_allowlist_inline_images_and_media_cap() {
        // All allowed text types + bare string + inline image_url / input_image / shorthand.
        let mut ok = json!({
            "model": "deepseek-v4-1-flash-1214",
            "messages": [{
                "role": "user",
                "content": [
                    "bare text",
                    {"type": "text", "text": "a"},
                    {"type": "input_text", "text": "b"},
                    {"type": "output_text", "text": "c"},
                    {"type": "reasoning_text", "text": "d"},
                    {"type": "refusal", "refusal": "e"},
                    {"type": "summary_text", "text": "f"},
                    {"type": "thinking", "thinking": "g"},
                    {"type": "tool_reference", "name": "h"},
                    {"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}},
                    {"type": "input_image", "image_url": "data:image/webp;base64,AA=="},
                    {"image_url": {"url": "data:image/jpeg;base64,AA=="}},
                    {"image_url": "data:image/gif;base64,AA=="}
                ]
            }]
        });
        validate_and_sanitize_chat_completion_request(&mut ok).unwrap();

        // 64 inline images accepted; 65 rejected.
        let mut images_64: Vec<Value> = (0..64)
            .map(|_| json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}))
            .collect();
        let mut body_64 = json!({"model": "deepseek-v4-1-flash-1214", "messages": [{"role": "user", "content": images_64.clone()}]});
        validate_and_sanitize_chat_completion_request(&mut body_64).unwrap();

        images_64
            .push(json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,AA=="}}));
        let body_65 = json!({"model": "deepseek-v4-1-flash-1214", "messages": [{"role": "user", "content": images_64}]});
        assert_rejected(body_65, "65 media items");

        // All SSRF / remote / file / audio / video / embeds / pil / malformed parts rejected.
        for bad_part in [
            json!({"type": "image_url", "image_url": {"url": "http://127.0.0.1:18001/metrics"}}),
            json!({"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}),
            json!({"type": "image_url", "image_url": {"url": "file:///etc/passwd"}}),
            json!({"type": "image_url", "image_url": "https://example.com/a.png"}),
            json!({"type": "image_url", "image_url": {"url": "data:text/plain;base64,AA=="}}),
            json!({"type": "image_url", "image_url": {"url": "data:image/png;base64,"}}),
            json!({"type": "image_url", "image_url": {"url": "data:image/png,raw"}}),
            json!({"type": "input_image", "file_id": "file-123"}),
            json!({"image_url": "http://127.0.0.1:18001/metrics"}),
            json!({"image_url": {"url": "https://example.com/a.png"}}),
            json!({"image_url": "data:image/png;base64,AA==", "extra": 1}),
            json!({"type": "text", "text": "hi", "image_url": "http://127.0.0.1:18001/metrics"}),
            json!({"type": "audio_url", "audio_url": {"url": "data:audio/wav;base64,AA=="}}),
            json!({"type": "input_audio", "input_audio": {"data": "AA==", "format": "wav"}}),
            json!({"type": "video_url", "video_url": {"url": "data:video/mp4;base64,AA=="}}),
            json!({"type": "image_pil", "image_pil": "http://127.0.0.1:18001/version"}),
            json!({"type": "image_embeds", "image_embeds": "AAAA"}),
            json!({"type": "audio_embeds", "audio_embeds": "AAAA"}),
            json!({"type": "video_embeds", "video_embeds": "AAAA"}),
            json!({"type": "text", "text": "hi", "custom_embeds": "AAAA"}),
            json!({"audio_url": "data:audio/wav;base64,AA=="}),
            json!({"video_url": "data:video/mp4;base64,AA=="}),
            json!({"image_embeds": "AAAA"}),
            json!({"text": "missing type"}),
            json!(7),
            Value::Null,
        ] {
            let body = json!({
                "model": "deepseek-v4-1-flash-1214",
                "messages": [{"role": "user", "content": [bad_part]}]
            });
            assert_rejected(body, "forbidden or malformed content part");
        }
    }

    #[test]
    fn unicode_escaped_refused_fields_and_mandatory_reasoning_interaction() {
        // Unicode-escaped refused field names deserialize to canonical keys and are refused.
        let escaped: Value = serde_json::from_str(
            r#"{"model":"deepseek-v4-1-flash-1214","messages":[],"kv_transfer_\u0070arams":{"prompt_token_ids":[1,2]}}"#,
        )
        .unwrap();
        assert_rejected(escaped, "unicode-escaped kv_transfer_params");

        // Valid boolean chat_template_kwargs passes request_policy, and mandatory-reasoning
        // stripping in model_request_policy still drops enable_thinking=false for GLM/Kimi
        // while preserving it for optional-reasoning DeepSeek (Work side_models.rs).
        let mut glm_body = json!({
            "model": "glm-5-3",
            "messages": [{"role": "user", "content": "hi"}],
            "chat_template_kwargs": {"enable_thinking": false, "clear_thinking": true}
        });
        validate_and_sanitize_chat_completion_request(&mut glm_body).unwrap();
        crate::web::model_request_policy::apply_model_request_policy(
            glm_body.as_object_mut().unwrap(),
            "glm-5-3",
            crate::web::model_request_policy::EffectiveReasoningEffort::Unchanged,
        );
        assert_eq!(
            glm_body["chat_template_kwargs"],
            json!({"clear_thinking": true})
        );

        let mut deepseek_body = json!({
            "model": "deepseek-v4-1-flash-1214",
            "messages": [{"role": "user", "content": "hi"}],
            "chat_template_kwargs": {"enable_thinking": false}
        });
        validate_and_sanitize_chat_completion_request(&mut deepseek_body).unwrap();
        crate::web::model_request_policy::apply_model_request_policy(
            deepseek_body.as_object_mut().unwrap(),
            "deepseek-v4-1-flash-1214",
            crate::web::model_request_policy::EffectiveReasoningEffort::Unchanged,
        );
        assert_eq!(
            deepseek_body["chat_template_kwargs"],
            json!({"enable_thinking": false})
        );
    }

    #[test]
    fn catalog_published_max_completion_tokens_matches_admission_for_every_model_and_alias() {
        use crate::model_config::{
            model_catalog_response, openai_models_response, ModelAliasTargets, ModelPlan,
        };

        for catalog in [
            model_catalog_response(ModelPlan::Free),
            model_catalog_response(ModelPlan::Paid),
            openai_models_response(),
        ] {
            for entry in catalog["data"].as_array().expect("catalog data") {
                let model = entry["id"].as_str().expect("model id");
                let Some(advertised) = entry.get("max_completion_tokens").and_then(Value::as_u64)
                else {
                    // Non-chat audio/embedding entries in `/v1/models` have no completion cap.
                    continue;
                };
                assert!(advertised > 0 && advertised <= MAX_CHAT_COMPLETION_OUTPUT_TOKENS as u64);

                let mut ok_body = json!({
                    "model": model,
                    "max_completion_tokens": advertised,
                    "messages": [{"role": "user", "content": "hi"}]
                });
                validate_and_sanitize_chat_completion_request(&mut ok_body).unwrap();
                validate_model_output_token_limits(&ok_body, model).unwrap();

                let mut over_body = json!({
                    "model": model,
                    "max_completion_tokens": advertised + 1,
                    "messages": [{"role": "user", "content": "hi"}]
                });
                let over_result = validate_and_sanitize_chat_completion_request(&mut over_body)
                    .and_then(|()| validate_model_output_token_limits(&over_body, model));
                assert!(
                    over_result.is_err(),
                    "{model} must reject advertised + 1 ({})",
                    advertised + 1
                );
            }

            if let Some(aliases) = catalog.get("aliases").and_then(Value::as_array) {
                let targets = ModelAliasTargets::for_plan(ModelPlan::Paid);
                for alias in aliases {
                    let alias_id = alias["id"].as_str().expect("alias id");
                    let resolved = targets.resolve(alias_id);
                    let advertised = alias["max_completion_tokens"]
                        .as_u64()
                        .expect("alias max_completion_tokens");
                    assert_eq!(advertised, model_output_token_limit(resolved), "{alias_id}");
                    let mut ok_body = json!({
                        "model": alias_id,
                        "max_tokens": advertised,
                        "messages": [{"role": "user", "content": "hi"}]
                    });
                    validate_and_sanitize_chat_completion_request(&mut ok_body).unwrap();
                    validate_model_output_token_limits(&ok_body, resolved).unwrap();
                }
            }
        }
    }

    #[test]
    fn effective_output_token_cap_bounds_omitted_null_and_oversized_limits_safely() {
        // Omitted limit on 1M model with normal prompt injects hard cap (131,072).
        let mut work_body = json!({
            "model": "deepseek-v4-1-flash-1214",
            "messages": [{"role": "user", "content": "hello"}]
        })
        .as_object()
        .unwrap()
        .clone();
        apply_effective_output_token_cap(&mut work_body, "deepseek-v4-1-flash-1214", 500);
        assert_eq!(work_body["max_tokens"], json!(131_072));

        // Explicit `null` max_tokens / max_completion_tokens are stripped and replaced with cap.
        let mut null_body = json!({
            "model": "deepseek-v4-1-flash-1214",
            "max_tokens": null,
            "max_completion_tokens": null,
            "messages": [{"role": "user", "content": "hello"}]
        })
        .as_object()
        .unwrap()
        .clone();
        apply_effective_output_token_cap(&mut null_body, "deepseek-v4-1-flash-1214", 500);
        assert_eq!(null_body["max_tokens"], json!(131_072));
        assert!(null_body.get("max_completion_tokens").is_none());

        // Explicit valid limit is preserved untouched.
        let mut explicit_body = json!({
            "model": "deepseek-v4-1-flash-1214",
            "max_tokens": 4096,
            "messages": [{"role": "user", "content": "hello"}]
        })
        .as_object()
        .unwrap()
        .clone();
        apply_effective_output_token_cap(&mut explicit_body, "deepseek-v4-1-flash-1214", 500);
        assert_eq!(explicit_body["max_tokens"], json!(4096));

        // Explicit oversized limit (e.g. internal/Responses path) is clamped to hard cap.
        let mut oversized_body = json!({
            "model": "deepseek-v4-1-flash-1214",
            "max_tokens": 500_000,
            "messages": [{"role": "user", "content": "hello"}]
        })
        .as_object()
        .unwrap()
        .clone();
        apply_effective_output_token_cap(&mut oversized_body, "deepseek-v4-1-flash-1214", 500);
        assert_eq!(oversized_body["max_tokens"], json!(131_072));

        // Exact upper threshold (733,184 on 1M model: conservative 917,504 ->
        // safe_remaining = 131,072 == hard_cap) still injects full hard cap.
        let mut threshold_prompt = json!({
            "model": "deepseek-v4-1-flash-1214",
            "messages": [{"role": "user", "content": "long"}]
        })
        .as_object()
        .unwrap()
        .clone();
        apply_effective_output_token_cap(
            &mut threshold_prompt,
            "deepseek-v4-1-flash-1214",
            733_184,
        );
        assert_eq!(threshold_prompt["max_tokens"], json!(131_072));

        // Large-context prompts where safe_remaining < hard_cap (including the
        // 838,041 / 838,042 boundary where conservative_prompt == 1,048,575 / 1,048,576)
        // omit max_tokens rather than collapsing to a tiny limit like max_tokens: 1.
        for large_prompt_tokens in [733_185, 800_000, 838_041, 838_042, 950_000] {
            let mut large_prompt = json!({
                "model": "deepseek-v4-1-flash-1214",
                "messages": [{"role": "user", "content": "long"}]
            })
            .as_object()
            .unwrap()
            .clone();
            apply_effective_output_token_cap(
                &mut large_prompt,
                "deepseek-v4-1-flash-1214",
                large_prompt_tokens,
            );
            assert!(
                large_prompt.get("max_tokens").is_none(),
                "prompt {large_prompt_tokens} should omit max_tokens rather than truncating below hard_cap"
            );
            assert!(large_prompt.get("max_completion_tokens").is_none());
        }
    }
}
