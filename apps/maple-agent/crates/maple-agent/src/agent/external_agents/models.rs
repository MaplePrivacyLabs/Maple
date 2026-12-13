//! Dynamic model and reasoning-effort discovery for external coding agents.
//!
//! Nothing here hardcodes model names or aliases: every model list comes from
//! probing the installed CLI over its own transport, then caching the result
//! in memory keyed by provider, executable path, and binary fingerprint.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use serde_json::json;
use tokio::sync::Mutex;

use super::super::AgentPermissionMode;
use super::super::integrations::{detect, find_executable};
use super::app_server::RpcClient;
use super::catalog::{CatalogEntry, Transport};
use super::owner::ContainedChild;
use super::{
    AGENT_START_TOOL, ExternalAgentCall, LAUNCH_TIMEOUT, acp_client, agent_command, claude, codex,
};

/// How long a discovered model list stays fresh before re-probing.
const MODEL_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
/// Upper bound on paginated `model/list` calls for Codex.
const MAX_MODEL_LIST_PAGES: usize = 10;

/// One model an external agent currently advertises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::agent) struct ProviderModel {
    /// Exact model ID to pass as `model` to `agent_start` / `agent_send`.
    pub(in crate::agent) id: String,
    /// Human-readable display name when it differs from `id`.
    pub(in crate::agent) name: Option<String>,
    /// Underlying resolved model ID when the provider maps an alias `id`
    /// (for example Claude's `opus` -> `claude-opus-5-5`).
    pub(in crate::agent) resolved_id: Option<String>,
    /// Short provider-supplied description, if any.
    pub(in crate::agent) description: Option<String>,
    /// Whether this model is the provider's current default.
    pub(in crate::agent) is_default: bool,
    /// Exact reasoning effort values this model accepts.
    pub(in crate::agent) efforts: Vec<String>,
    /// The provider's default effort for this model, if reported.
    pub(in crate::agent) default_effort: Option<String>,
}

/// The live model catalog discovered from one provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(in crate::agent) struct ProviderModels {
    pub(in crate::agent) models: Vec<ProviderModel>,
    /// Session-level default effort when the provider did not report it per model.
    pub(in crate::agent) default_effort: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct BinaryFingerprint {
    len: u64,
    modified: Option<SystemTime>,
}

