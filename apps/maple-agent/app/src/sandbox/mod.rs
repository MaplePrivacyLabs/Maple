//! Controller-scoped cloud sandbox orchestration (`exe.dev` in M2; Tinfoil
//! Bunkers plugs into the same `SandboxProvider` trait in M3).
//!
//! All provider credentials live exclusively in host-owned SQLite
//! (`sandbox_provider_credentials`) and never cross host → GUI IPC. Every
//! `sandbox_*` IPC method is controller-only and strictly absent from
//! `remote::wire::Method`.

pub mod auth;

use crate::backend::LocalBackend;
use crate::host::protocol::Request;
use crate::remote::manager::Manager as RemoteManager;
use maple_agent::sandbox::bootstrap::{
    BootstrapConfig, build_deliver_grant_script, build_graceful_drain_script, build_install_script,
    build_prepare_managed_auth_script, build_restart_host_service_script,
};
use maple_agent::sandbox::exe_dev::{
    ExeDevCredential, ExeDevProvider, SECURITY_SETTINGS_URL, exe_dev_capabilities,
    vm_name_from_resource_key,
};
use maple_agent::sandbox::{
    ProviderPowerState, ProviderResourceSnapshot, SandboxComputerView, SandboxProvider,
    SandboxProviderKind, SandboxProviderStatus,
};
use maple_agent::store::AccountId;
use maple_agent::store::records::{SandboxProviderResource, SandboxResourceUpsert};
use maple_sdk::{HostProofAlgorithm, ManagedHostGrantRequest};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

const SSH_READY_TIMEOUT: Duration = Duration::from_secs(90);
const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
const AUTH_PHASE_TIMEOUT: Duration = Duration::from_secs(90);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(45);
const LIST_TIMEOUT: Duration = Duration::from_secs(20);

/// Combined Settings → Remote computers payload for cloud sandboxes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxListResponse {
    pub providers: Vec<SandboxProviderStatus>,
    pub computers: Vec<SandboxComputerView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_error: Option<String>,
}

/// Request to provision and bootstrap a new cloud sandbox computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxCreateRequest {
    pub provider_kind: SandboxProviderKind,
    #[serde(default)]
    pub name: Option<String>,
}

/// Lifecycle action on an existing cloud sandbox computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxAction {
    Pause,
    Resume,
    Restart,
    Upgrade,
    Reauthorize,
    Delete,
}

/// Request to run one lifecycle action on a managed cloud sandbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxActionRequest {
    pub provider_kind: SandboxProviderKind,
    pub resource_key: String,
    pub action: SandboxAction,
}

/// Result of one lifecycle action on a managed cloud sandbox.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxActionResult {
    pub action: SandboxAction,
    pub resource_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cold_booted: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer: Option<SandboxComputerView>,
}

#[derive(Debug, Deserialize)]
struct Phase1Output {
    dir: String,
    ready: auth::ManagedAuthReady,
}

#[derive(Debug, Deserialize)]
struct Phase2Pairing {
    code: String,
}

#[derive(Debug, Deserialize)]
struct Phase2Output {
    auth: auth::ManagedAuthResult,
    #[serde(default)]
    pairing: Option<Phase2Pairing>,
}

pub struct Manager {
    backend: Arc<LocalBackend>,
    remote: Arc<RemoteManager>,
    #[cfg(test)]
    exe_exec_url_override: Option<String>,
}

