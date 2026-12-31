//! The account's model catalog: the models a task may pick, their context
//! windows and vision, and the voice endpoints.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::config::{account_store, load_agent_config_inner, save_agent_config_inner, unix_ms};
use super::provider::{CatalogEntry, catalog_entry};
use super::types::{
    TRANSCRIPTION_MODEL, TTS_MODEL, audio_error_message, selectable_agent_model_id,
    speech_audio_from_body,
};
use super::{
    AgentPathLayout, AgentRuntimeHandle, AudioCapabilities, DEFAULT_AGENT_MODEL,
    PREVIOUS_BUILT_IN_AGENT_MODELS, ThinkingLevel,
};
use crate::maple_api::MapleApiSession;

/// A cached catalog answers for this long without a network round trip.
/// The ACP process is short-lived, so the cache lives on disk next to the
/// account config and survives restarts.
const MODEL_CATALOG_TTL_MS: u128 = 5 * 60 * 1000;

/// Cap live refreshes when a cached copy is available so slow/offline
/// networks fall back promptly instead of stalling model discovery.
const MODEL_CATALOG_FETCH_TIMEOUT: Duration = Duration::from_secs(3);

/// After a failed/timed-out live refresh, serve any cached catalog without
/// immediately retrying on back-to-back calls (e.g. startup `model_catalog`
/// followed by `available_model_ids`).
const MODEL_CATALOG_FAILURE_BACKOFF: Duration = Duration::from_secs(30);

const MODEL_CATALOG_CACHE_KEY: &str = "cache.model_catalog";

/// The model the user last picked in the composer. Kept apart from
/// `agent.defaults`, whose saved model is also written on every runtime
/// start, so a pick is never confused with a fallback.
const MODEL_CHOICE_KEY: &str = "agent.model_choice";

#[derive(Serialize, Deserialize)]
struct CachedModelCatalog {
    fetched_at_ms: u64,
    catalog: maple_sdk::ModelCatalogResponse,
}

/// `model` is `None` once an account is known to have no pick, so the
/// one-time adoption below never runs twice.
#[derive(Serialize, Deserialize)]
struct ModelChoice {
    #[serde(default)]
    model: Option<String>,
}

fn is_fresh(fetched_at_ms: u64) -> bool {
    unix_ms().saturating_sub(u128::from(fetched_at_ms)) < MODEL_CATALOG_TTL_MS
}

fn cache_handle(
    paths: &AgentPathLayout,
    user_id: &str,
) -> Option<(Arc<crate::store::Store>, crate::store::AccountId)> {
    account_store(paths, user_id)
        .ok()
        .and_then(|(_, account)| paths.store().ok().map(|store| (Arc::clone(store), account)))
}

async fn read_cached_catalog(
    cache: &Option<(Arc<crate::store::Store>, crate::store::AccountId)>,
) -> Option<CachedModelCatalog> {
    let (store, account) = cache.clone()?;
    tokio::task::spawn_blocking(move || {
        store
            .account_setting(account, MODEL_CATALOG_CACHE_KEY)
            .ok()
            .flatten()
            // An entry from an older build holds bare ids; refetch.
            .and_then(|value| serde_json::from_value::<CachedModelCatalog>(value).ok())
    })
    .await
    .ok()
    .flatten()
}

async fn fetch_and_cache_catalog(
    cache: Option<(Arc<crate::store::Store>, crate::store::AccountId)>,
    api: &Arc<MapleApiSession>,
    fallback: Option<maple_sdk::ModelCatalogResponse>,
) -> Option<maple_sdk::ModelCatalogResponse> {
    let timeout = fallback.is_some().then_some(MODEL_CATALOG_FETCH_TIMEOUT);
    match api.model_catalog_with_timeout(timeout).await {
        Ok(catalog) => {
            api.clear_catalog_fetch_failed();
            if let Some(cache) = cache {
                write_model_catalog(cache, catalog.clone()).await;
            }
            Some(catalog)
        }
        Err(error) => {
            api.note_catalog_fetch_failed();
            log::warn!("Failed to fetch the Maple Work model catalog: {error}");
            fallback
        }
    }
}