fn binary_fingerprint(path: &Path) -> Option<BinaryFingerprint> {
    let meta = std::fs::metadata(path).ok()?;
    Some(BinaryFingerprint {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ModelCacheKey {
    provider_id: String,
    executable: PathBuf,
    fingerprint: Option<BinaryFingerprint>,
}

#[derive(Clone)]
struct CachedModels {
    catalog: ProviderModels,
    fetched_at: Instant,
}

/// In-memory cache of discovered provider catalogs, with per-provider probe
/// serialization so concurrent calls never spawn duplicate CLIs (important
/// for heavy bundles like Antigravity).
#[derive(Default)]
pub(super) struct ModelCatalogCache {
    entries: Mutex<HashMap<ModelCacheKey, CachedModels>>,
    /// One lock per provider id so at most one probe runs per provider.
    in_flight: Mutex<HashMap<String, Arc<Mutex<()>>>>,
}

impl ModelCatalogCache {
    async fn provider_lock(&self, provider_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.in_flight.lock().await;
        Arc::clone(
            locks
                .entry(provider_id.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(()))),
        )
    }

    async fn get(&self, key: &ModelCacheKey) -> Option<ProviderModels> {
        let entries = self.entries.lock().await;
        let cached = entries.get(key)?;
        (cached.fetched_at.elapsed() < MODEL_CACHE_TTL).then(|| cached.catalog.clone())
    }

    async fn insert(&self, key: ModelCacheKey, catalog: ProviderModels) {
        self.entries.lock().await.insert(
            key,
            CachedModels {
                catalog,
                fetched_at: Instant::now(),
            },
        );
    }
}

/// Discover (or return cached) models and effort options for `entry`.
pub(super) async fn list_for_provider(
    cache: &ModelCatalogCache,
    entry: &'static CatalogEntry,
    call: &ExternalAgentCall,
    refresh: bool,
) -> Result<ProviderModels, String> {
    let Some(executable) = entry
        .executable
        .as_deref()
        .and_then(|name| find_executable(name, call.login_path.as_deref()))
    else {
        return Err(entry.text.launch_missing.clone());
    };
    let key = ModelCacheKey {
        provider_id: entry.id.clone(),
        executable: executable.clone(),
        fingerprint: binary_fingerprint(&executable),
    };
    if !refresh && let Some(cached) = cache.get(&key).await {
        return Ok(cached);
    }

    let gate = cache.provider_lock(&entry.id).await;
    let _guard = tokio::select! {
        biased;
        _ = call.cancel_token.cancelled() => {
            return Err("Model discovery was cancelled.".to_string());
        }
        guard = gate.lock() => guard,
    };

    if !refresh && let Some(cached) = cache.get(&key).await {
        return Ok(cached);
    }

    let detection = tokio::select! {
        biased;
        _ = call.cancel_token.cancelled() => {
            return Err("Model discovery was cancelled.".to_string());
        }
        detection = detect(entry, call.login_path.as_deref()) => detection,
    };
    if let Some(problem) = detection.problem {
        return Err(problem);
    }
    let signed_in = detection.signed_in;

    let timeout = entry.startup_timeout().unwrap_or(LAUNCH_TIMEOUT);
    let probe = probe_provider(entry, &executable, call);
    let catalog = tokio::select! {
        biased;
        _ = call.cancel_token.cancelled() => {
            return Err("Model discovery was cancelled.".to_string());
        }
        result = tokio::time::timeout(timeout, probe) => {
            match result {
                Ok(Ok(catalog)) => catalog,
                Ok(Err(_)) if signed_in == Some(false) => {
                    return Err(entry.text.sign_in_hint.clone());
                }
                Ok(Err(error)) => return Err(error),
                Err(_) => {
                    return Err(format!(
                        "{} did not report its available models in time.",
                        entry.name
                    ));
                }
            }
        }
    };

    // Cache non-empty catalogs so repeated lookups are instant.
    if !catalog.models.is_empty() {
        cache.insert(key, catalog.clone()).await;
    }
    Ok(catalog)
}

/// Spawn a contained probe process for `entry`, query its live models, and
/// guarantee the process is reaped before returning.
async fn probe_provider(
    entry: &'static CatalogEntry,
    executable: &Path,
    call: &ExternalAgentCall,
) -> Result<ProviderModels, String> {
    match entry.transport {
        Transport::CodexAppServer => probe_codex(entry, executable, call).await,
        Transport::ClaudeStreamJson => probe_claude(entry, executable, call).await,
        Transport::Acp => probe_acp(entry, executable, call).await,
        Transport::Native => {
            Err("Maple models are served from the Maple catalog, not a CLI probe.".into())
        }
    }
}

fn spawn_probe_child(
    entry: &CatalogEntry,
    executable: &Path,
    args: &[String],
    call: &ExternalAgentCall,
) -> Result<
    (
        ContainedChild,
        tokio::process::ChildStdin,
        tokio::process::ChildStdout,
    ),
    String,
> {
    let mut command = agent_command(
        executable,
        args,
        &call.working_dir,
        call.login_path.as_deref(),
        &call.session_id,
    )?;
    entry.apply_environment(&mut command);
    let mut child = ContainedChild {
        child: command
            .spawn()
            .map_err(|error| format!("Failed to start {}: {error}", entry.name))?,
    };
    let stdin = child
        .child
        .stdin
        .take()
        .ok_or_else(|| "Failed to open the agent stdin".to_string())?;
    let stdout = child
        .child
        .stdout
        .take()
        .ok_or_else(|| "Failed to open the agent stdout".to_string())?;
    Ok((child, stdin, stdout))
}

async fn probe_codex(
    entry: &'static CatalogEntry,
    executable: &Path,
    call: &ExternalAgentCall,
) -> Result<ProviderModels, String> {
    let args: Vec<String> = codex::app_server_args()
        .iter()
        .map(|arg| arg.to_string())
        .collect();
    let (mut child, stdin, stdout) = spawn_probe_child(entry, executable, &args, call)?;
    let (client, _messages, reader) = RpcClient::codex(stdin, stdout);

    let result = async {
        client
            .request("initialize", codex::initialize_params())
            .await?;
        client.notify("initialized", json!({})).await?;

        let mut pages = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_MODEL_LIST_PAGES {
            let page = client
                .request("model/list", codex::model_list_params(cursor.as_deref()))
                .await?;
            let next = page
                .get("nextCursor")
                .and_then(serde_json::Value::as_str)
                .filter(|next| !next.is_empty())
                .map(str::to_string);
            pages.push(page);
            match next {
                Some(next) => cursor = Some(next),
                None => break,
            }
        }
        let config = client
            .request("config/read", codex::config_read_params())
            .await
            .ok();
        Ok(codex::parse_models(&pages, config.as_ref()))
    }
    .await;

    reader.abort();
    child.kill_and_wait().await;
    result
}

async fn probe_claude(
    entry: &'static CatalogEntry,
    executable: &Path,
    call: &ExternalAgentCall,
) -> Result<ProviderModels, String> {
    let session = claude::new_session_id();
    let args = claude::probe_args(&session);
    let (mut child, stdin, stdout) = spawn_probe_child(entry, executable, &args, call)?;
    let (client, _messages, reader) = claude::Client::new(stdin, stdout, session);

    let result = async {
        let info = client.initialize_info().await?;
        Ok(claude::parse_models(&info))
    }
    .await;

    reader.abort();
    child.kill_and_wait().await;
    result
}

async fn probe_acp(
    entry: &'static CatalogEntry,
    executable: &Path,
    call: &ExternalAgentCall,
) -> Result<ProviderModels, String> {
    let launch = entry.launch(None, None, None, AgentPermissionMode::ReadOnly);
    let (mut child, stdin, stdout) = spawn_probe_child(entry, executable, &launch.args, call)?;
    let (client, _messages, reader) = acp_client::Client::new(entry, stdin, stdout);

    let result = async {
        client.initialize().await?;
        client.probe_models(&call.working_dir).await
    }
    .await;

    reader.abort();
    child.kill_and_wait().await;
    result
}

/// Format discovered models concisely for the orchestrating LLM.
pub(super) fn render_models(entry: &CatalogEntry, catalog: &ProviderModels) -> String {
    if catalog.models.is_empty() {
        return format!(
            "{} ({}) did not advertise a model list. Omit `model` and `effort` in {AGENT_START_TOOL} to use its default.",
            entry.name, entry.id
        );
    }

    let mut out = format!("Models offered by {} ({}):\n", entry.name, entry.id);
    for model in &catalog.models {
        let _ = write!(out, "- {}", model.id);
        let mut meta = Vec::new();
        match (&model.name, &model.resolved_id) {
            (Some(name), Some(resolved)) => meta.push(format!("{name} -> {resolved}")),
            (Some(name), None) => meta.push(name.clone()),
            (None, Some(resolved)) => meta.push(resolved.clone()),
            (None, None) => {}
        }
        if model.is_default {
            meta.push("default".to_string());
        }
        if !meta.is_empty() {
            let _ = write!(out, " ({})", meta.join(", "));
        }
        if !model.efforts.is_empty() {
            let efforts: Vec<String> = model
                .efforts
                .iter()
                .map(|effort| {
                    if model.default_effort.as_deref() == Some(effort.as_str()) {
                        format!("{effort} (default)")
                    } else {
                        effort.clone()
                    }
                })
                .collect();
            let _ = write!(out, " — effort: {}", efforts.join(", "));
        }
        out.push('\n');
    }
    if let Some(default_effort) = &catalog.default_effort
        && catalog.models.iter().all(|model| model.efforts.is_empty())
    {
        let _ = writeln!(out, "Default effort: {default_effort}");
    }
    let _ = writeln!(
        out,
        "\nPass the exact model ID and effort separately in {AGENT_START_TOOL}(provider=\"{}\", model=..., effort=...), or omit both to use the provider's default.",
        entry.id
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::external_agents::catalog;

    #[test]
    fn renders_models_with_labels_defaults_and_efforts() {
        let entry = catalog::entry("antigravity").unwrap();
        let catalog = ProviderModels {
            models: vec![
                ProviderModel {
                    id: "gemini-4-neon".into(),
                    name: Some("Gemini 4 Neon".into()),
                    resolved_id: None,
                    description: None,
                    is_default: true,
                    efforts: vec!["low".into(), "medium".into(), "high".into(), "xhigh".into()],
                    default_effort: Some("high".into()),
                },
                ProviderModel {
                    id: "gemini-pro-orchestrator-neon".into(),
                    name: Some("Orchestrator (Neon)".into()),
                    resolved_id: None,
                    description: None,
                    is_default: false,
                    efforts: Vec::new(),
                    default_effort: None,
                },
            ],
            default_effort: None,
        };
        let text = render_models(entry, &catalog);
        assert!(text.contains("Models offered by Antigravity (antigravity):"));
        assert!(text.contains(
            "- gemini-4-neon (Gemini 4 Neon, default) — effort: low, medium, high (default), xhigh"
        ));
        assert!(text.contains("- gemini-pro-orchestrator-neon (Orchestrator (Neon))\n"));
        assert!(text.contains("agent_start(provider=\"antigravity\", model=..., effort=...)"));
    }

    #[test]
    fn renders_empty_catalog_guidance() {
        let entry = catalog::entry("claude").unwrap();
        let text = render_models(entry, &ProviderModels::default());
        assert!(text.contains("Claude Code (claude) did not advertise a model list."));
    }
}