impl Manager {
    pub fn new(backend: Arc<LocalBackend>, remote: Arc<RemoteManager>) -> Self {
        Self {
            backend,
            remote,
            #[cfg(test)]
            exe_exec_url_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_exe_exec_url(mut self, exec_url: String) -> Self {
        self.exe_exec_url_override = Some(exec_url);
        self
    }

    fn database(&self) -> Result<Arc<maple_agent::store::Store>, String> {
        self.backend
            .store()
            .cloned()
            .ok_or_else(|| "Local storage is unavailable".to_owned())
    }

    fn current_account(&self) -> Result<(String, AccountId), String> {
        let user_id = self
            .backend
            .saved_user_id()
            .ok_or_else(|| "Sign in before managing cloud sandboxes.".to_owned())?;
        let store = self.database()?;
        let account = store
            .account_id(&user_id)
            .map_err(|error| format!("Could not read local account: {error}"))?
            .ok_or_else(|| "No local account is selected.".to_owned())?;
        Ok((user_id, account))
    }

    fn build_exe_provider(&self, credential: ExeDevCredential) -> Result<ExeDevProvider, String> {
        #[cfg(test)]
        if let Some(url) = &self.exe_exec_url_override {
            return ExeDevProvider::with_url(credential, url.clone());
        }
        ExeDevProvider::new(credential)
    }

    fn load_exe_credential(&self, account: AccountId) -> Result<Option<ExeDevCredential>, String> {
        let store = self.database()?;
        let Some(stored) = store
            .sandbox_provider_credentials(account, SandboxProviderKind::ExeDev)
            .map_err(|error| format!("Could not read exe.dev credentials: {error}"))?
        else {
            return Ok(None);
        };
        let cred = ExeDevCredential::from_secret_payload(&stored.payload)?;
        Ok(Some(cred))
    }

    fn exe_status_from_cred(
        cred: Option<&ExeDevCredential>,
        account_label: Option<String>,
    ) -> SandboxProviderStatus {
        let resolved_label =
            account_label.or_else(|| cred.and_then(|c| c.account_label().map(str::to_owned)));
        SandboxProviderStatus {
            provider_kind: SandboxProviderKind::ExeDev,
            capabilities: exe_dev_capabilities(),
            connected: cred.is_some_and(ExeDevCredential::is_verified),
            auth_mode: cred.map(|c| c.auth_mode().to_owned()),
            account_label: resolved_label,
            setup_public_key: cred.and_then(|c| c.public_key_openssh().map(str::to_owned)),
            setup_url: Some(SECURITY_SETTINGS_URL.to_owned()),
        }
    }

    fn sandbox_api_url(&self) -> Option<String> {
        if crate::profile::PROFILE != "prod"
            && let Ok(override_url) = std::env::var("MAPLE_SANDBOX_API_URL")
        {
            let trimmed = override_url.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
        let configured = self.backend.remote_api_url();
        if configured.starts_with("https://") {
            Some(configured.to_owned())
        } else {
            None
        }
    }

    async fn resolve_bootstrap_config(
        &self,
        api_url: Option<String>,
    ) -> Result<BootstrapConfig, String> {
        let allow_env_overrides = crate::profile::PROFILE != "prod";
        let mut cfg = BootstrapConfig::from_env_for_profile(api_url, allow_env_overrides)?;
        if cfg.tarball_url.is_some() {
            return Ok(cfg);
        }
        let (url, sha256) = fetch_and_verify_linux_release().await?;
        cfg.tarball_url = Some(url);
        cfg.tarball_sha256 = Some(sha256);
        Ok(cfg)
    }

    pub async fn dispatch(self: &Arc<Self>, request: Request) -> Result<serde_json::Value, String> {
        fn encode<T: Serialize>(value: T) -> Result<serde_json::Value, String> {
            serde_json::to_value(value).map_err(|_| "Could not encode sandbox response".to_owned())
        }
        match request.method.as_str() {
            "sandbox_feature_enabled" => encode(self.cloud_computers_enabled().await?),
            "sandbox_provider_status" => encode(self.provider_statuses()?),
            "sandbox_exe_init_key" => {
                let (regenerate,): (bool,) =
                    serde_json::from_value(request.params).unwrap_or((false,));
                encode(self.exe_init_key(regenerate)?)
            }
            "sandbox_exe_save_token" => {
                let (raw_token,): (String,) = serde_json::from_value(request.params)
                    .map_err(|_| "Invalid exe.dev token request.".to_owned())?;
                encode(self.exe_save_token(&raw_token).await?)
            }
            "sandbox_provider_verify" => {
                let (kind,): (SandboxProviderKind,) = serde_json::from_value(request.params)
                    .map_err(|_| "Invalid provider verification request.".to_owned())?;
                encode(self.verify_provider(kind).await?)
            }
            "sandbox_provider_disconnect" => {
                let (kind,): (SandboxProviderKind,) = serde_json::from_value(request.params)
                    .map_err(|_| "Invalid provider disconnect request.".to_owned())?;
                encode(self.disconnect_provider(kind)?)
            }
            "sandbox_list" => encode(self.list().await?),
            "sandbox_create" => {
                let (req,): (SandboxCreateRequest,) = serde_json::from_value(request.params)
                    .map_err(|_| "Invalid cloud computer create request.".to_owned())?;
                encode(self.create(req).await?)
            }
            "sandbox_action" => {
                let (req,): (SandboxActionRequest,) = serde_json::from_value(request.params)
                    .map_err(|_| "Invalid cloud computer action request.".to_owned())?;
                encode(self.action(req).await?)
            }
            _ => Err("Unknown sandbox method".to_owned()),
        }
    }

    pub async fn cloud_computers_enabled(&self) -> Result<bool, String> {
        let (user_id, _) = self.current_account()?;
        crate::flags::is_enabled(&user_id, crate::flags::CLOUD_COMPUTERS).await
    }

    pub fn provider_statuses(&self) -> Result<Vec<SandboxProviderStatus>, String> {
        let (_user_id, account) = self.current_account()?;
        let exe_cred = self.load_exe_credential(account)?;
        Ok(vec![Self::exe_status_from_cred(exe_cred.as_ref(), None)])
    }

    pub fn exe_init_key(&self, regenerate: bool) -> Result<SandboxProviderStatus, String> {
        let (_user_id, account) = self.current_account()?;
        if !regenerate
            && let Some(existing) = self.load_exe_credential(account)?
            && existing.public_key_openssh().is_some()
        {
            return Ok(Self::exe_status_from_cred(Some(&existing), None));
        }
        let cred = ExeDevCredential::generate_exe0()?;
        let payload = cred.to_secret_payload()?;
        let store = self.database()?;
        store
            .save_sandbox_provider_credentials(
                account,
                SandboxProviderKind::ExeDev,
                payload,
                chrono::Utc::now().timestamp_millis(),
            )
            .map_err(|error| format!("Could not save exe.dev keypair: {error}"))?;
        Ok(Self::exe_status_from_cred(Some(&cred), None))
    }

    pub async fn exe_save_token(&self, raw_token: &str) -> Result<SandboxProviderStatus, String> {
        let (_user_id, account) = self.current_account()?;
        let mut cred = ExeDevCredential::from_exe1_token(raw_token)?;
        let provider = self.build_exe_provider(cred.clone())?;
        let label = provider.verify_credentials().await?;
        cred.mark_verified(Some(label.clone()));
        let payload = cred.to_secret_payload()?;
        let store = self.database()?;
        store
            .save_sandbox_provider_credentials(
                account,
                SandboxProviderKind::ExeDev,
                payload,
                chrono::Utc::now().timestamp_millis(),
            )
            .map_err(|error| format!("Could not save exe.dev token: {error}"))?;
        Ok(Self::exe_status_from_cred(Some(&cred), Some(label)))
    }

    pub async fn verify_provider(
        &self,
        kind: SandboxProviderKind,
    ) -> Result<SandboxProviderStatus, String> {
        let (_user_id, account) = self.current_account()?;
        match kind {
            SandboxProviderKind::ExeDev => {
                let mut cred = self
                    .load_exe_credential(account)?
                    .ok_or_else(|| "exe.dev is not configured yet.".to_owned())?;
                let provider = self.build_exe_provider(cred.clone())?;
                let label = provider.verify_credentials().await?;
                cred.mark_verified(Some(label.clone()));
                let payload = cred.to_secret_payload()?;
                let store = self.database()?;
                store
                    .save_sandbox_provider_credentials(
                        account,
                        SandboxProviderKind::ExeDev,
                        payload,
                        chrono::Utc::now().timestamp_millis(),
                    )
                    .map_err(|error| format!("Could not save verified exe.dev state: {error}"))?;
                Ok(Self::exe_status_from_cred(Some(&cred), Some(label)))
            }
            SandboxProviderKind::TinfoilBunker => {
                Err("Tinfoil Bunkers integration is not enabled yet.".to_owned())
            }
        }
    }

    pub fn disconnect_provider(
        &self,
        kind: SandboxProviderKind,
    ) -> Result<SandboxProviderStatus, String> {
        let (_user_id, account) = self.current_account()?;
        let store = self.database()?;
        store
            .clear_sandbox_provider_credentials(account, kind)
            .map_err(|error| format!("Could not disconnect provider: {error}"))?;
        match kind {
            SandboxProviderKind::ExeDev => Ok(Self::exe_status_from_cred(None, None)),
            SandboxProviderKind::TinfoilBunker => {
                Err("Tinfoil Bunkers integration is not enabled yet.".to_owned())
            }
        }
    }

    pub async fn list(&self) -> Result<SandboxListResponse, String> {
        let (user_id, account) = self.current_account()?;
        let store = self.database()?;
        let exe_cred = self.load_exe_credential(account)?;
        let mut sync_error = None;
        let mut live_by_key: HashMap<String, ProviderResourceSnapshot> = HashMap::new();

        if let Some(cred) = exe_cred.as_ref().filter(|c| c.is_verified()) {
            match self.build_exe_provider(cred.clone()) {
                Ok(provider) => {
                    match tokio::time::timeout(LIST_TIMEOUT, provider.list_resources()).await {
                        Ok(Ok(live_list)) => {
                            let now_ms = chrono::Utc::now().timestamp_millis();
                            let existing_rows = store
                                .list_sandbox_provider_resources(
                                    account,
                                    Some(SandboxProviderKind::ExeDev),
                                )
                                .unwrap_or_default();
                            let existing_by_key: HashMap<String, SandboxProviderResource> =
                                existing_rows
                                    .into_iter()
                                    .map(|r| (r.resource_key.clone(), r))
                                    .collect();
                            for snap in live_list {
                                let display_name = existing_by_key
                                    .get(&snap.resource_key)
                                    .map(|r| r.display_name.clone())
                                    .unwrap_or_else(|| snap.vm_name.clone());
                                let metadata = serde_json::json!({
                                    "vm_name": snap.vm_name,
                                    "pool_id": snap.pool_id,
                                    "tags": snap.tags,
                                });
                                let _ = store.upsert_sandbox_provider_resource(
                                    account,
                                    &SandboxResourceUpsert {
                                        provider_kind: SandboxProviderKind::ExeDev,
                                        resource_key: &snap.resource_key,
                                        display_name: &display_name,
                                        region: snap.region.as_deref(),
                                        region_display: snap.region_display.as_deref(),
                                        linked_endpoint_id: None,
                                        metadata: &metadata,
                                        secret_blob: None,
                                    },
                                    now_ms,
                                );
                                live_by_key.insert(snap.resource_key.clone(), snap);
                            }
                        }
                        Ok(Err(error)) => sync_error = Some(error),
                        Err(_) => {
                            sync_error =
                                Some("Timed out refreshing cloud computers from exe.dev.".into())
                        }
                    }
                }
                Err(error) => sync_error = Some(error),
            }
        }

        // Best-effort check of active managed-host OpenSecret sessions so we can
        // flag `reauthorize_needed` accurately when a grant was revoked or expired.
        let active_host_keys: Option<HashSet<String>> =
            match self.backend.remote_session(&user_id).await {
                Ok(session) => match session.list_sessions().await {
                    Ok(sessions) => {
                        let now_secs = chrono::Utc::now().timestamp();
                        let active: HashSet<String> = sessions
                            .into_iter()
                            .filter(|s| {
                                s.category == "managed_work_host"
                                    && s.is_active.unwrap_or_else(|| {
                                        s.revoked_at.is_none()
                                            && s.inactivity_expires_at > now_secs
                                            && s.absolute_expires_at
                                                .is_none_or(|exp| exp > now_secs)
                                    })
                            })
                            .filter_map(|s| s.host_public_key.map(|k| k.to_ascii_lowercase()))
                            .collect();
                        Some(active)
                    }
                    Err(_) => None,
                },
                Err(_) => None,
            };

        let saved_rows = store
            .list_sandbox_provider_resources(account, None)
            .map_err(|error| format!("Could not read saved cloud computers: {error}"))?;
        let computers = saved_rows
            .into_iter()
            .map(|row| {
                let live = live_by_key.get(&row.resource_key);
                Self::build_computer_view(row, live, active_host_keys.as_ref())
            })
            .collect();

        Ok(SandboxListResponse {
            providers: vec![Self::exe_status_from_cred(exe_cred.as_ref(), None)],
            computers,
            sync_error,
        })
    }

    pub async fn create(&self, req: SandboxCreateRequest) -> Result<SandboxComputerView, String> {
        let (user_id, account) = self.current_account()?;
        if req.provider_kind != SandboxProviderKind::ExeDev {
            return Err("Only exe.dev sandboxes are currently supported.".into());
        }
        let cred = self.load_exe_credential(account)?.ok_or_else(|| {
            "Connect exe.dev in Settings before creating a cloud computer.".to_owned()
        })?;
        let provider = self.build_exe_provider(cred)?;
        let session = self.backend.remote_session(&user_id).await?;

        let requested_name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty());

        // 1. Provision the VM on exe.dev and persist immediately so even an
        //    interrupted bootstrap never leaks an invisible VM.
        let snapshot = provider.create_resource(requested_name).await?;
        let display_name = requested_name.unwrap_or(&snapshot.vm_name).to_owned();
        let store = self.database()?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let metadata = serde_json::json!({
            "vm_name": snapshot.vm_name,
            "pool_id": snapshot.pool_id,
            "tags": snapshot.tags,
        });
        let row = store
            .upsert_sandbox_provider_resource(
                account,
                &SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::ExeDev,
                    resource_key: &snapshot.resource_key,
                    display_name: &display_name,
                    region: snapshot.region.as_deref(),
                    region_display: snapshot.region_display.as_deref(),
                    linked_endpoint_id: None,
                    metadata: &metadata,
                    secret_blob: None,
                },
                now_ms,
            )
            .map_err(|error| format!("Could not save new cloud computer metadata: {error}"))?;

        // 2. Wait for guest SSH readiness, install Maple Work Linux host + unit.
        provider
            .wait_for_ssh_ready(&snapshot.resource_key, SSH_READY_TIMEOUT)
            .await?;
        let api_url = self.sandbox_api_url();
        let install_cfg = self.resolve_bootstrap_config(api_url.clone()).await?;
        let install_script = build_install_script(&install_cfg)?;
        let install_out = provider
            .exec_guest(&snapshot.resource_key, &install_script, INSTALL_TIMEOUT)
            .await?;
        if install_out.exit_code != 0 {
            return Err(format!(
                "Could not install Maple Work inside the cloud computer (exit {}): {}",
                install_out.exit_code,
                summarize_stderr(&install_out.stderr, &install_out.stdout)
            ));
        }

        // 3. Two-phase managed-host handoff + automatic CPace pairing.
        let endpoint_id = self
            .authorize_and_pair_guest(
                &provider,
                &session,
                &user_id,
                account,
                &snapshot.resource_key,
                &display_name,
                api_url.as_deref(),
                true,
            )
            .await?;

        let updated_row = store
            .sandbox_provider_resource(account, SandboxProviderKind::ExeDev, &snapshot.resource_key)
            .map_err(|error| format!("Could not reload cloud computer metadata: {error}"))?
            .unwrap_or(row);
        let mut view = Self::build_computer_view(updated_row, Some(&snapshot), None);
        view.linked_endpoint_id = Some(endpoint_id);
        view.reauthorize_needed = false;
        Ok(view)
    }

    pub async fn action(&self, req: SandboxActionRequest) -> Result<SandboxActionResult, String> {
        let (user_id, account) = self.current_account()?;
        if req.provider_kind != SandboxProviderKind::ExeDev {
            return Err("Only exe.dev sandboxes are currently supported.".into());
        }
        let cred = self
            .load_exe_credential(account)?
            .ok_or_else(|| "Connect exe.dev before managing cloud computers.".to_owned())?;
        let provider = self.build_exe_provider(cred)?;
        let store = self.database()?;
        let saved = store
            .sandbox_provider_resource(account, req.provider_kind, &req.resource_key)
            .map_err(|error| format!("Could not read saved cloud computer: {error}"))?
            .ok_or_else(|| {
                "Cloud computer not found in local account; refresh and try again.".to_owned()
            })?;

        match req.action {
            SandboxAction::Pause => {
                provider.pause_resource(&req.resource_key).await?;
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: None,
                    computer: None,
                })
            }
            SandboxAction::Resume => {
                let outcome = provider.resume_resource(&req.resource_key).await?;
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: Some(outcome.cold_booted),
                    computer: None,
                })
            }
            SandboxAction::Restart => {
                let drain = build_graceful_drain_script();
                let _ = provider
                    .exec_guest(&req.resource_key, &drain, DRAIN_TIMEOUT)
                    .await;
                provider.restart_resource(&req.resource_key).await?;
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: None,
                    computer: None,
                })
            }
            SandboxAction::Upgrade => {
                let drain = build_graceful_drain_script();
                let _ = provider
                    .exec_guest(&req.resource_key, &drain, DRAIN_TIMEOUT)
                    .await;
                let install_cfg = self
                    .resolve_bootstrap_config(self.sandbox_api_url())
                    .await?;
                let install_script = build_install_script(&install_cfg)?;
                let out = provider
                    .exec_guest(&req.resource_key, &install_script, INSTALL_TIMEOUT)
                    .await?;
                if out.exit_code != 0 {
                    return Err(format!(
                        "Could not upgrade Maple Work on this cloud computer (exit {}): {}",
                        out.exit_code,
                        summarize_stderr(&out.stderr, &out.stdout)
                    ));
                }
                let restart_unit = build_restart_host_service_script();
                let start_out = provider
                    .exec_guest(&req.resource_key, &restart_unit, DRAIN_TIMEOUT)
                    .await?;
                if start_out.exit_code != 0 {
                    return Err(format!(
                        "Upgraded binary but could not restart host service (exit {}): {}",
                        start_out.exit_code,
                        summarize_stderr(&start_out.stderr, &start_out.stdout)
                    ));
                }
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: None,
                    computer: None,
                })
            }
            SandboxAction::Reauthorize => {
                let session = self.backend.remote_session(&user_id).await?;
                let display_name = saved.display_name.clone();
                let api_url = self.sandbox_api_url();
                let endpoint_id = self
                    .authorize_and_pair_guest(
                        &provider,
                        &session,
                        &user_id,
                        account,
                        &req.resource_key,
                        &display_name,
                        api_url.as_deref(),
                        true,
                    )
                    .await?;
                let reloaded = store
                    .sandbox_provider_resource(account, req.provider_kind, &req.resource_key)
                    .ok()
                    .flatten();
                let computer = reloaded.map(|row| {
                    let mut view = Self::build_computer_view(row, None, None);
                    view.linked_endpoint_id = Some(endpoint_id);
                    view.reauthorize_needed = false;
                    view
                });
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: None,
                    computer,
                })
            }
            SandboxAction::Delete => {
                // Best-effort revoke active OpenSecret managed-host session(s)
                // and local Iroh pairing before destroying the cloud VM.
                if let Some(endpoint_id) = saved.linked_endpoint_id.as_deref() {
                    if let Ok(session) = self.backend.remote_session(&user_id).await
                        && let Ok(sessions) = session.list_sessions().await
                    {
                        for item in sessions {
                            if item.category == "managed_work_host"
                                && item.revoked_at.is_none()
                                && item
                                    .host_public_key
                                    .as_deref()
                                    .is_some_and(|k| k.eq_ignore_ascii_case(endpoint_id))
                                && let Ok(sid) = uuid::Uuid::parse_str(&item.session_id)
                            {
                                let _ = session.revoke_managed_host(sid).await;
                            }
                        }
                    }
                    let _ = self
                        .remote
                        .dispatch(Request {
                            id: 0,
                            method: "remote_revoke".to_owned(),
                            send_id: None,
                            params: serde_json::json!([endpoint_id]),
                        })
                        .await;
                }
                provider.delete_resource(&req.resource_key).await?;
                let _ = store.delete_sandbox_provider_resource(
                    account,
                    req.provider_kind,
                    &req.resource_key,
                );
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: None,
                    computer: None,
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn authorize_and_pair_guest(
        &self,
        provider: &ExeDevProvider,
        session: &Arc<maple_agent::maple_api::MapleApiSession>,
        user_id: &str,
        account: AccountId,
        resource_key: &str,
        display_name: &str,
        api_url: Option<&str>,
        pair_controller: bool,
    ) -> Result<String, String> {
        let phase1_script = build_prepare_managed_auth_script(user_id, display_name, api_url)?;
        let phase1_out = provider
            .exec_guest(resource_key, &phase1_script, AUTH_PHASE_TIMEOUT)
            .await?;
        if phase1_out.exit_code != 0 {
            return Err(format!(
                "Could not prepare managed-host authorization inside cloud computer (exit {}): {}",
                phase1_out.exit_code,
                summarize_stderr(&phase1_out.stderr, &phase1_out.stdout)
            ));
        }
        let phase1: Phase1Output = parse_last_json_line(&phase1_out.stdout).map_err(|error| {
            format!("Invalid managed-host authorization response from guest: {error}")
        })?;
        if !phase1.ready.proof_algorithm.eq_ignore_ascii_case("ed25519") {
            return Err(format!(
                "Unsupported managed-host proof algorithm: {}",
                phase1.ready.proof_algorithm
            ));
        }

        let grant = session
            .create_managed_host_grant(ManagedHostGrantRequest {
                target_session_id: phase1.ready.session_id,
                target_request_id: phase1.ready.request_id,
                host_public_key: phase1.ready.host_public_key.clone(),
                proof_algorithm: HostProofAlgorithm::Ed25519,
                device_name: Some(display_name.to_owned()),
            })
            .await
            .map_err(|error| format!("Could not mint managed-host grant: {error}"))?;

        let phase2_script = build_deliver_grant_script(
            &phase1.dir,
            grant.grant.as_str(),
            api_url,
            pair_controller,
        )?;
        let phase2_out = provider
            .exec_guest(resource_key, &phase2_script, AUTH_PHASE_TIMEOUT)
            .await?;
        if phase2_out.exit_code != 0 {
            return Err(format!(
                "Could not complete managed-host authorization inside cloud computer (exit {}): {}",
                phase2_out.exit_code,
                summarize_stderr(&phase2_out.stderr, &phase2_out.stdout)
            ));
        }
        let phase2: Phase2Output = parse_last_json_line(&phase2_out.stdout).map_err(|error| {
            format!("Invalid managed-host completion response from guest: {error}")
        })?;
        if !phase2.auth.ok {
            return Err(phase2
                .auth
                .error
                .unwrap_or_else(|| "Guest managed-host authorization failed.".to_owned()));
        }
        let endpoint_id = phase2
            .auth
            .endpoint_id
            .filter(|id| !id.trim().is_empty())
            .unwrap_or(phase1.ready.host_public_key);

        let store = self.database()?;
        let _ = store.set_sandbox_resource_endpoint(
            account,
            SandboxProviderKind::ExeDev,
            resource_key,
            Some(&endpoint_id),
            chrono::Utc::now().timestamp_millis(),
        );

        if pair_controller && let Some(pairing) = phase2.pairing {
            // Retry briefly while the freshly started guest host completes its
            // first device registration and relay lease.
            let mut last_err = None;
            for attempt in 0..4 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                }
                match self
                    .remote
                    .dispatch(Request {
                        id: 0,
                        method: "remote_pair".to_owned(),
                        send_id: None,
                        params: serde_json::json!([endpoint_id, pairing.code]),
                    })
                    .await
                {
                    Ok(_) => {
                        last_err = None;
                        break;
                    }
                    Err(error) => {
                        log::debug!(
                            "Auto-pairing cloud computer attempt {} failed: {error}",
                            attempt + 1
                        );
                        last_err = Some(error);
                    }
                }
            }
            if let Some(error) = last_err {
                return Err(format!(
                    "Cloud computer was authorized, but automatic pairing failed: {error}"
                ));
            }
        }

        Ok(endpoint_id)
    }

    fn build_computer_view(
        row: SandboxProviderResource,
        live: Option<&ProviderResourceSnapshot>,
        active_host_keys: Option<&HashSet<String>>,
    ) -> SandboxComputerView {
        let vm_name = live
            .map(|snap| snap.vm_name.clone())
            .or_else(|| {
                row.metadata
                    .get("vm_name")
                    .and_then(|v| v.as_str())
                    .map(str::to_owned)
            })
            .or_else(|| {
                vm_name_from_resource_key(&row.resource_key)
                    .ok()
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| row.display_name.clone());
        let power_state = live
            .map(|snap| snap.power_state)
            .unwrap_or(ProviderPowerState::Unknown);
        let reauthorize_needed = match (&row.linked_endpoint_id, active_host_keys) {
            (Some(endpoint_id), Some(active)) => {
                !active.contains(&endpoint_id.to_ascii_lowercase())
            }
            _ => false,
        };
        let capabilities = match row.provider_kind {
            SandboxProviderKind::ExeDev => exe_dev_capabilities(),
            SandboxProviderKind::TinfoilBunker => maple_agent::sandbox::ProviderCapabilities {
                supports_pause: false,
                supports_stop: true,
                supports_restart: true,
                supports_upgrade: true,
                requires_owner_unlock: true,
                privacy_tier: maple_agent::sandbox::PrivacyTier::ConfidentialTee,
            },
        };
        SandboxComputerView {
            provider_kind: row.provider_kind,
            capabilities,
            resource_key: row.resource_key,
            display_name: row.display_name,
            vm_name,
            region: live.and_then(|s| s.region.clone()).or(row.region),
            region_display: live
                .and_then(|s| s.region_display.clone())
                .or(row.region_display),
            power_state,
            linked_endpoint_id: row.linked_endpoint_id,
            reauthorize_needed,
            created_ms: row.created_ms,
            updated_ms: row.updated_ms,
        }
    }
}