/// The account's catalog: from a fresh cache (or any cached copy right after a
/// failed refresh), or fetched live when missing or stale (falling back to any
/// stale cached copy on error/timeout).
pub(super) async fn cached_catalog(
    paths: &AgentPathLayout,
    user_id: &str,
    api: &Arc<MapleApiSession>,
) -> Option<maple_sdk::ModelCatalogResponse> {
    let cache = cache_handle(paths, user_id);
    let cached = read_cached_catalog(&cache).await;
    if let Some(record) = &cached
        && (is_fresh(record.fetched_at_ms)
            || api.catalog_fetch_recently_failed(MODEL_CATALOG_FAILURE_BACKOFF))
    {
        return Some(record.catalog.clone());
    }
    fetch_and_cache_catalog(cache, api, cached.map(|record| record.catalog)).await
}

/// Read the account's persisted catalog without waiting on the network when
/// any cached copy exists; fetches only when no cache exists yet.
pub(super) async fn cached_catalog_no_wait(
    paths: &AgentPathLayout,
    user_id: &str,
    api: &Arc<MapleApiSession>,
) -> Option<maple_sdk::ModelCatalogResponse> {
    let cache = cache_handle(paths, user_id);
    if let Some(record) = read_cached_catalog(&cache).await {
        return Some(record.catalog);
    }
    fetch_and_cache_catalog(cache, api, None).await
}

async fn write_model_catalog(
    (store, account): (Arc<crate::store::Store>, crate::store::AccountId),
    catalog: maple_sdk::ModelCatalogResponse,
) {
    let record = CachedModelCatalog {
        fetched_at_ms: u64::try_from(unix_ms()).unwrap_or(u64::MAX),
        catalog,
    };
    let Ok(value) = serde_json::to_value(record) else {
        return;
    };
    let written = tokio::task::spawn_blocking(move || {
        store.set_account_setting(account, MODEL_CATALOG_CACHE_KEY, &value, pi_ai::now_ms())
    })
    .await;
    if !matches!(written, Ok(Ok(()))) {
        log::warn!("Failed to write the model catalog cache");
    }
}

/// The catalog's chat models a task may pick, in catalog order. Aliases are
/// left out: the server may retarget one, which would change a task's
/// context window or vision without a switch the task records. A model
/// without `available_in_agent` is offered, since older servers do not
/// send it.
pub(super) fn selectable_catalog_models(catalog: &maple_sdk::ModelCatalogResponse) -> Vec<String> {
    let mut seen = HashSet::new();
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

/// Base model ID when `model_id` is a fast-tier variant (either listed in
/// `catalog.data` with `variant_kind == "fast"` + `variant_of`, or referenced
/// by a base model's `fast_variant.model_id` when the fast entry itself is
/// omitted on non-Max plans).
pub fn catalog_fast_base_id<'a>(
    catalog: &'a maple_sdk::ModelCatalogResponse,
    model_id: &str,
) -> Option<&'a str> {
    if let Some(entry) = catalog.data.iter().find(|entry| entry.id == model_id)
        && entry.variant_kind.as_deref() == Some("fast")
        && let Some(base) = entry
            .variant_of
            .as_deref()
            .filter(|base| !base.trim().is_empty())
    {
        return Some(base);
    }
    catalog
        .data
        .iter()
        .find(|entry| {
            entry
                .fast_variant
                .as_ref()
                .is_some_and(|fast| fast.model_id == model_id)
        })
        .map(|entry| entry.id.as_str())
}

