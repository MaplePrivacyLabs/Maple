//! Bounded, stateless side requests shared by Work's desktop and phone hosts.
//! Each caller supplies an account-bound registry and its task-specific instructions.
use crate::provider::{CatalogEntry, maple_model};
use futures_util::FutureExt;
use pi_ai::{Context, Message, StopReason, StreamOptions, ThinkingLevel, UserMessage};
use pi_coding_agent::ModelRegistry;
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
use tokio_util::sync::CancellationToken;

/// Titles and summaries ask the unlisted Utility tier, so the backend picks a
/// fast, non-thinking model for the account's plan and moves to the tier's
/// fallback when that model is unavailable.
pub const UTILITY_SIDE_MODEL: &str = "auto:utility";
/// The unlisted Vision tier that describes images for a model without vision,
/// letting the backend switch or fail over vision models without a client release.
pub const IMAGE_DESCRIPTION_MODEL: &str = "auto:vision";
pub const IMAGE_DESCRIPTION_TIMEOUT: Duration = Duration::from_secs(60);
pub const IMAGE_DESCRIPTION_TEMPERATURE: f64 = 0.0;
pub const IMAGE_DESCRIPTION_MAX_TOKENS: u64 = 2_048;
/// The longest task context a description request takes.
pub const IMAGE_DESCRIPTION_CONTEXT_MAX_CHARS: usize = 12_000;
/// One bounded question to a side model.
pub struct SideRequest<'a> {
    pub model: &'a str,
    pub system_prompt: &'a str,
    pub text: String,
    /// An image the question is about.
    pub image: Option<(String, String)>,
    pub temperature: f64,
    pub max_tokens: u64,
    pub timeout: Duration,
}

/// The side model's answer, or why there is none. A timeout cancels the
/// request and waits for it to end, so nothing it started outlives it.
pub async fn ask_side_model(
    models: &ModelRegistry,
    request: SideRequest<'_>,
    cancel: CancellationToken,
) -> Result<String, String> {
    let has_image = request.image.is_some();
    // Both unlisted internal tiers prefer non-thinking output. Advertise
    // optional reasoning so Off reaches the backend as an explicit
    // `reasoning_effort: "none"`; the backend moves it to the nearest effort
    // a fallback model accepts (and strips thinking-off template switches if
    // a vision fallback requires reasoning).
    let side_reasoning = matches!(request.model, UTILITY_SIDE_MODEL | IMAGE_DESCRIPTION_MODEL)
        .then_some(ThinkingLevel::Off);
    let model = maple_model(
        request.model,
        Some(&CatalogEntry {
            context_window: None,
            vision: Some(has_image),
            reasoning: side_reasoning.map(|_| Default::default()),
        }),
        None,
    );
    let mut content = vec![pi_ai::Content::text(request.text)];
    if let Some((data, mime_type)) = request.image {
        content.push(pi_ai::Content::image(data, mime_type));
    }
    let context = Context::new(
        request.system_prompt,
        Vec::new(),
        vec![Message::User(UserMessage {
            content,
            timestamp: pi_ai::now_ms(),
        })],
    );
    // Side utility and vision calls are stateless single-turn requests that do
    // not share a KV prefix with the task, so omit `session_id` /
    // `prompt_cache_key` to keep them unpinned across DP ranks.
    let options = StreamOptions {
        reasoning: side_reasoning,
        max_tokens: Some(request.max_tokens),
        temperature: Some(request.temperature),
        cancel: cancel.clone(),
        // A vision model that thinks by default needs it turned off in the
        // request body, as Goose's runtime sent it.
        on_payload: has_image.then(|| {
            Arc::new(|payload| futures_util::future::ready(without_thinking(payload)).boxed())
                as pi_ai::PayloadHook
        }),
        ..StreamOptions::default()
    };
    let answer = models.stream_fn().stream(&model, context, options).result();
    tokio::pin!(answer);
    let message = tokio::select! {
        message = &mut answer => message,
        () = tokio::time::sleep(request.timeout) => {
            cancel.cancel();
            let _ = answer.await;
            return Err("timed out".to_string());
        }
    };
    match message.stop_reason {
        StopReason::Error | StopReason::Aborted => Err(message
            .error_message
            .unwrap_or_else(|| "the request failed".to_string())),
        _ => Ok(message.text()),
    }
}

/// The request body with thinking turned off for OpenAI-compatible
/// endpoints that take it there.
fn without_thinking(mut payload: Value) -> Value {
    if let Some(body) = payload.as_object_mut() {
        body.insert("include_reasoning".to_string(), json!(false));
        body.insert(
            "chat_template_kwargs".to_string(),
            json!({ "enable_thinking": false }),
        );
    }
    payload
}

/// A description of an image for a model without vision, focused by the
/// task context the model gave. The image is base64 `data` of `mime_type`.
pub async fn describe_image(
    models: &ModelRegistry,
    system_prompt: &str,
    source: &str,
    task_context: &str,
    image: (String, String),
    cancel: CancellationToken,
) -> Result<String, String> {
    let task_context: String = task_context
        .chars()
        .take(IMAGE_DESCRIPTION_CONTEXT_MAX_CHARS)
        .collect();
    let source = serde_json::to_string(source).unwrap_or_else(|_| "\"image\"".to_string());
    let description = ask_side_model(
        models,
        SideRequest {
            model: IMAGE_DESCRIPTION_MODEL,
            system_prompt,
            text: format!(
                "Describe the attached image in detail for another agent. Use the supplied task context to prioritize relevant details.\n\nImage source: {source}\n\nTask context:\n{task_context}"
            ),
            image: Some(image),
            temperature: IMAGE_DESCRIPTION_TEMPERATURE,
            max_tokens: IMAGE_DESCRIPTION_MAX_TOKENS,
            timeout: IMAGE_DESCRIPTION_TIMEOUT,
        },
        cancel,
    )
    .await?;
    let description = description.trim();
    if description.is_empty() {
        return Err(format!(
            "{IMAGE_DESCRIPTION_MODEL} returned an empty description"
        ));
    }
    Ok(description.to_string())
}