fn parse_last_json_line<T: for<'de> Deserialize<'de>>(stdout: &str) -> Result<T, String> {
    let line = stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| "Guest returned empty output.".to_owned())?;
    serde_json::from_str(line).map_err(|error| error.to_string())
}

#[cfg(feature = "desktop")]
const STABLE_UPDATE_PUBLIC_KEYS: &[&str] = &[
    "RWSEawHGDqhs8hlPvW08LCDXexMVkxqCtKhorNHTVpgMmYlls07md+mc",
    "RWR3nhVL8nlVmwQBTSKl/dl6a0V3eseG260Be3/aYVb4+K8MgBfyOyN4",
];

#[cfg(feature = "desktop")]
async fn fetch_and_verify_linux_release() -> Result<(String, String), String> {
    let feed_url_str = maple_agent::sandbox::bootstrap::DEFAULT_LINUX_MANIFEST_URL;
    let feed_url = reqwest::Url::parse(feed_url_str)
        .map_err(|e| format!("Invalid Linux update feed URL: {e}"))?;
    if feed_url.scheme() != "https" {
        return Err("Linux update feed URL must use https://.".into());
    }
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| format!("Could not initialize update feed client: {e}"))?;
    let resp = client
        .get(feed_url.clone())
        .header(reqwest::header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|e| format!("Could not fetch Linux guest release manifest: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!(
            "Linux guest release manifest returned HTTP {}.",
            resp.status().as_u16()
        ));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Could not read Linux guest release manifest: {e}"))?;
    let keys: Vec<String> = if crate::profile::UPDATE_PUBLIC_KEYS.is_empty() {
        STABLE_UPDATE_PUBLIC_KEYS
            .iter()
            .map(|k| (*k).to_owned())
            .collect()
    } else {
        crate::profile::UPDATE_PUBLIC_KEYS
            .iter()
            .map(|k| (*k).to_owned())
            .collect()
    };
    let verified = maple_agent_updater::manifest::verify_envelope(&bytes, &feed_url, &keys)
        .map_err(|e| format!("Linux guest release manifest failed signature verification: {e}"))?;
    let artifact = verified
        .artifact(maple_agent_updater::Target::LinuxX86_64)
        .map_err(|e| format!("Verified Linux guest manifest missing linux-x86_64 artifact: {e}"))?;
    let artifact_url = verified
        .artifact_url(maple_agent_updater::Target::LinuxX86_64)
        .map_err(|e| format!("Verified Linux guest manifest has invalid artifact URL: {e}"))?;
    if artifact_url.scheme() != "https" {
        return Err("Verified Linux guest artifact URL must use https://.".into());
    }
    Ok((artifact_url.to_string(), artifact.sha256.clone()))
}