/// Resolves the base model entry and its `fast_variant` metadata for `model_id`
/// (accepting either the base model ID or its fast variant ID).
pub fn catalog_fast_variant<'a>(
    catalog: &'a maple_sdk::ModelCatalogResponse,
    model_id: &str,
) -> Option<(
    &'a maple_sdk::CatalogModel,
    &'a maple_sdk::CatalogFastVariant,
)> {
    let base_id = catalog_fast_base_id(catalog, model_id).unwrap_or(model_id);
    let base = catalog.data.iter().find(|entry| entry.id == base_id)?;
    let variant = base
        .fast_variant
        .as_ref()
        .filter(|fast| !fast.model_id.trim().is_empty())?;
    Some((base, variant))
}

/// True when `model_id` is listed in `catalog.data` as a fast variant whose
/// base model is also listed in `catalog.data`.
pub fn catalog_is_fast_variant_entry(
    catalog: &maple_sdk::ModelCatalogResponse,
    model_id: &str,
) -> bool {
    let Some(entry) = catalog.data.iter().find(|entry| entry.id == model_id) else {
        return false;
    };
    if entry.variant_kind.as_deref() != Some("fast") {
        return false;
    }
    entry
        .variant_of
        .as_deref()
        .is_some_and(|base| catalog.data.iter().any(|candidate| candidate.id == base))
}

/// True when `left` and `right` are the base and fast-tier models of the same
/// catalog model pair.
pub fn catalog_is_fast_pair(
    catalog: &maple_sdk::ModelCatalogResponse,
    left: &str,
    right: &str,
) -> bool {
    if left == right {
        return false;
    }
    let Some((base, variant)) = catalog_fast_variant(catalog, left) else {
        return false;
    };
    (left == base.id && right == variant.model_id) || (right == base.id && left == variant.model_id)
}

/// The names surfaces show for the catalog's models and aliases, with
/// Research's precedence: the short name, then the full one, then the id.
/// IDs remain the keys used for selection and persisted tasks.
pub fn catalog_model_labels(
    catalog: &maple_sdk::ModelCatalogResponse,
) -> std::collections::HashMap<String, String> {
    let label = |short: Option<&str>, full: Option<&str>, id: &str| {
        short
            .filter(|value| !value.trim().is_empty())
            .or_else(|| full.filter(|value| !value.trim().is_empty()))
            .unwrap_or(id)
            .to_string()
    };
    catalog
        .data
        .iter()
        .map(|model| {
            (
                model.id.clone(),
                label(
                    model.short_name.as_deref(),
                    model.display_name.as_deref(),
                    &model.id,
                ),
            )
        })
        .chain(catalog.aliases.iter().map(|alias| {
            (
                alias.id.clone(),
                label(
                    alias.short_name.as_deref(),
                    alias.label.as_deref(),
                    &alias.id,
                ),
            )
        }))
        .collect()
}

/// The model a new task starts on: the user's last pick, then the server's
/// suggestion, then the built-in default, then the catalog's first model;
/// each only while the catalog offers it. With no catalog to check against,
/// the pick or `unchecked`, the model the runtime started on.
pub(super) fn resolve_default_model(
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

fn model_choice_inner(paths: &AgentPathLayout, user_id: &str) -> Result<Option<String>, String> {
    let (store, account) = account_store(paths, user_id).map_err(|error| error.to_string())?;
    if let Some(choice) = store
        .account_setting(account, MODEL_CHOICE_KEY)
        .map_err(|error| error.to_string())?
        .and_then(|value| serde_json::from_value::<ModelChoice>(value).ok())
    {
        return Ok(choice.model.filter(|model| !model.trim().is_empty()));
    }
    // Builds before the separate key saved only `defaultModel`, which held
    // the built-in default unless the user picked something else. Adopt it
    // once, so a later change of built-in default never reads as a pick.
    let legacy = load_agent_config_inner(paths, user_id)
        .map_err(|error| error.to_string())?
        .default_model;
    let model = Some(legacy).filter(|model| {
        !model.trim().is_empty()
            && !PREVIOUS_BUILT_IN_AGENT_MODELS.contains(&model.as_str())
            && model != DEFAULT_AGENT_MODEL
    });
    write_model_choice(store, account, model.clone())?;
    Ok(model)
}

fn write_model_choice(
    store: &crate::store::Store,
    account: crate::store::AccountId,
    model: Option<String>,
) -> Result<(), String> {
    let value = serde_json::to_value(ModelChoice { model }).map_err(|error| error.to_string())?;
    store
        .set_account_setting(account, MODEL_CHOICE_KEY, &value, pi_ai::now_ms())
        .map_err(|error| error.to_string())
}

/// The level picked on New Task with `model_id`, while that is the model
/// picked there (or its base/fast pair in the cached catalog). New Task
/// remembers one model and level, not one per model.
pub(super) fn new_task_pick(
    paths: &AgentPathLayout,
    user_id: &str,
    model_id: &str,
) -> Result<Option<ThinkingLevel>, String> {
    let choice = model_choice_inner(paths, user_id)?;
    let matches_choice = match choice.as_deref() {
        Some(saved) if saved == model_id => true,
        Some(saved) => read_cached_catalog_sync(paths, user_id)
            .is_some_and(|catalog| catalog_is_fast_pair(&catalog, saved, model_id)),
        None => false,
    };
    if !matches_choice {
        return Ok(None);
    }
    Ok(load_agent_config_inner(paths, user_id)
        .map_err(|error| error.to_string())?
        .default_thinking_level)
}

fn read_cached_catalog_sync(
    paths: &AgentPathLayout,
    user_id: &str,
) -> Option<maple_sdk::ModelCatalogResponse> {
    let (store, account) = cache_handle(paths, user_id)?;
    store
        .account_setting(account, MODEL_CATALOG_CACHE_KEY)
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_value::<CachedModelCatalog>(value).ok())
        .map(|record| record.catalog)
}

/// Remember `model` and `level` as picked together on New Task: the pair
/// the next new task starts on.
pub(super) fn save_new_task_pick(
    paths: &AgentPathLayout,
    user_id: &str,
    model: &str,
    level: ThinkingLevel,
) -> Result<(), String> {
    let (store, account) = account_store(paths, user_id).map_err(|error| error.to_string())?;
    write_model_choice(store, account, Some(model.to_string()))?;
    let mut config = load_agent_config_inner(paths, user_id).map_err(|e| e.to_string())?;
    config.default_model = model.to_string();
    config.default_thinking_level = Some(level);
    save_agent_config_inner(paths, user_id, &config).map_err(|e| e.to_string())
}

impl AgentRuntimeHandle {
    /// The model the user last picked, if any. Not checked against the
    /// catalog; [`Self::available_model_ids`] lists the resolved default first.
    pub async fn model_choice(&self) -> Result<Option<String>, String> {
        self.verify_generation().await?;
        let _settings = self.lock_settings().await;
        model_choice_inner(self.paths(), &self.user_id)
    }

    /// Remember a model the user picked on New Task. It becomes the account
    /// default for new tasks while the catalog offers it, starting at its
    /// own level: the level remembered with another model is forgotten.
    pub async fn save_model_choice(&self, model: String) -> Result<(), String> {
        self.verify_generation().await?;
        self.ensure_accepting_new_work()?;
        let _settings = self.lock_settings().await;
        let previous = model_choice_inner(self.paths(), &self.user_id)?;
        let (store, account) =
            account_store(self.paths(), &self.user_id).map_err(|error| error.to_string())?;
        write_model_choice(store, account, Some(model.clone()))?;
        // Older builds read the pick from `agent.defaults`.
        let mut config =
            load_agent_config_inner(self.paths(), &self.user_id).map_err(|e| e.to_string())?;
        let preserve_thinking = previous.as_deref().is_some_and(|prev| {
            prev == model.as_str()
                || read_cached_catalog_sync(self.paths(), &self.user_id)
                    .is_some_and(|catalog| catalog_is_fast_pair(&catalog, prev, &model))
        });
        if !preserve_thinking {
            config.default_thinking_level = None;
        }
        config.default_model = model;
        save_agent_config_inner(self.paths(), &self.user_id, &config).map_err(|e| e.to_string())
    }