#[cfg(not(feature = "desktop"))]
async fn fetch_and_verify_linux_release() -> Result<(String, String), String> {
    Err("Automatic cloud sandbox provisioning requires the Maple Work desktop build.".into())
}

fn summarize_stderr(stderr: &str, stdout: &str) -> String {
    let source = if !stderr.trim().is_empty() {
        stderr
    } else {
        stdout
    };
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return "no output".to_owned();
    }
    let last_lines: Vec<&str> = trimmed.lines().rev().take(4).collect();
    let joined: String = last_lines.into_iter().rev().collect::<Vec<_>>().join(" | ");
    let mut chars = joined.chars();
    let truncated: String = chars.by_ref().take(280).collect();
    if chars.next().is_some() {
        format!("{truncated}…")
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, extract::State, http::HeaderMap, routing::post};
    use std::sync::Mutex;

    #[derive(Clone, Default)]
    struct MockExeState {
        commands: Arc<Mutex<Vec<String>>>,
        auth_headers: Arc<Mutex<Vec<String>>>,
    }

    async fn mock_exec(
        State(state): State<MockExeState>,
        headers: HeaderMap,
        body: String,
    ) -> axum::Json<serde_json::Value> {
        if let Some(auth) = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
        {
            state.auth_headers.lock().unwrap().push(auth.to_owned());
        }
        let cmd = body.trim().to_owned();
        state.commands.lock().unwrap().push(cmd.clone());

        if cmd == "whoami --json" {
            return axum::Json(serde_json::json!({
                "email": "tester@maple.ai"
            }));
        }
        if cmd == "ls --json" {
            return axum::Json(serde_json::json!({
                "vms": [
                    {"vm_name":"work-box","pool_id":"pool-1","status":"running","region":"us-east","region_display":"US East","tags":["maple-work"]},
                    {"vm_name":"other-vm","pool_id":"pool-1","status":"running","tags":["personal"]}
                ]
            }));
        }
        if cmd.starts_with("pause ") {
            return axum::Json(serde_json::json!({"ok": true}));
        }
        if cmd.starts_with("ssh ") {
            return axum::Json(serde_json::json!({"status": "ready"}));
        }
        if cmd.starts_with("resume ") {
            return axum::Json(serde_json::json!({
                "cold_booted": true
            }));
        }
        if cmd.starts_with("rm ") {
            return axum::Json(serde_json::json!({"ok": true}));
        }
        axum::Json(serde_json::json!({"error": "unexpected command"}))
    }

    async fn spawn_mock_exe() -> (String, MockExeState, tokio::task::JoinHandle<()>) {
        let state = MockExeState::default();
        let app = Router::new()
            .route("/exec", post(mock_exec))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        (format!("http://{addr}/exec"), state, handle)
    }

    #[tokio::test]
    async fn manager_exe0_lifecycle_persists_credentials_filters_list_and_runs_actions() {
        let (exec_url, mock_state, server_handle) = spawn_mock_exe().await;
        let temp = tempfile::tempdir().unwrap();
        let backend = Arc::new(LocalBackend::isolated_for_test(temp.path()));
        let store = backend.store().unwrap().clone();
        let account = store.upsert_account("user-sandbox-1", 1000).unwrap();
        let tokens = maple_agent::store::records::CredentialTokens {
            access_token: maple_agent::store::records::SecretString::new("acc".into()),
            refresh_token: Some(maple_agent::store::records::SecretString::new("ref".into())),
        };
        store
            .replace_credentials(
                None,
                account,
                backend.remote_api_url(),
                "sess-1",
                1,
                &tokens,
                1000,
            )
            .unwrap();
        let _ = backend.validate_persisted_auth().await;
        let (events, _) = tokio::sync::broadcast::channel(16);
        let receipts = Arc::new(crate::host::receipts::Receipts::new(Arc::clone(&store)));
        let remote = RemoteManager::new(Arc::clone(&backend), events, receipts);
        let manager = Arc::new(Manager::new(backend, remote).with_exe_exec_url(exec_url));

        // 1. Generate exe0 keypair — public key returned, secret stays in SQLite,
        //    not yet reported as connected until verified against exe.dev.
        let status = manager.exe_init_key(false).unwrap();
        assert!(!status.connected);
        assert_eq!(status.auth_mode.as_deref(), Some("exe0_key"));
        assert!(
            status
                .setup_public_key
                .as_deref()
                .is_some_and(|pk| pk.starts_with("ssh-ed25519 "))
        );

        // 2. Verify provider sends Bearer exe0.<sshsig>, marks verified, and parses account label.
        let verified = manager
            .verify_provider(SandboxProviderKind::ExeDev)
            .await
            .unwrap();
        assert!(verified.connected);
        assert_eq!(verified.account_label.as_deref(), Some("tester@maple.ai"));
        assert!(
            mock_state
                .auth_headers
                .lock()
                .unwrap()
                .iter()
                .any(|h| h.starts_with("Bearer exe0."))
        );

        // 3. List filters to `maple-work` tag, persists into SQLite, and preserves account_label.
        let listed = manager.list().await.unwrap();
        assert_eq!(
            listed.providers[0].account_label.as_deref(),
            Some("tester@maple.ai")
        );
        assert_eq!(listed.computers.len(), 1);
        assert_eq!(listed.computers[0].resource_key, "pool-1:work-box");
        assert_eq!(
            listed.computers[0].region_display.as_deref(),
            Some("US East")
        );
        assert_eq!(listed.computers[0].power_state, ProviderPowerState::Running);

        // Unknown resource_key must be refused before issuing provider mutations.
        assert!(
            manager
                .action(SandboxActionRequest {
                    provider_kind: SandboxProviderKind::ExeDev,
                    resource_key: "pool-1:unknown-vm".into(),
                    action: SandboxAction::Delete,
                })
                .await
                .is_err()
        );

        // 4. Pause, Resume (cold_booted), and Delete round-trip cleanly.
        manager
            .action(SandboxActionRequest {
                provider_kind: SandboxProviderKind::ExeDev,
                resource_key: "pool-1:work-box".into(),
                action: SandboxAction::Pause,
            })
            .await
            .unwrap();
        let resumed = manager
            .action(SandboxActionRequest {
                provider_kind: SandboxProviderKind::ExeDev,
                resource_key: "pool-1:work-box".into(),
                action: SandboxAction::Resume,
            })
            .await
            .unwrap();
        assert_eq!(resumed.cold_booted, Some(true));

        manager
            .action(SandboxActionRequest {
                provider_kind: SandboxProviderKind::ExeDev,
                resource_key: "pool-1:work-box".into(),
                action: SandboxAction::Delete,
            })
            .await
            .unwrap();
        assert!(
            store
                .list_sandbox_provider_resources(account, None)
                .unwrap()
                .is_empty()
        );

        // 5. Disconnect removes saved provider credentials.
        let disconnected = manager
            .disconnect_provider(SandboxProviderKind::ExeDev)
            .unwrap();
        assert!(!disconnected.connected);
        assert!(
            store
                .sandbox_provider_credentials(account, SandboxProviderKind::ExeDev)
                .unwrap()
                .is_none()
        );

        server_handle.abort();
    }

    #[test]
    fn summarize_stderr_truncates_multibyte_utf8_safely() {
        let systemd_err = format!("{}● ‘maple-work-host.service’ failed…", "a".repeat(279));
        let summary = summarize_stderr(&systemd_err, "");
        assert!(summary.ends_with('…'));
        assert_eq!(summary.chars().count(), 281);
    }

    /// Full live end-to-end Dev qualification against `https://exe.dev/exec`
    /// and Dev OpenSecret (`https://enclave.secretgpt.ai`).
    ///
    /// Requires compiling with `MAPLE_RELEASE_PROFILE=dev` and
    /// `VITE_OPEN_SECRET_PCR_ENVIRONMENT=development` and supplying:
    /// - `EXEDEV_API_KEY` (via secretspec / BWS)
    /// - `DEV_TEST_EMAIL`, `DEV_TEST_PASSWORD` (via secretspec / BWS)
    /// - `MAPLE_QUAL_ARTIFACT_URL` (short-lived pre-signed HTTPS URL to CI
    ///   `maple-agent-dev-linux-x86_64-unsigned` zip)
    #[tokio::test]
    #[ignore = "live Dev qualification against exe.dev and enclave.secretgpt.ai"]
    async fn live_dev_exedev_full_lifecycle() {
        let exe_token = std::env::var("EXEDEV_API_KEY").expect("EXEDEV_API_KEY env var");
        let email = std::env::var("DEV_TEST_EMAIL").expect("DEV_TEST_EMAIL env var");
        let password = std::env::var("DEV_TEST_PASSWORD").expect("DEV_TEST_PASSWORD env var");
        let artifact_url =
            std::env::var("MAPLE_QUAL_ARTIFACT_URL").expect("MAPLE_QUAL_ARTIFACT_URL env var");
        let api_url = std::env::var("MAPLE_API_URL")
            .unwrap_or_else(|_| "https://enclave.secretgpt.ai".to_owned());

        let temp = tempfile::tempdir().unwrap();
        let backend = Arc::new(LocalBackend::isolated_for_test_with_api_url(
            temp.path(),
            api_url.clone(),
        ));
        let store = backend.store().unwrap().clone();
        let (events, _) = tokio::sync::broadcast::channel(64);
        let receipts = Arc::new(crate::host::receipts::Receipts::new(Arc::clone(&store)));
        let remote = RemoteManager::new(Arc::clone(&backend), events, receipts);
        let manager = Arc::new(Manager::new(Arc::clone(&backend), Arc::clone(&remote)));

        // Step 1: Sign in controller against live Dev Nitro OpenSecret.
        let login_snap = backend
            .login(email, password)
            .await
            .expect("Dev OpenSecret login failed");
        let user_id = login_snap.user_id.clone();
        eprintln!("[qual 1/9] Controller signed in to Dev OpenSecret");

        // Step 2: Save and verify exe.dev token via SandboxManager.
        let provider_status = manager
            .exe_save_token(&exe_token)
            .await
            .expect("exe_save_token failed");
        assert!(provider_status.connected);
        eprintln!(
            "[qual 2/9] exe.dev verified (mode={:?}, label={:?})",
            provider_status.auth_mode, provider_status.account_label
        );

        let cred = ExeDevCredential::from_exe1_token(&exe_token).unwrap();
        let provider = ExeDevProvider::new(cred).unwrap();

        let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
        let vm_name = format!("m2-dev-qual-{suffix}");
        let snap = provider
            .create_resource(Some(&vm_name))
            .await
            .expect("create_resource failed");
        let resource_key = snap.resource_key.clone();
        eprintln!(
            "[qual 3/9] Provisioned exe.dev VM resource_key={resource_key} region={:?}",
            snap.region_display
        );

        // Run the rest inside an async block so we ALWAYS destroy the VM in cleanup.
        let body_result: Result<(), String> = async {
            provider
                .wait_for_ssh_ready(&resource_key, Duration::from_secs(90))
                .await?;
            // Stage the CI-built Dev Linux x86_64 bundle + systemd unit.
            let stage_script = format!(
                r#"set -euo pipefail
WORK="$(mktemp -d /tmp/maple-qual-XXXXXX)"
trap 'rm -rf "$WORK"' EXIT
curl -fsSL {url} -o "$WORK/bundle.zip"
python3 -c 'import zipfile,sys; zipfile.ZipFile(sys.argv[1]).extractall(sys.argv[2])' "$WORK/bundle.zip" "$WORK/unpacked"
cd "$WORK/unpacked"
sha256sum -c SHA256SUMS
TAR="$(ls maple-agent-dev-*-linux-x86_64.tar.gz | head -n 1)"
ROOT="$HOME/.local/share/maple-work"
mkdir -p "$ROOT/releases"
STAGE="$(mktemp -d "$ROOT/releases/.stage-XXXXXX")"
tar -xzf "$TAR" -C "$STAGE"
APPRUN="$(find "$STAGE" -maxdepth 3 -name AppRun -type f | head -n 1)"
test -n "$APPRUN"
chmod +x "$APPRUN"
RELEASE_DIR="$(dirname "$APPRUN")"
ln -sfn "$RELEASE_DIR" "$ROOT/current"
USER_NAME="$(id -un)"
HOME_DIR="$HOME"
sudo tee /etc/systemd/system/maple-work-host.service >/dev/null <<UNIT
[Unit]
Description=Maple Work Managed Host
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=$USER_NAME
WorkingDirectory=$HOME_DIR
Environment="HOME=$HOME_DIR"
Environment="XDG_DATA_HOME=$HOME_DIR/.local/share"
Environment="MAPLE_API_URL={api}"
ExecStart=$HOME_DIR/.local/share/maple-work/current/AppRun host serve
ExecStop=$HOME_DIR/.local/share/maple-work/current/AppRun host stop
Restart=on-failure
RestartSec=3
TimeoutStopSec=30

[Install]
WantedBy=multi-user.target
UNIT
sudo systemctl daemon-reload
"$ROOT/current/AppRun" --version
"$ROOT/current/AppRun" --build-info
"#,
                url = maple_agent::sandbox::bootstrap::shell_quote(&artifact_url),
                api = api_url,
            );
            let out = provider
                .exec_guest(&resource_key, &stage_script, Duration::from_secs(180))
                .await?;
            if out.exit_code != 0 {
                return Err(format!(
                    "stage bundle failed (exit {}): stderr={} stdout={}",
                    out.exit_code, out.stderr, out.stdout
                ));
            }
            eprintln!("[qual 4/9] Staged CI Dev Linux bundle & systemd unit on VM");

            // Discover VM via SandboxManager::list (persists into SQLite).
            let listed = manager.list().await?;
            let found = listed
                .computers
                .iter()
                .find(|c| c.resource_key == resource_key)
                .ok_or_else(|| "VM missing from SandboxManager::list".to_owned())?;
            if found.power_state != ProviderPowerState::Running {
                return Err(format!("Expected Running, got {:?}", found.power_state));
            }

            // Step 5: Two-phase managed-host PoP auth + systemd start + auto CPace pair!
            let auth_res = manager
                .action(SandboxActionRequest {
                    provider_kind: SandboxProviderKind::ExeDev,
                    resource_key: resource_key.clone(),
                    action: SandboxAction::Reauthorize,
                })
                .await?;
            let endpoint_id = auth_res
                .computer
                .as_ref()
                .and_then(|c| c.linked_endpoint_id.clone())
                .ok_or_else(|| "Reauthorize did not link endpoint_id".to_owned())?;
            eprintln!(
                "[qual 5/9] Managed-host Ed25519 PoP auth + systemd + CPace pairing succeeded (endpoint={}…)",
                &endpoint_id[..12]
            );

            // Verify live encrypted Iroh connection to the exe.dev guest!
            let peer_info = remote
                .dispatch(Request {
                    id: 1,
                    method: "remote_peer_info".to_owned(),
                    send_id: None,
                    params: serde_json::json!([user_id, endpoint_id]),
                })
                .await?;
            eprintln!("[qual 5b/9] Live Iroh remote_peer_info succeeded: {peer_info}");

            // Check managed_work_host session appears in GET /v1/sessions.
            let session = backend.remote_session(&user_id).await?;
            let sessions = session
                .list_sessions()
                .await
                .map_err(|e| format!("list_sessions failed: {e}"))?;
            let managed_session = sessions
                .iter()
                .find(|s| {
                    s.category == "managed_work_host"
                        && s.revoked_at.is_none()
                        && s.host_public_key
                            .as_deref()
                            .is_some_and(|k| k.eq_ignore_ascii_case(&endpoint_id))
                })
                .ok_or_else(|| "managed_work_host session missing from /v1/sessions".to_owned())?;
            let managed_sid = uuid::Uuid::parse_str(&managed_session.session_id)
                .map_err(|e| format!("Invalid session_id: {e}"))?;
            let listed_after_auth = manager.list().await?;
            let c_auth = listed_after_auth
                .computers
                .iter()
                .find(|c| c.resource_key == resource_key)
                .ok_or("VM missing after auth")?;
            if c_auth.reauthorize_needed {
                return Err("Expected reauthorize_needed == false after auth".into());
            }

            // Step 6: Pause -> Resume -> live Iroh reconnect.
            manager
                .action(SandboxActionRequest {
                    provider_kind: SandboxProviderKind::ExeDev,
                    resource_key: resource_key.clone(),
                    action: SandboxAction::Pause,
                })
                .await?;
            let resumed = manager
                .action(SandboxActionRequest {
                    provider_kind: SandboxProviderKind::ExeDev,
                    resource_key: resource_key.clone(),
                    action: SandboxAction::Resume,
                })
                .await?;
            // Wait briefly for guest Iroh relay lease after resume.
            let mut resumed_ok = Err("resume reconnect not attempted".to_owned());
            for attempt in 0..8 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                resumed_ok = remote
                    .dispatch(Request {
                        id: 2,
                        method: "remote_peer_info".to_owned(),
                        send_id: None,
                        params: serde_json::json!([user_id, endpoint_id]),
                    })
                    .await;
                if resumed_ok.is_ok() {
                    break;
                }
            }
            resumed_ok?;
            eprintln!(
                "[qual 6/9] Pause -> Resume (cold_booted={:?}) -> live Iroh reconnect succeeded",
                resumed.cold_booted
            );

            // Step 7: Graceful Restart -> systemd cold-boot restore of managed_work_host PoP creds -> live Iroh reconnect!
            manager
                .action(SandboxActionRequest {
                    provider_kind: SandboxProviderKind::ExeDev,
                    resource_key: resource_key.clone(),
                    action: SandboxAction::Restart,
                })
                .await?;
            let mut restart_ok = Err("restart reconnect not attempted".to_owned());
            for attempt in 0..10 {
                if attempt > 0 {
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                restart_ok = remote
                    .dispatch(Request {
                        id: 3,
                        method: "remote_peer_info".to_owned(),
                        send_id: None,
                        params: serde_json::json!([user_id, endpoint_id]),
                    })
                    .await;
                if restart_ok.is_ok() {
                    break;
                }
            }
            restart_ok?;
            eprintln!("[qual 7/9] Graceful Restart -> systemd boot + ManagedWorkHost restore -> live Iroh reconnect succeeded");

            // Step 8: Revoke managed-host session -> reauthorize_needed == true -> in-place Reauthorize!
            session
                .revoke_session(managed_sid)
                .await
                .map_err(|e| format!("revoke_session failed: {e}"))?;
            let listed_revoked = manager.list().await?;
            let c_revoked = listed_revoked
                .computers
                .iter()
                .find(|c| c.resource_key == resource_key)
                .ok_or("VM missing after revoke")?;
            if !c_revoked.reauthorize_needed {
                return Err("Expected reauthorize_needed == true after revoking managed-host session".into());
            }
            let reauth = manager
                .action(SandboxActionRequest {
                    provider_kind: SandboxProviderKind::ExeDev,
                    resource_key: resource_key.clone(),
                    action: SandboxAction::Reauthorize,
                })
                .await?;
            let reauth_ep = reauth
                .computer
                .as_ref()
                .and_then(|c| c.linked_endpoint_id.clone())
                .ok_or("Missing endpoint_id after reauthorize")?;
            if reauth_ep != endpoint_id {
                return Err(format!(
                    "In-place reauthorize changed endpoint_id ({endpoint_id} -> {reauth_ep})"
                ));
            }
            let listed_reauthed = manager.list().await?;
            let c_reauthed = listed_reauthed
                .computers
                .iter()
                .find(|c| c.resource_key == resource_key)
                .ok_or("VM missing after reauthorize")?;
            if c_reauthed.reauthorize_needed {
                return Err("Expected reauthorize_needed == false after reauthorize".into());
            }
            eprintln!("[qual 8/9] Revoke -> reauthorize_needed=true -> in-place Reauthorize (same endpoint) succeeded");

            Ok(())
        }
        .await;

        // Step 9: Unconditional teardown (Delete via SandboxManager + fallback provider rm).
        let delete_res = manager
            .action(SandboxActionRequest {
                provider_kind: SandboxProviderKind::ExeDev,
                resource_key: resource_key.clone(),
                action: SandboxAction::Delete,
            })
            .await;
        if delete_res.is_err() {
            let _ = provider.delete_resource(&resource_key).await;
        }
        let _ = backend.logout_and_clear(&user_id).await;
        remote.shutdown().await;

        // Verify zero leftover maple-work VMs matching our test VM.
        let remaining = provider.list_resources().await.unwrap_or_default();
        assert!(
            !remaining.iter().any(|r| r.resource_key == resource_key),
            "Test VM {resource_key} was not cleaned up!"
        );
        eprintln!(
            "[qual 9/9] Delete & clean teardown verified (remaining maple-work VMs: {})",
            remaining.len()
        );

        body_result.expect("Live Dev exe.dev qualification failed");
        delete_res.expect("SandboxManager Delete failed");
    }
}