    async fn api(&self) -> Result<Arc<MapleApiSession>, String> {
        Ok(Arc::clone(&self.runtime().await?.api))
    }

    /// Full presentation metadata from the advanced catalog, including labels
    /// for concrete models and aliases. Fetches live and refreshes the disk
    /// cache, falling back to the cached copy on network error or timeout.
    pub async fn model_catalog(&self) -> Result<maple_sdk::ModelCatalogResponse, String> {
        let api = self.api().await?;
        let cache = cache_handle(self.paths(), &self.user_id);
        let fallback = read_cached_catalog(&cache)
            .await
            .map(|record| record.catalog);
        let catalog = fetch_and_cache_catalog(cache, &api, fallback)
            .await
            .ok_or_else(|| "The model catalog is unavailable".to_string())?;
        self.verify_generation().await?;
        Ok(catalog)
    }

    async fn available_model_ids_inner(&self, use_choice: bool) -> Result<Vec<String>, String> {
        let runtime = self.runtime().await?;
        let catalog = cached_catalog(self.paths(), &self.user_id, &runtime.api).await;
        // A request can outlive a sign-out; answer only for this account.
        self.verify_generation().await?;
        let mut models = catalog
            .as_ref()
            .map(selectable_catalog_models)
            .unwrap_or_default();
        let choice = if use_choice {
            self.model_choice().await?
        } else {
            None
        };
        let suggested = catalog
            .as_ref()
            .and_then(|catalog| catalog.defaults.agent.as_deref());
        let unchecked = if use_choice {
            runtime.model.as_str()
        } else {
            runtime
                .explicit_model
                .as_deref()
                .unwrap_or(DEFAULT_AGENT_MODEL)
        };
        // If a saved fast-tier model is no longer offered (e.g. after downgrading
        // off Max), fall back to its base model when offered rather than jumping
        // to an unrelated default.
        let effective_choice = choice.as_deref().and_then(|saved| {
            if models.iter().any(|candidate| candidate == saved) {
                Some(saved)
            } else {
                catalog
                    .as_ref()
                    .and_then(|catalog| catalog_fast_base_id(catalog, saved))
                    .or_else(|| saved.strip_suffix("-fast"))
                    .filter(|base| models.iter().any(|candidate| candidate == base))
                    .or(Some(saved))
            }
        });
        let default_model = resolve_default_model(&models, effective_choice, suggested, unchecked);
        models.retain(|model| model != &default_model);
        models.insert(0, default_model);
        Ok(models)
    }

    /// The models a task may pick, the default for a new desktop task first.
    pub async fn available_model_ids(&self) -> Result<Vec<String>, String> {
        self.available_model_ids_inner(true).await
    }

    /// The models an ACP session may pick, the catalog/built-in default first
    /// rather than the desktop composer's saved New Task model choice.
    #[cfg(any(feature = "acp", test))]
    pub(crate) async fn available_acp_model_ids(&self) -> Result<Vec<String>, String> {
        self.available_model_ids_inner(false).await
    }

    /// What the live catalog says about a model, an alias resolved to its
    /// target. `None` when the catalog cannot be read; a model it does not
    /// list has an empty entry.
    pub async fn model_catalog_entry(
        &self,
        model_id: &str,
    ) -> Result<Option<CatalogEntry>, String> {
        if model_id.trim().is_empty() {
            return Ok(Some(CatalogEntry::default()));
        }
        match self.api().await?.model_catalog().await {
            Ok(catalog) => Ok(Some(catalog_entry(&catalog, model_id).unwrap_or_default())),
            Err(error) => {
                log::warn!("Failed to fetch the Maple Work model catalog: {error}");
                Ok(None)
            }
        }
    }

    /// A model's context window from the live catalog, an alias resolved to
    /// its target. `None` when the catalog does not say.
    pub async fn context_limit_for_model(&self, model_id: &str) -> Result<Option<i64>, String> {
        Ok(self
            .model_catalog_entry(model_id)
            .await?
            .and_then(|entry| entry.context_window)
            .and_then(|window| i64::try_from(window).ok()))
    }

    /// Which voice endpoints the account's catalog offers.
    pub async fn audio_capabilities(&self) -> Result<AudioCapabilities, String> {
        let api = self.api().await?;
        let catalog = cached_catalog(self.paths(), &self.user_id, &api)
            .await
            .ok_or_else(|| "The model catalog is unavailable".to_string())?;
        self.verify_generation().await?;
        let audio = catalog.audio.unwrap_or_default();
        let available = |endpoint: Option<&maple_sdk::CatalogAudioEndpoint>| {
            endpoint.is_some_and(|endpoint| endpoint.available)
        };
        Ok(AudioCapabilities {
            transcription: available(audio.transcription.as_ref()),
            speech: available(audio.speech.as_ref()),
        })
    }

    /// Turn `text` into WAV audio with Maple's text-to-speech model.
    pub async fn synthesize_speech(
        &self,
        text: &str,
        voice: &str,
        speed: f32,
    ) -> Result<Vec<u8>, String> {
        let body = serde_json::to_vec(&serde_json::json!({
            "input": text,
            "model": TTS_MODEL,
            "voice": voice,
            "speed": speed,
        }))
        .map_err(|error| error.to_string())?;
        let started = std::time::Instant::now();
        let response = self
            .api()
            .await?
            .audio_request("/v1/audio/speech", "audio/wav", body)
            .await?;
        log::info!(
            "text-to-speech: HTTP {} ({}, {} bytes) after {:?} for {} chars",
            response.status,
            response.content_type,
            response.body.len(),
            started.elapsed(),
            text.chars().count()
        );
        if let Some(message) = audio_error_message(&response) {
            log::warn!("text-to-speech failed: {message}");
            return Err(message);
        }
        speech_audio_from_body(response.body)
    }

    /// Transcribe WAV audio with Maple's Whisper model.
    pub async fn transcribe_audio(&self, wav: Vec<u8>) -> Result<String, String> {
        use base64::Engine;

        let body = serde_json::to_vec(&serde_json::json!({
            "file": base64::engine::general_purpose::STANDARD.encode(&wav),
            "filename": "recording.wav",
            "content_type": "audio/wav",
            "model": TRANSCRIPTION_MODEL,
        }))
        .map_err(|error| error.to_string())?;
        let started = std::time::Instant::now();
        let response = self
            .api()
            .await?
            .audio_request("/v1/audio/transcriptions", "application/json", body)
            .await?;
        log::info!(
            "transcription: HTTP {} ({} bytes) after {:?}",
            response.status,
            response.body.len(),
            started.elapsed()
        );
        if let Some(message) = audio_error_message(&response) {
            log::warn!("transcription failed: {message}");
            return Err(message);
        }
        let parsed: serde_json::Value = serde_json::from_slice(&response.body)
            .map_err(|error| format!("Transcription returned invalid JSON: {error}"))?;
        Ok(parsed
            .get("text")
            .and_then(|text| text.as_str())
            .unwrap_or_default()
            .trim()
            .to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        catalog_fast_base_id, catalog_fast_variant, catalog_is_fast_pair,
        catalog_is_fast_variant_entry, catalog_model_labels,
    };

    #[test]
    fn model_labels_follow_research_catalog_precedence() {
        let catalog = serde_json::from_value(serde_json::json!({
            "object": "list",
            "data": [
                {"id": "model-a", "short_name": "Compact", "display_name": "Full name"},
                {"id": "model-b", "display_name": "Server supplied name"},
                {"id": "model-c", "short_name": " ", "display_name": "Fallback name"},
                {"id": "model-d"}
            ],
            "aliases": [
                {"id": "alias-a", "short_name": "Alias", "label": "Full alias", "target_model": "model-a"},
                {"id": "alias-b", "label": "Automatic", "target_model": "model-b"},
                {"id": "alias-c", "short_name": "", "label": " ", "target_model": "model-c"}
            ]
        }))
        .unwrap();
        let labels = catalog_model_labels(&catalog);
        assert_eq!(labels["model-a"], "Compact");
        assert_eq!(labels["model-b"], "Server supplied name");
        assert_eq!(labels["model-c"], "Fallback name");
        assert_eq!(labels["model-d"], "model-d");
        assert_eq!(labels["alias-a"], "Alias");
        assert_eq!(labels["alias-b"], "Automatic");
        assert_eq!(labels["alias-c"], "alias-c");
    }

    #[test]
    fn fast_variant_helpers_resolve_pairs_and_downgraded_back_references() {
        let max_catalog: maple_sdk::ModelCatalogResponse =
            serde_json::from_value(serde_json::json!({
                "object": "list",
                "data": [
                    {
                        "id": "deepseek-v4-1-flash-1214",
                        "fast_variant": {
                            "model_id": "deepseek-v4-1-flash-1214-fast",
                            "available": true,
                            "speed_multiplier": 3.0,
                            "speed_label": "~3x",
                            "required_plan": "max",
                            "experimental": true,
                            "badges": ["Experimental"]
                        }
                    },
                    {
                        "id": "deepseek-v4-1-flash-1214-fast",
                        "variant_of": "deepseek-v4-1-flash-1214",
                        "variant_kind": "fast"
                    },
                    { "id": "glm-5-3" }
                ]
            }))
            .unwrap();
        assert_eq!(
            catalog_fast_base_id(&max_catalog, "deepseek-v4-1-flash-1214-fast"),
            Some("deepseek-v4-1-flash-1214")
        );
        assert_eq!(
            catalog_fast_base_id(&max_catalog, "deepseek-v4-1-flash-1214"),
            None
        );
        assert!(catalog_is_fast_variant_entry(
            &max_catalog,
            "deepseek-v4-1-flash-1214-fast"
        ));
        assert!(!catalog_is_fast_variant_entry(
            &max_catalog,
            "deepseek-v4-1-flash-1214"
        ));
        assert!(catalog_is_fast_pair(
            &max_catalog,
            "deepseek-v4-1-flash-1214",
            "deepseek-v4-1-flash-1214-fast"
        ));
        assert!(catalog_is_fast_pair(
            &max_catalog,
            "deepseek-v4-1-flash-1214-fast",
            "deepseek-v4-1-flash-1214"
        ));
        assert!(!catalog_is_fast_pair(
            &max_catalog,
            "deepseek-v4-1-flash-1214",
            "glm-5-3"
        ));
        let (base, variant) =
            catalog_fast_variant(&max_catalog, "deepseek-v4-1-flash-1214-fast").expect("pair");
        assert_eq!(base.id, "deepseek-v4-1-flash-1214");
        assert_eq!(variant.model_id, "deepseek-v4-1-flash-1214-fast");

        // Downgraded user (Free/Pro): fast entry omitted from data[], but base still
        // advertises fast_variant with available=false so base fallback resolves cleanly.
        let locked_catalog: maple_sdk::ModelCatalogResponse =
            serde_json::from_value(serde_json::json!({
                "object": "list",
                "data": [{
                    "id": "deepseek-v4-1-flash-1214",
                    "fast_variant": {
                        "model_id": "deepseek-v4-1-flash-1214-fast",
                        "available": false,
                        "speed_label": "~3x",
                        "required_plan": "max",
                        "experimental": true
                    }
                }]
            }))
            .unwrap();
        assert_eq!(
            catalog_fast_base_id(&locked_catalog, "deepseek-v4-1-flash-1214-fast"),
            Some("deepseek-v4-1-flash-1214")
        );
        let (_, locked_variant) =
            catalog_fast_variant(&locked_catalog, "deepseek-v4-1-flash-1214-fast").expect("locked");
        assert!(!locked_variant.available);
    }
}
