//! Controller-scoped cloud sandbox orchestration (`exe.dev` in M2; Tinfoil
//! standalone Bunkers in M3).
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
    BootstrapConfig, GuestLayout, build_deliver_grant_script_with_layout,
    build_ensure_unit_and_start_script, build_graceful_drain_script, build_install_script,
    build_prepare_managed_auth_script_with_layout, build_reconcile_units_script,
    build_restart_host_service_script_with_layout,
};
use maple_agent::sandbox::exe_dev::{
    ExeDevCredential, ExeDevProvider, SECURITY_SETTINGS_URL, exe_dev_capabilities,
    vm_name_from_resource_key,
};
use maple_agent::sandbox::oauth::{
    CallbackOutcome, LoopbackOAuthListener, PkcePair, ProviderOAuthConfig,
    configured_tinfoil_oauth_client_id_for_profile, exchange_authorization_code,
    fetch_auth_context, now_unix_ms, revoke_oauth_token,
};
use maple_agent::sandbox::recovery::{
    RecoveredBunkerEntry, TinfoilRecoveryPayload, decrypt_recovery_bundle, encrypt_recovery_bundle,
};
use maple_agent::sandbox::tinfoil::{
    CredentialPersistHook, DEFAULT_CONTROLPLANE_URL, TINFOIL_CONSOLE_URL, TinfoilAuth,
    TinfoilBunkerMetadata, TinfoilCredential, TinfoilProvider, tinfoil_capabilities,
};
use maple_agent::sandbox::{
    ProviderPowerState, ProviderResourceSnapshot, SandboxComputerView, SandboxProvider,
    SandboxProviderKind, SandboxProviderStatus,
};
use maple_agent::store::AccountId;
use maple_agent::store::records::{SandboxProviderResource, SandboxResourceUpsert};
use maple_sdk::{HostProofAlgorithm, ManagedHostGrantRequest};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroize;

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
    Start,
    Stop,
    Unlock,
    Pause,
    Resume,
    Restart,
    Upgrade,
    Reauthorize,
    Delete,
}

/// Encrypted 4-item Tinfoil recovery export payload returned over IPC.
/// Contains only Argon2id + XChaCha20-Poly1305 ciphertext — never raw keys.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TinfoilRecoveryExportResponse {
    pub bundle_json: String,
    pub bunker_count: usize,
}

/// Result of importing a 4-item encrypted Tinfoil recovery bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TinfoilRecoveryImportResponse {
    pub imported_bunkers: usize,
    pub owner_key_restored: bool,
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
    #[cfg(test)]
    tinfoil_api_url_override: Option<String>,
}

impl Manager {
    pub fn new(backend: Arc<LocalBackend>, remote: Arc<RemoteManager>) -> Self {
        Self {
            backend,
            remote,
            #[cfg(test)]
            exe_exec_url_override: None,
            #[cfg(test)]
            tinfoil_api_url_override: None,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_exe_exec_url(mut self, exec_url: String) -> Self {
        self.exe_exec_url_override = Some(exec_url);
        self
    }

    #[cfg(test)]
    pub(crate) fn with_tinfoil_api_url(mut self, api_url: String) -> Self {
        self.tinfoil_api_url_override = Some(api_url);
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

    fn build_tinfoil_provider_with_cas(
        &self,
        account: AccountId,
        credential: TinfoilCredential,
        cas: Option<(String, i64)>,
    ) -> Result<TinfoilProvider, String> {
        let store = self.database()?;
        let cas_state = Arc::new(std::sync::Mutex::new(cas));
        let hook: CredentialPersistHook = Arc::new(move |updated| {
            let Ok(payload) = updated.to_secret_payload() else {
                return;
            };
            let mut guard = match cas_state.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            let now_ms = chrono::Utc::now().timestamp_millis();
            if let Some((generation, rev)) = guard.clone() {
                match store.rotate_sandbox_provider_credentials(
                    account,
                    SandboxProviderKind::TinfoilBunker,
                    &generation,
                    rev,
                    payload,
                    now_ms,
                ) {
                    Ok(saved) => *guard = Some((saved.generation, saved.revision)),
                    Err(error) => {
                        log::warn!(
                            "Skipped stale Tinfoil credential persistence due to CAS conflict: {error}"
                        );
                    }
                }
            }
        });
        #[cfg(test)]
        if let Some(url) = &self.tinfoil_api_url_override {
            return TinfoilProvider::with_base_url(credential, url.clone(), Some(hook));
        }
        TinfoilProvider::with_base_url(credential, DEFAULT_CONTROLPLANE_URL, Some(hook))
    }

    fn load_tinfoil_credential_record(
        &self,
        account: AccountId,
    ) -> Result<Option<(TinfoilCredential, String, i64)>, String> {
        let store = self.database()?;
        let Some(stored) = store
            .sandbox_provider_credentials(account, SandboxProviderKind::TinfoilBunker)
            .map_err(|error| format!("Could not read Tinfoil credentials: {error}"))?
        else {
            return Ok(None);
        };
        let cred = TinfoilCredential::from_secret_payload(&stored.payload)?;
        Ok(Some((cred, stored.generation, stored.revision)))
    }

    fn load_tinfoil_credential(
        &self,
        account: AccountId,
    ) -> Result<Option<TinfoilCredential>, String> {
        Ok(self
            .load_tinfoil_credential_record(account)?
            .map(|(cred, _, _)| cred))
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
            oauth_available: false,
        }
    }

    fn tinfoil_status_from_cred(
        cred: Option<&TinfoilCredential>,
        account_label_override: Option<String>,
    ) -> SandboxProviderStatus {
        let account_label =
            account_label_override.or_else(|| cred.and_then(|c| c.account_label.clone()));
        SandboxProviderStatus {
            provider_kind: SandboxProviderKind::TinfoilBunker,
            capabilities: tinfoil_capabilities(),
            connected: cred.is_some_and(TinfoilCredential::is_connected),
            auth_mode: cred.and_then(|c| c.auth_mode_label().map(str::to_owned)),
            account_label,
            setup_public_key: cred.map(|c| c.owner_public_key.clone()),
            setup_url: Some(TINFOIL_CONSOLE_URL.to_owned()),
            oauth_available: true,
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
            "sandbox_tinfoil_save_api_key" => {
                let (raw_key,): (String,) = serde_json::from_value(request.params)
                    .map_err(|_| "Invalid Tinfoil API key request.".to_owned())?;
                encode(self.tinfoil_save_api_key(&raw_key).await?)
            }
            "sandbox_tinfoil_oauth_start" => encode(self.tinfoil_oauth_start().await?),
            "sandbox_tinfoil_oauth_cancel" => {
                self.backend.cancel_sandbox_oauth();
                encode(true)
            }
            "sandbox_tinfoil_export_recovery" => {
                let (passphrase,): (String,) = serde_json::from_value(request.params)
                    .map_err(|_| "Invalid Tinfoil recovery export request.".to_owned())?;
                encode(self.tinfoil_export_recovery(&passphrase)?)
            }
            "sandbox_tinfoil_import_recovery" => {
                let (bundle_json, passphrase): (String, String) =
                    serde_json::from_value(request.params)
                        .map_err(|_| "Invalid Tinfoil recovery import request.".to_owned())?;
                encode(
                    self.tinfoil_import_recovery(&bundle_json, &passphrase)
                        .await?,
                )
            }
            "sandbox_provider_verify" => {
                let (kind,): (SandboxProviderKind,) = serde_json::from_value(request.params)
                    .map_err(|_| "Invalid provider verification request.".to_owned())?;
                encode(self.verify_provider(kind).await?)
            }
            "sandbox_provider_disconnect" => {
                let (kind,): (SandboxProviderKind,) = serde_json::from_value(request.params)
                    .map_err(|_| "Invalid provider disconnect request.".to_owned())?;
                encode(self.disconnect_provider(kind).await?)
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
        let tinfoil_cred = self.load_tinfoil_credential(account)?;
        Ok(vec![
            Self::exe_status_from_cred(exe_cred.as_ref(), None),
            Self::tinfoil_status_from_cred(tinfoil_cred.as_ref(), None),
        ])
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

    async fn revoke_tinfoil_auth_best_effort(auth: &TinfoilAuth) {
        let Ok(http) = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("maple-work/sandbox")
            .build()
        else {
            return;
        };
        match auth {
            TinfoilAuth::BunkerOAuth {
                access_token,
                client_id,
                ..
            } if !client_id.is_empty() && !access_token.is_empty() => {
                let config = ProviderOAuthConfig::tinfoil(client_id.clone());
                let _ = revoke_oauth_token(&http, &config, access_token).await;
            }
            TinfoilAuth::ClerkOAuth {
                refresh_token,
                access_token,
                client_id,
                issuer,
                ..
            } if !client_id.is_empty() => {
                let config =
                    ProviderOAuthConfig::tinfoil_clerk_legacy(issuer.clone(), client_id.clone());
                let tok = refresh_token.as_deref().unwrap_or(access_token.as_str());
                if !tok.is_empty() {
                    let _ = revoke_oauth_token(&http, &config, tok).await;
                }
            }
            _ => {}
        }
    }

    pub async fn tinfoil_save_api_key(
        &self,
        raw_key: &str,
    ) -> Result<SandboxProviderStatus, String> {
        // Cancel any in-flight browser OAuth attempt so a late callback cannot overwrite this key.
        self.backend.cancel_sandbox_oauth();
        let (_user_id, account) = self.current_account()?;
        let existing = self.load_tinfoil_credential(account)?;
        let previous_auth = existing.as_ref().and_then(|c| c.auth.clone());
        let cred = TinfoilCredential::new_admin_api_key(
            raw_key,
            existing.as_ref().map(|c| c.owner_ed25519_seed),
            existing.as_ref().and_then(|c| c.registry_id.clone()),
        )?;
        let provider = self.build_tinfoil_provider_with_cas(account, cred, None)?;
        let label = provider.verify_credentials().await?;
        let verified_cred = provider.credential_snapshot().await;
        let payload = verified_cred.to_secret_payload()?;
        let store = self.database()?;
        store
            .save_sandbox_provider_credentials(
                account,
                SandboxProviderKind::TinfoilBunker,
                payload,
                chrono::Utc::now().timestamp_millis(),
            )
            .map_err(|error| format!("Could not save Tinfoil API key: {error}"))?;
        if let Some(prev) = previous_auth.as_ref() {
            Self::revoke_tinfoil_auth_best_effort(prev).await;
        }
        Ok(Self::tinfoil_status_from_cred(
            Some(&verified_cred),
            Some(label),
        ))
    }

    pub async fn tinfoil_oauth_start(&self) -> Result<SandboxProviderStatus, String> {
        let (start_user_id, start_account) = self.current_account()?;
        let (attempt_epoch, mut cancel_rx) = self.backend.begin_sandbox_oauth_attempt();
        let initial_record = self.load_tinfoil_credential_record(start_account)?;
        let initial_gen_rev = initial_record
            .as_ref()
            .map(|(_, generation, rev)| (generation.clone(), *rev));
        let initial_cred = initial_record.map(|(cred, _, _)| cred);

        let allow_env_overrides = crate::profile::PROFILE != "prod";
        let client_id = configured_tinfoil_oauth_client_id_for_profile(allow_env_overrides);
        let config =
            ProviderOAuthConfig::tinfoil_for_profile(client_id.clone(), allow_env_overrides);
        let pkce = PkcePair::generate()?;
        let listener = LoopbackOAuthListener::bind(&config.callback_path, config.fixed_port)?;
        let redirect_uri = listener.redirect_uri();
        let auth_url = listener.build_authorize_url(&config, &pkce)?;
        if webbrowser::open(&auth_url).is_err() {
            return Err("Could not open your browser for Tinfoil sign-in.".into());
        }

        let outcome = listener
            .wait_for_callback_until(async {
                while *cancel_rx.borrow_and_update() == attempt_epoch {
                    if cancel_rx.changed().await.is_err() {
                        break;
                    }
                }
            })
            .await?;
        let (code, responder) = match outcome {
            CallbackOutcome::Code { code, responder } => (code, responder),
            CallbackOutcome::Error { error, responder } => {
                responder
                    .finish_error(
                        "Tinfoil sign-in cancelled",
                        "Return to Maple Work to try again.",
                    )
                    .await;
                return Err(format!("Tinfoil sign-in was not completed: {error}"));
            }
        };

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("maple-work/sandbox")
            .build()
            .map_err(|e| format!("Could not initialize OAuth HTTP client: {e}"))?;
        let tokens = match exchange_authorization_code(
            &http,
            &config,
            &code,
            &redirect_uri,
            pkce.verifier(),
        )
        .await
        {
            Ok(t) => t,
            Err(err) => {
                responder
                    .finish_error(
                        "Tinfoil sign-in failed",
                        "Return to Maple Work to try again.",
                    )
                    .await;
                return Err(err);
            }
        };

        let auth_context = fetch_auth_context(&http, &config, &tokens.access_token)
            .await
            .ok();
        let expires_at_ms = tokens
            .expires_in
            .map(|secs| now_unix_ms() + (secs as i64) * 1000)
            .unwrap_or(0);

        let cred = TinfoilCredential::new_bunker_oauth(
            tokens.access_token.clone(),
            expires_at_ms,
            client_id.clone(),
            auth_context.as_ref(),
            initial_cred.as_ref().map(|c| c.owner_ed25519_seed),
            initial_cred.as_ref().and_then(|c| c.registry_id.clone()),
        )?;
        let provider = self.build_tinfoil_provider_with_cas(start_account, cred, None)?;
        let label = match provider.verify_credentials().await {
            Ok(label) => label,
            Err(err) => {
                let _ = revoke_oauth_token(&http, &config, &tokens.access_token).await;
                responder
                    .finish_error(
                        "Tinfoil verification failed",
                        "Return to Maple Work to try again.",
                    )
                    .await;
                return Err(err);
            }
        };

        // Re-verify session, cancellation, and credential generation before persisting so
        // stale callbacks can never restore disconnected credentials, cross accounts, or
        // overwrite a concurrent recovery import.
        let still_active = *cancel_rx.borrow() == attempt_epoch
            && self
                .current_account()
                .ok()
                .is_some_and(|(uid, acc)| uid == start_user_id && acc == start_account);
        if !still_active {
            let _ = revoke_oauth_token(&http, &config, &tokens.access_token).await;
            responder
                .finish_error(
                    "Tinfoil sign-in cancelled",
                    "This sign-in request is no longer active. Return to Maple Work to try again.",
                )
                .await;
            return Err("Tinfoil sign-in was cancelled.".into());
        }

        let verified_cred = provider.credential_snapshot().await;
        let payload = verified_cred.to_secret_payload()?;
        let store = self.database()?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let persist_result = match initial_gen_rev {
            Some((expected_gen, expected_rev)) => store
                .rotate_sandbox_provider_credentials(
                    start_account,
                    SandboxProviderKind::TinfoilBunker,
                    &expected_gen,
                    expected_rev,
                    payload,
                    now_ms,
                )
                .map(|_| ())
                .map_err(|error| format!("Tinfoil credentials changed during sign-in ({error}).")),
            None => {
                if self
                    .load_tinfoil_credential_record(start_account)?
                    .is_some()
                {
                    Err("Tinfoil credentials changed during sign-in.".to_owned())
                } else {
                    store
                        .save_sandbox_provider_credentials(
                            start_account,
                            SandboxProviderKind::TinfoilBunker,
                            payload,
                            now_ms,
                        )
                        .map(|_| ())
                        .map_err(|error| format!("Could not save Tinfoil OAuth session: {error}"))
                }
            }
        };
        if let Err(err) = persist_result {
            let _ = revoke_oauth_token(&http, &config, &tokens.access_token).await;
            responder
                .finish_error(
                    "Tinfoil sign-in cancelled",
                    "Tinfoil settings changed while signing in. Return to Maple Work to try again.",
                )
                .await;
            return Err(err);
        }

        responder
            .finish_ok(
                "Tinfoil connected",
                "You can close this tab and return to Maple Work.",
            )
            .await;

        // Best-effort revoke superseded OAuth grants (legacy Clerk OAuth, or a previous
        // BunkerOAuth token from a different client/user/org that Tinfoil did not replace).
        if let Some(prev_auth) = initial_cred.as_ref().and_then(|c| c.auth.as_ref()) {
            let should_revoke_prev = match (prev_auth, verified_cred.auth.as_ref()) {
                (TinfoilAuth::ClerkOAuth { .. }, _) => true,
                (
                    TinfoilAuth::BunkerOAuth {
                        access_token: old_tok,
                        client_id: old_cid,
                        user_id: old_uid,
                        organization_id: old_org,
                        ..
                    },
                    Some(TinfoilAuth::BunkerOAuth {
                        access_token: new_tok,
                        client_id: new_cid,
                        user_id: new_uid,
                        organization_id: new_org,
                        ..
                    }),
                ) => {
                    old_tok != new_tok
                        && (old_cid != new_cid || old_uid != new_uid || old_org != new_org)
                }
                _ => false,
            };
            if should_revoke_prev {
                Self::revoke_tinfoil_auth_best_effort(prev_auth).await;
            }
        }

        Ok(Self::tinfoil_status_from_cred(
            Some(&verified_cred),
            Some(label),
        ))
    }

    pub fn tinfoil_export_recovery(
        &self,
        passphrase: &str,
    ) -> Result<TinfoilRecoveryExportResponse, String> {
        let (_user_id, account) = self.current_account()?;
        let cred = self
            .load_tinfoil_credential(account)?
            .ok_or_else(|| "Connect Tinfoil before exporting a recovery bundle.".to_owned())?;
        let store = self.database()?;
        let rows = store
            .list_sandbox_provider_resources(account, Some(SandboxProviderKind::TinfoilBunker))
            .map_err(|e| format!("Could not read saved Tinfoil Bunkers: {e}"))?;

        let mut bunkers = Vec::new();
        for row in rows {
            let Some(secret_arr) = row
                .secret_blob
                .as_ref()
                .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
            else {
                continue;
            };
            let meta: TinfoilBunkerMetadata =
                serde_json::from_value(row.metadata.clone()).unwrap_or_default();
            let container_id = if !meta.container_id.is_empty() {
                meta.container_id
            } else {
                row.resource_key.clone()
            };
            let instance_id = meta.instance_id.trim().to_owned();
            if instance_id.is_empty() {
                continue;
            }
            bunkers.push(RecoveredBunkerEntry::from_raw_storage_key(
                &secret_arr,
                meta.account
                    .or_else(|| cred.account_label.clone())
                    .unwrap_or_else(|| "tinfoil".to_owned()),
                container_id,
                instance_id,
                meta.volume_id,
                row.display_name,
            ));
        }

        let payload = TinfoilRecoveryPayload::from_raw_owner_seed(
            &cred.owner_ed25519_seed,
            bunkers,
            cred.registry_id.clone(),
        );
        let bunker_count = payload.bunkers.len();
        let bundle_json = encrypt_recovery_bundle(&payload, passphrase)?;
        Ok(TinfoilRecoveryExportResponse {
            bundle_json,
            bunker_count,
        })
    }

    pub async fn tinfoil_import_recovery(
        &self,
        bundle_json: &str,
        passphrase: &str,
    ) -> Result<TinfoilRecoveryImportResponse, String> {
        self.backend.cancel_sandbox_oauth();
        let (_user_id, account) = self.current_account()?;
        let (mut cred, expected_generation, expected_revision) = self
            .load_tinfoil_credential_record(account)?
            .ok_or_else(|| {
                "Connect your Tinfoil account first, then import your recovery bundle.".to_owned()
            })?;
        let payload = decrypt_recovery_bundle(bundle_json, passphrase)?;
        payload.validate()?;
        let owner_seed = payload.decode_owner_seed()?;
        let imported_owner_pub = TinfoilCredential::public_key_from_seed(&owner_seed)?;

        // Check registry consistency if both local and imported bundles specify one.
        if let (Some(local_reg), Some(import_reg)) = (
            cred.registry_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            payload
                .registry_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        ) && local_reg != import_reg
        {
            return Err(format!(
                "Recovery bundle belongs to Tinfoil registry '{import_reg}', which does not match this account's registry '{local_reg}'."
            ));
        }

        let store = self.database()?;
        let existing_rows = store
            .list_sandbox_provider_resources(account, Some(SandboxProviderKind::TinfoilBunker))
            .map_err(|e| format!("Could not read existing Tinfoil Bunkers: {e}"))?;
        let existing_keyed: HashMap<String, zeroize::Zeroizing<Vec<u8>>> = existing_rows
            .into_iter()
            .filter_map(|r| r.secret_blob.map(|b| (r.resource_key, b)))
            .collect();

        // Refuse silently overwriting an active local owner identity when this
        // controller already holds local Bunker storage keys for a different owner.
        if !existing_keyed.is_empty() && cred.owner_ed25519_seed != owner_seed {
            return Err(
                "Refusing recovery import: this profile already holds workspace keys under a different Tinfoil owner key. Export your current recovery bundle first before switching owner identities."
                    .into(),
            );
        }

        // Decode and conflict-check every Bunker entry upfront before mutating SQLite.
        let mut decoded_entries: Vec<(
            String,
            String,
            serde_json::Value,
            zeroize::Zeroizing<[u8; 32]>,
        )> = Vec::with_capacity(payload.bunkers.len());
        for entry in &payload.bunkers {
            let storage_key = zeroize::Zeroizing::new(entry.decode_storage_key()?);
            if let Some(existing_key) = existing_keyed.get(&entry.container_id)
                && existing_key.as_slice() != storage_key.as_slice()
            {
                return Err(format!(
                    "Refusing recovery import: Bunker '{}' already has a different workspace key stored locally.",
                    entry.display_name
                ));
            }
            let meta = serde_json::to_value(TinfoilBunkerMetadata {
                container_id: entry.container_id.clone(),
                instance_id: entry.instance_id.clone(),
                volume_id: entry.volume_id.clone(),
                domain: None,
                ssh_port: None,
                host_name: None,
                tag: None,
                account: Some(entry.account.clone()),
            })
            .unwrap_or_else(|_| serde_json::json!({}));
            decoded_entries.push((
                entry.container_id.clone(),
                entry.display_name.clone(),
                meta,
                storage_key,
            ));
        }

        let owner_key_changed = cred.owner_ed25519_seed != owner_seed;
        cred.owner_ed25519_seed = owner_seed;
        cred.owner_public_key = imported_owner_pub;
        if let Some(reg) = payload
            .registry_id
            .as_ref()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            cred.registry_id = Some(reg.to_owned());
        }

        let upserts: Vec<SandboxResourceUpsert<'_>> = decoded_entries
            .iter()
            .map(|(cid, dname, meta, key)| SandboxResourceUpsert {
                provider_kind: SandboxProviderKind::TinfoilBunker,
                resource_key: cid.as_str(),
                display_name: dname.as_str(),
                region: None,
                region_display: None,
                linked_endpoint_id: None,
                metadata: meta,
                secret_blob: Some(Some(key.as_slice())),
            })
            .collect();

        let now_ms = chrono::Utc::now().timestamp_millis();
        let imported = store
            .import_tinfoil_recovery_atomic(
                account,
                &expected_generation,
                expected_revision,
                owner_key_changed,
                cred.to_secret_payload()?,
                &upserts,
                now_ms,
            )
            .map_err(|e| format!("Could not commit Tinfoil recovery import: {e}"))?;

        Ok(TinfoilRecoveryImportResponse {
            imported_bunkers: imported,
            owner_key_restored: true,
        })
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
                let (cred, generation, revision) = self
                    .load_tinfoil_credential_record(account)?
                    .ok_or_else(|| "Tinfoil is not configured yet.".to_owned())?;
                let provider = self.build_tinfoil_provider_with_cas(
                    account,
                    cred,
                    Some((generation, revision)),
                )?;
                let label = provider.verify_credentials().await?;
                let updated = provider.credential_snapshot().await;
                Ok(Self::tinfoil_status_from_cred(Some(&updated), Some(label)))
            }
        }
    }

    pub async fn disconnect_provider(
        &self,
        kind: SandboxProviderKind,
    ) -> Result<SandboxProviderStatus, String> {
        let (_user_id, account) = self.current_account()?;
        let store = self.database()?;
        if kind == SandboxProviderKind::TinfoilBunker {
            self.backend.cancel_sandbox_oauth();
            if let Ok(Some(mut cred)) = self.load_tinfoil_credential(account) {
                if let Some(auth) = cred.auth.as_ref() {
                    Self::revoke_tinfoil_auth_best_effort(auth).await;
                }
                // Preserve irreplaceable owner_ed25519_seed and registry_id across Disconnect
                // so reconnecting or rotating API keys never locks out existing Bunkers.
                cred.clear_auth();
                store
                    .save_sandbox_provider_credentials(
                        account,
                        SandboxProviderKind::TinfoilBunker,
                        cred.to_secret_payload()?,
                        chrono::Utc::now().timestamp_millis(),
                    )
                    .map_err(|error| format!("Could not disconnect Tinfoil: {error}"))?;
                return Ok(Self::tinfoil_status_from_cred(Some(&cred), None));
            }
            return Ok(Self::tinfoil_status_from_cred(None, None));
        }
        store
            .clear_sandbox_provider_credentials(account, kind)
            .map_err(|error| format!("Could not disconnect provider: {error}"))?;
        Ok(Self::exe_status_from_cred(None, None))
    }

    pub async fn list(&self) -> Result<SandboxListResponse, String> {
        let (user_id, account) = self.current_account()?;
        let store = self.database()?;
        let exe_cred = self.load_exe_credential(account)?;
        let mut sync_errors: Vec<String> = Vec::new();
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
                        Ok(Err(error)) => sync_errors.push(error),
                        Err(_) => sync_errors
                            .push("Timed out refreshing cloud computers from exe.dev.".into()),
                    }
                }
                Err(error) => sync_errors.push(error),
            }
        }

        // Load the Tinfoil credential and its CAS `(generation, revision)` as one
        // fresh snapshot right before syncing Tinfoil (after `exe.dev` I/O completes).
        let tinfoil_record = self.load_tinfoil_credential_record(account)?;
        if let Some((cred, generation, revision)) =
            tinfoil_record.as_ref().filter(|(c, _, _)| c.is_connected())
        {
            match self.build_tinfoil_provider_with_cas(
                account,
                cred.clone(),
                Some((generation.clone(), *revision)),
            ) {
                Ok(provider) => {
                    match tokio::time::timeout(LIST_TIMEOUT, provider.list_bunker_containers())
                        .await
                    {
                        Ok(Ok(live_containers)) => {
                            let now_ms = chrono::Utc::now().timestamp_millis();
                            let existing_rows = store
                                .list_sandbox_provider_resources(
                                    account,
                                    Some(SandboxProviderKind::TinfoilBunker),
                                )
                                .unwrap_or_default();
                            let existing_by_key: HashMap<String, SandboxProviderResource> =
                                existing_rows
                                    .into_iter()
                                    .map(|r| (r.resource_key.clone(), r))
                                    .collect();
                            for container in live_containers {
                                let existing = existing_by_key.get(&container.id);
                                // Filter out teammates' Bunkers in shared Tinfoil orgs:
                                // only adopt containers bound to this controller's owner key.
                                if !container.matches_owner_public_key(&cred.owner_public_key) {
                                    continue;
                                }
                                let snap = container.to_snapshot();
                                let display_name = existing
                                    .map(|r| r.display_name.clone())
                                    .unwrap_or_else(|| snap.vm_name.clone());
                                let prev_meta: TinfoilBunkerMetadata = existing
                                    .and_then(|r| serde_json::from_value(r.metadata.clone()).ok())
                                    .unwrap_or_default();
                                let mut meta = container.to_metadata(
                                    (!prev_meta.instance_id.is_empty())
                                        .then_some(prev_meta.instance_id.as_str()),
                                    prev_meta.account.or_else(|| cred.account_label.clone()),
                                );
                                if meta.volume_id.is_none() {
                                    meta.volume_id = prev_meta.volume_id;
                                }
                                let meta_json = serde_json::to_value(&meta)
                                    .unwrap_or_else(|_| serde_json::json!({}));
                                let _ = store.upsert_sandbox_provider_resource(
                                    account,
                                    &SandboxResourceUpsert {
                                        provider_kind: SandboxProviderKind::TinfoilBunker,
                                        resource_key: &snap.resource_key,
                                        display_name: &display_name,
                                        region: snap.region.as_deref(),
                                        region_display: snap.region_display.as_deref(),
                                        linked_endpoint_id: None,
                                        metadata: &meta_json,
                                        secret_blob: None,
                                    },
                                    now_ms,
                                );
                                live_by_key.insert(snap.resource_key.clone(), snap);
                            }
                            // Never auto-delete saved Tinfoil Bunker rows on list() refresh:
                            // each row holds the sole local copy of its 32-byte LUKS storage_key.
                        }
                        Ok(Err(error)) => sync_errors.push(error),
                        Err(_) => sync_errors
                            .push("Timed out refreshing cloud computers from Tinfoil.".into()),
                    }
                }
                Err(error) => sync_errors.push(error),
            }
        }

        let sync_error = (!sync_errors.is_empty()).then(|| sync_errors.join(" "));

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
            providers: vec![
                Self::exe_status_from_cred(exe_cred.as_ref(), None),
                Self::tinfoil_status_from_cred(
                    tinfoil_record.as_ref().map(|(cred, _, _)| cred),
                    None,
                ),
            ],
            computers,
            sync_error,
        })
    }

    pub async fn create(&self, req: SandboxCreateRequest) -> Result<SandboxComputerView, String> {
        let (user_id, account) = self.current_account()?;
        let requested_name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty());

        match req.provider_kind {
            SandboxProviderKind::ExeDev => self.create_exe(&user_id, account, requested_name).await,
            SandboxProviderKind::TinfoilBunker => {
                self.create_tinfoil(&user_id, account, requested_name).await
            }
        }
    }

    async fn create_exe(
        &self,
        user_id: &str,
        account: AccountId,
        requested_name: Option<&str>,
    ) -> Result<SandboxComputerView, String> {
        let cred = self.load_exe_credential(account)?.ok_or_else(|| {
            "Connect exe.dev in Settings before creating a cloud computer.".to_owned()
        })?;
        let provider = self.build_exe_provider(cred)?;
        let session = self.backend.remote_session(user_id).await?;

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
        let install_cfg = self
            .resolve_bootstrap_config(api_url.clone())
            .await?
            .with_layout(GuestLayout::StandardHome);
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
        let provider_ref = ActiveProvider::Exe(provider);
        let endpoint_id = self
            .authorize_and_pair_guest(
                &provider_ref,
                None,
                GuestLayout::StandardHome,
                &session,
                user_id,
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

    async fn create_tinfoil(
        &self,
        user_id: &str,
        account: AccountId,
        requested_name: Option<&str>,
    ) -> Result<SandboxComputerView, String> {
        let (cred, cred_generation, cred_revision) = self
            .load_tinfoil_credential_record(account)?
            .ok_or_else(|| {
                "Connect Tinfoil in Settings before creating a confidential cloud computer."
                    .to_owned()
            })?;
        let provider = self.build_tinfoil_provider_with_cas(
            account,
            cred,
            Some((cred_generation.clone(), cred_revision)),
        )?;
        let session = self.backend.remote_session(user_id).await?;

        let mut storage_key = [0u8; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut storage_key)
            .map_err(|_| "Could not generate Bunker workspace storage key.".to_owned())?;

        // 1. Provision standalone Bunker (NO_MONITOR=1) and persist immediately
        //    with its 32-byte `storage_key` using an insert-only, generation-fenced
        //    write so a duplicate container ID or concurrent recovery import can
        //    never overwrite an existing Bunker's key or attach to a replaced owner.
        let created = match provider.create_bunker(requested_name).await {
            Ok(c) => c,
            Err(err) => {
                storage_key.zeroize();
                return Err(err);
            }
        };
        let snapshot = created.snapshot;
        let expected_instance = created.metadata.instance_id.trim().to_owned();
        if expected_instance.is_empty() {
            storage_key.zeroize();
            return Err("Created Tinfoil Bunker is missing its SANDBOX_INSTANCE_ID.".into());
        }
        let display_name = requested_name.unwrap_or(&snapshot.vm_name).to_owned();
        let store = self.database()?;
        let now_ms = chrono::Utc::now().timestamp_millis();
        let meta_json =
            serde_json::to_value(&created.metadata).unwrap_or_else(|_| serde_json::json!({}));
        let row = store
            .insert_new_tinfoil_bunker_for_generation(
                account,
                &cred_generation,
                &SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: &snapshot.resource_key,
                    display_name: &display_name,
                    region: snapshot.region.as_deref(),
                    region_display: snapshot.region_display.as_deref(),
                    linked_endpoint_id: None,
                    metadata: &meta_json,
                    secret_blob: Some(Some(storage_key.as_slice())),
                },
                now_ms,
            )
            .map_err(|error| {
                storage_key.zeroize();
                format!(
                    "Could not save new Tinfoil Bunker metadata (owner key changed or container ID already exists): {error}"
                )
            })?;

        // 2. Verify SEV-SNP/TDX + Sigstore attestation and unlock `/workspace`.
        log::info!(
            "Unlocking Tinfoil Bunker {} workspace",
            snapshot.resource_key
        );
        let unlock_res = provider
            .attest_and_unlock_workspace(&snapshot.resource_key, &storage_key, &expected_instance)
            .await;
        storage_key.zeroize();
        unlock_res?;

        // 3. Install Maple Work under `/workspace/.local/share/maple-work` (durable disk).
        log::info!(
            "Installing Maple Work inside Tinfoil Bunker {}",
            snapshot.resource_key
        );
        let api_url = self.sandbox_api_url();
        let install_cfg = self
            .resolve_bootstrap_config(api_url.clone())
            .await?
            .with_layout(GuestLayout::WorkspaceRoot);
        let install_script = build_install_script(&install_cfg)?;
        let install_out = provider
            .exec_guest_pinned(
                &snapshot.resource_key,
                &expected_instance,
                &install_script,
                INSTALL_TIMEOUT,
            )
            .await?;
        if install_out.exit_code != 0 {
            log::warn!(
                "Tinfoil Bunker {} Maple Work install failed (exit {})",
                snapshot.resource_key,
                install_out.exit_code
            );
            return Err(format!(
                "Could not install Maple Work inside Tinfoil Bunker (exit {}): {}",
                install_out.exit_code,
                summarize_stderr(&install_out.stderr, &install_out.stdout)
            ));
        }

        // 4. Two-phase managed-host Ed25519 PoP handoff + automatic CPace pairing.
        log::info!(
            "Authorizing and pairing Tinfoil Bunker {}",
            snapshot.resource_key
        );
        let provider_ref = ActiveProvider::Tinfoil(provider);
        let endpoint_id = self
            .authorize_and_pair_guest(
                &provider_ref,
                Some(expected_instance.as_str()),
                GuestLayout::WorkspaceRoot,
                &session,
                user_id,
                account,
                &snapshot.resource_key,
                &display_name,
                api_url.as_deref(),
                true,
            )
            .await?;
        log::info!(
            "Tinfoil Bunker {} is authorized and paired",
            snapshot.resource_key
        );

        let updated_row = store
            .sandbox_provider_resource(
                account,
                SandboxProviderKind::TinfoilBunker,
                &snapshot.resource_key,
            )
            .map_err(|error| format!("Could not reload Tinfoil Bunker metadata: {error}"))?
            .unwrap_or(row);
        let mut view = Self::build_computer_view(updated_row, Some(&snapshot), None);
        view.linked_endpoint_id = Some(endpoint_id);
        view.reauthorize_needed = false;
        Ok(view)
    }

    pub async fn action(&self, req: SandboxActionRequest) -> Result<SandboxActionResult, String> {
        let (user_id, account) = self.current_account()?;
        let store = self.database()?;
        let saved = store
            .sandbox_provider_resource(account, req.provider_kind, &req.resource_key)
            .map_err(|error| format!("Could not read saved cloud computer: {error}"))?
            .ok_or_else(|| {
                "Cloud computer not found in local account; refresh and try again.".to_owned()
            })?;
        let layout = GuestLayout::for_provider(req.provider_kind);

        let active_provider = match req.provider_kind {
            SandboxProviderKind::ExeDev => {
                let cred = self
                    .load_exe_credential(account)?
                    .ok_or_else(|| "Connect exe.dev before managing cloud computers.".to_owned())?;
                ActiveProvider::Exe(self.build_exe_provider(cred)?)
            }
            SandboxProviderKind::TinfoilBunker => {
                let (cred, generation, revision) = self
                    .load_tinfoil_credential_record(account)?
                    .ok_or_else(|| "Connect Tinfoil before managing cloud computers.".to_owned())?;
                ActiveProvider::Tinfoil(self.build_tinfoil_provider_with_cas(
                    account,
                    cred,
                    Some((generation, revision)),
                )?)
            }
        };

        let saved_instance_id: Option<String> =
            serde_json::from_value::<TinfoilBunkerMetadata>(saved.metadata.clone())
                .ok()
                .map(|m| m.instance_id.trim().to_owned())
                .filter(|s| !s.is_empty());

        log::info!(
            "Running sandbox action {:?} for {:?} {}",
            req.action,
            req.provider_kind,
            req.resource_key
        );

        match req.action {
            SandboxAction::Start => {
                active_provider
                    .as_provider()
                    .start_resource(&req.resource_key)
                    .await?;
                if let Some(tf) = active_provider.as_tinfoil()
                    && let Some(mut key) = saved
                        .secret_blob
                        .as_ref()
                        .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
                {
                    let Some(expected_instance) = saved_instance_id.as_deref() else {
                        key.zeroize();
                        return Err(
                            "This controller is missing the pinned SANDBOX_INSTANCE_ID for this Bunker. Import your Tinfoil recovery bundle first."
                                .into(),
                        );
                    };
                    let res = tf
                        .attest_and_unlock_workspace(&req.resource_key, &key, expected_instance)
                        .await;
                    key.zeroize();
                    res?;
                    let ensure = build_ensure_unit_and_start_script(
                        layout,
                        self.sandbox_api_url().as_deref(),
                    )?;
                    match active_provider
                        .exec_guest_pinned(
                            &req.resource_key,
                            Some(expected_instance),
                            &ensure,
                            DRAIN_TIMEOUT,
                        )
                        .await
                    {
                        Ok(out) if out.exit_code != 0 => {
                            log::warn!(
                                "Tinfoil Start unit reconciliation exited {} for {}: {}",
                                out.exit_code,
                                req.resource_key,
                                summarize_stderr(&out.stderr, &out.stdout)
                            );
                        }
                        Err(err) => {
                            log::warn!(
                                "Tinfoil Start unit reconciliation failed for {}: {err}",
                                req.resource_key
                            );
                        }
                        Ok(_) => {}
                    }
                }
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: Some(true),
                    computer: None,
                })
            }
            SandboxAction::Stop => {
                // Best-effort graceful drain: for Tinfoil, only run over SSH when
                // we hold a locally pinned `instance_id` so unpinned/broken rows
                // can still be stopped cleanly via the control plane.
                if active_provider.as_tinfoil().is_none() || saved_instance_id.is_some() {
                    let drain = build_graceful_drain_script();
                    let _ = active_provider
                        .exec_guest_pinned(
                            &req.resource_key,
                            saved_instance_id.as_deref(),
                            &drain,
                            DRAIN_TIMEOUT,
                        )
                        .await;
                }
                active_provider
                    .as_provider()
                    .stop_resource(&req.resource_key)
                    .await?;
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: None,
                    computer: None,
                })
            }
            SandboxAction::Unlock => {
                let tf = active_provider.as_tinfoil().ok_or_else(|| {
                    "Unlock is only needed for confidential Tinfoil Bunkers.".to_owned()
                })?;
                let expected_instance = saved_instance_id.as_deref().ok_or_else(|| {
                    "This controller is missing the pinned SANDBOX_INSTANCE_ID for this Bunker. Import your Tinfoil recovery bundle first."
                        .to_owned()
                })?;
                let mut key = saved
                    .secret_blob
                    .as_ref()
                    .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
                    .ok_or_else(|| {
                        "This controller does not hold the workspace key for this Bunker. Import your Tinfoil recovery bundle first.".to_owned()
                    })?;
                let res = tf
                    .attest_and_unlock_workspace(&req.resource_key, &key, expected_instance)
                    .await;
                key.zeroize();
                res?;
                let ensure =
                    build_ensure_unit_and_start_script(layout, self.sandbox_api_url().as_deref())?;
                match active_provider
                    .exec_guest_pinned(
                        &req.resource_key,
                        Some(expected_instance),
                        &ensure,
                        DRAIN_TIMEOUT,
                    )
                    .await
                {
                    Ok(out) if out.exit_code != 0 => {
                        log::warn!(
                            "Tinfoil Unlock unit reconciliation exited {} for {}: {}",
                            out.exit_code,
                            req.resource_key,
                            summarize_stderr(&out.stderr, &out.stdout)
                        );
                    }
                    Err(err) => {
                        log::warn!(
                            "Tinfoil Unlock unit reconciliation failed for {}: {err}",
                            req.resource_key
                        );
                    }
                    Ok(_) => {}
                }
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: None,
                    computer: None,
                })
            }
            SandboxAction::Pause => {
                active_provider
                    .as_provider()
                    .pause_resource(&req.resource_key)
                    .await?;
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: None,
                    computer: None,
                })
            }
            SandboxAction::Resume => {
                let outcome = active_provider
                    .as_provider()
                    .resume_resource(&req.resource_key)
                    .await?;
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: Some(outcome.cold_booted),
                    computer: None,
                })
            }
            SandboxAction::Restart => {
                if active_provider.as_tinfoil().is_none() || saved_instance_id.is_some() {
                    let drain = build_graceful_drain_script();
                    let _ = active_provider
                        .exec_guest_pinned(
                            &req.resource_key,
                            saved_instance_id.as_deref(),
                            &drain,
                            DRAIN_TIMEOUT,
                        )
                        .await;
                }
                active_provider
                    .as_provider()
                    .restart_resource(&req.resource_key)
                    .await?;
                if let Some(tf) = active_provider.as_tinfoil()
                    && let Some(mut key) = saved
                        .secret_blob
                        .as_ref()
                        .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
                {
                    let Some(expected_instance) = saved_instance_id.as_deref() else {
                        key.zeroize();
                        return Err(
                            "This controller is missing the pinned SANDBOX_INSTANCE_ID for this Bunker. Import your Tinfoil recovery bundle first."
                                .into(),
                        );
                    };
                    let res = tf
                        .attest_and_unlock_workspace(&req.resource_key, &key, expected_instance)
                        .await;
                    key.zeroize();
                    res?;
                    let ensure = build_ensure_unit_and_start_script(
                        layout,
                        self.sandbox_api_url().as_deref(),
                    )?;
                    match active_provider
                        .exec_guest_pinned(
                            &req.resource_key,
                            Some(expected_instance),
                            &ensure,
                            DRAIN_TIMEOUT,
                        )
                        .await
                    {
                        Ok(out) if out.exit_code != 0 => {
                            log::warn!(
                                "Tinfoil Restart unit reconciliation exited {} for {}: {}",
                                out.exit_code,
                                req.resource_key,
                                summarize_stderr(&out.stderr, &out.stdout)
                            );
                        }
                        Err(err) => {
                            log::warn!(
                                "Tinfoil Restart unit reconciliation failed for {}: {err}",
                                req.resource_key
                            );
                        }
                        Ok(_) => {}
                    }
                }
                Ok(SandboxActionResult {
                    action: req.action,
                    resource_key: req.resource_key,
                    cold_booted: None,
                    computer: None,
                })
            }
            SandboxAction::Upgrade => {
                if active_provider.as_tinfoil().is_some() && saved_instance_id.is_none() {
                    return Err(
                        "This controller is missing the pinned SANDBOX_INSTANCE_ID for this Bunker. Import your Tinfoil recovery bundle first."
                            .into(),
                    );
                }
                let drain = build_graceful_drain_script();
                let _ = active_provider
                    .exec_guest_pinned(
                        &req.resource_key,
                        saved_instance_id.as_deref(),
                        &drain,
                        DRAIN_TIMEOUT,
                    )
                    .await;
                let install_cfg = self
                    .resolve_bootstrap_config(self.sandbox_api_url())
                    .await?
                    .with_layout(layout);
                let install_script = build_install_script(&install_cfg)?;
                let out = active_provider
                    .exec_guest_pinned(
                        &req.resource_key,
                        saved_instance_id.as_deref(),
                        &install_script,
                        INSTALL_TIMEOUT,
                    )
                    .await?;
                if out.exit_code != 0 {
                    return Err(format!(
                        "Could not upgrade Maple Work on this cloud computer (exit {}): {}",
                        out.exit_code,
                        summarize_stderr(&out.stderr, &out.stdout)
                    ));
                }
                let restart_unit = build_restart_host_service_script_with_layout(layout);
                let start_out = active_provider
                    .exec_guest_pinned(
                        &req.resource_key,
                        saved_instance_id.as_deref(),
                        &restart_unit,
                        DRAIN_TIMEOUT,
                    )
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
                if let Some(tf) = active_provider.as_tinfoil() {
                    let expected_instance = saved_instance_id.as_deref().ok_or_else(|| {
                        "This controller is missing the pinned SANDBOX_INSTANCE_ID for this Bunker. Import your Tinfoil recovery bundle first."
                            .to_owned()
                    })?;
                    if let Some(mut key) = saved
                        .secret_blob
                        .as_ref()
                        .and_then(|b| <[u8; 32]>::try_from(b.as_slice()).ok())
                    {
                        let res = tf
                            .attest_and_unlock_workspace(&req.resource_key, &key, expected_instance)
                            .await;
                        key.zeroize();
                        res?;
                    }
                }
                let session = self.backend.remote_session(&user_id).await?;
                let display_name = saved.display_name.clone();
                let api_url = self.sandbox_api_url();
                // If an earlier Create was interrupted before Maple Work finished
                // installing on the guest, self-heal by installing before authorizing.
                let bin_check_script = format!("test -x \"{}\"", layout.bin_link_expr());
                let bin_present = active_provider
                    .exec_guest_pinned(
                        &req.resource_key,
                        saved_instance_id.as_deref(),
                        &bin_check_script,
                        DRAIN_TIMEOUT,
                    )
                    .await
                    .is_ok_and(|out| out.exit_code == 0);
                if !bin_present {
                    let install_cfg = self
                        .resolve_bootstrap_config(api_url.clone())
                        .await?
                        .with_layout(layout);
                    let install_script = build_install_script(&install_cfg)?;
                    let install_out = active_provider
                        .exec_guest_pinned(
                            &req.resource_key,
                            saved_instance_id.as_deref(),
                            &install_script,
                            INSTALL_TIMEOUT,
                        )
                        .await?;
                    if install_out.exit_code != 0 {
                        return Err(format!(
                            "Could not install Maple Work inside the cloud computer (exit {}): {}",
                            install_out.exit_code,
                            summarize_stderr(&install_out.stderr, &install_out.stdout)
                        ));
                    }
                } else {
                    let reconcile_script =
                        build_reconcile_units_script(layout, api_url.as_deref())?;
                    let reconcile_out = active_provider
                        .exec_guest_pinned(
                            &req.resource_key,
                            saved_instance_id.as_deref(),
                            &reconcile_script,
                            DRAIN_TIMEOUT,
                        )
                        .await?;
                    if reconcile_out.exit_code != 0 {
                        return Err(format!(
                            "Could not update Maple Work service units inside the cloud computer (exit {}): {}",
                            reconcile_out.exit_code,
                            summarize_stderr(&reconcile_out.stderr, &reconcile_out.stdout)
                        ));
                    }
                }
                let endpoint_id = self
                    .authorize_and_pair_guest(
                        &active_provider,
                        saved_instance_id.as_deref(),
                        layout,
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
                active_provider
                    .as_provider()
                    .delete_resource(&req.resource_key)
                    .await?;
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
        provider: &ActiveProvider,
        expected_instance_id: Option<&str>,
        layout: GuestLayout,
        session: &Arc<maple_agent::maple_api::MapleApiSession>,
        user_id: &str,
        account: AccountId,
        resource_key: &str,
        display_name: &str,
        api_url: Option<&str>,
        pair_controller: bool,
    ) -> Result<String, String> {
        let phase1_script =
            build_prepare_managed_auth_script_with_layout(user_id, display_name, api_url, layout)?;
        let phase1_out = provider
            .exec_guest_pinned(
                resource_key,
                expected_instance_id,
                &phase1_script,
                AUTH_PHASE_TIMEOUT,
            )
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

        let phase2_script = build_deliver_grant_script_with_layout(
            &phase1.dir,
            grant.grant.as_str(),
            api_url,
            pair_controller,
            layout,
        )?;
        let phase2_out = provider
            .exec_guest_pinned(
                resource_key,
                expected_instance_id,
                &phase2_script,
                AUTH_PHASE_TIMEOUT,
            )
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
            provider.as_provider().kind(),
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

enum ActiveProvider {
    Exe(ExeDevProvider),
    Tinfoil(TinfoilProvider),
}

impl ActiveProvider {
    fn as_provider(&self) -> &dyn SandboxProvider {
        match self {
            Self::Exe(p) => p,
            Self::Tinfoil(p) => p,
        }
    }

    fn as_tinfoil(&self) -> Option<&TinfoilProvider> {
        match self {
            Self::Exe(_) => None,
            Self::Tinfoil(p) => Some(p),
        }
    }

    async fn exec_guest_pinned(
        &self,
        resource_key: &str,
        expected_instance_id: Option<&str>,
        script: &str,
        timeout: Duration,
    ) -> Result<maple_agent::sandbox::GuestExecOutput, String> {
        match self {
            Self::Exe(p) => p.exec_guest(resource_key, script, timeout).await,
            Self::Tinfoil(p) => {
                let expected = expected_instance_id
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| {
                        "This controller is missing the pinned SANDBOX_INSTANCE_ID for this Bunker. Import your Tinfoil recovery bundle first."
                            .to_owned()
                    })?;
                p.exec_guest_pinned(resource_key, expected, script, timeout)
                    .await
            }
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
            .await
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

    #[tokio::test]
    async fn manager_tinfoil_api_key_list_and_recovery_round_trip() {
        use axum::routing::{delete, get};
        use maple_agent::sandbox::tinfoil::DEFAULT_SANDBOX_REPO;

        let owner_pub_slot: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let empty_list_toggle: Arc<Mutex<bool>> = Arc::new(Mutex::new(false));
        let owner_for_list = Arc::clone(&owner_pub_slot);
        let empty_for_list = Arc::clone(&empty_list_toggle);

        let mock_app = Router::new()
            .route(
                "/api/config-registry/v2/account",
                get(|| async {
                    axum::Json(serde_json::json!({
                        "owner_id": "70746b18-b9e5-414d-9a54-49773ac13880",
                        "owner_kind": "organization",
                        "namespaces": ["/maple"],
                        "scope": "https://registry.tinfoil.sh/scopes/3328b2fc5ea64751b49c1c88adee94c3"
                    }))
                }),
            )
            .route(
                "/api/containers",
                get(move || {
                    let owner_for_list = Arc::clone(&owner_for_list);
                    let empty_for_list = Arc::clone(&empty_for_list);
                    async move {
                        if *empty_for_list.lock().unwrap() {
                            return axum::Json(serde_json::json!([]));
                        }
                        let owner_pub = owner_for_list
                            .lock()
                            .unwrap()
                            .clone()
                            .unwrap_or_default();
                        axum::Json(serde_json::json!([
                            {
                                "id": "prod-inf-1",
                                "name": "i01",
                                "repo": "MaplePrivacyLabs/inference-deepseek-uncensored",
                                "status": "running",
                                "variables": "e30=",
                                "debug": false,
                                "network_policy": null
                            },
                            {
                                "id": "bunker-teammate-1",
                                "name": "teammate-box",
                                "repo": DEFAULT_SANDBOX_REPO,
                                "status": "running",
                                "variables": {
                                    "NO_MONITOR": "1",
                                    "SANDBOX_INSTANCE_ID": "inst-teammate",
                                    "SANDBOX_OWNER_PUBLIC_KEY": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIother"
                                },
                                "debug": false,
                                "network_policy": null
                            },
                            {
                                "id": "bunker-uuid-1",
                                "name": "maple-bunker-dev",
                                "repo": DEFAULT_SANDBOX_REPO,
                                "status": "running",
                                "host_name": "titanium-4",
                                "domain": "maple-bunker-dev.bunkers.tinfoil.dev",
                                "ssh_port": 2222,
                                "variables": {
                                    "NO_MONITOR": "1",
                                    "SANDBOX_INSTANCE_ID": "inst-uuid-1",
                                    "SANDBOX_OWNER_PUBLIC_KEY": owner_pub
                                },
                                "debug": false,
                                "network_policy": null
                            }
                        ]))
                    }
                }),
            )
            .route(
                "/api/containers/bunker-uuid-1",
                delete(|| async { axum::http::StatusCode::NO_CONTENT }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let _ = axum::serve(listener, mock_app).await;
        });
        let api_url = format!("http://{addr}");

        // Controller 1: connect Tinfoil, list Bunkers, store a 32-byte storage_key, export recovery.
        let temp1 = tempfile::tempdir().unwrap();
        let backend1 = Arc::new(LocalBackend::isolated_for_test(temp1.path()));
        let store1 = backend1.store().unwrap().clone();
        let account1 = store1.upsert_account("user-tf-1", 1000).unwrap();
        let tokens = maple_agent::store::records::CredentialTokens {
            access_token: maple_agent::store::records::SecretString::new("acc".into()),
            refresh_token: Some(maple_agent::store::records::SecretString::new("ref".into())),
        };
        store1
            .replace_credentials(
                None,
                account1,
                backend1.remote_api_url(),
                "sess-tf-1",
                1,
                &tokens,
                1000,
            )
            .unwrap();
        let _ = backend1.validate_persisted_auth().await;
        let (events1, _) = tokio::sync::broadcast::channel(16);
        let receipts1 = Arc::new(crate::host::receipts::Receipts::new(Arc::clone(&store1)));
        let remote1 = RemoteManager::new(Arc::clone(&backend1), events1, receipts1);
        let manager1 =
            Arc::new(Manager::new(backend1, remote1).with_tinfoil_api_url(api_url.clone()));

        let status = manager1
            .tinfoil_save_api_key("admin_mock_key_123")
            .await
            .unwrap();
        assert!(status.connected);
        assert_eq!(status.provider_kind, SandboxProviderKind::TinfoilBunker);
        assert_eq!(status.auth_mode.as_deref(), Some("admin_api_key"));
        assert_eq!(status.account_label.as_deref(), Some("/maple"));
        let orig_owner_pub = status.setup_public_key.clone().unwrap();
        *owner_pub_slot.lock().unwrap() = Some(orig_owner_pub.clone());

        // List filters out prod inference containers AND teammates' Bunkers.
        let listed = manager1.list().await.unwrap();
        assert_eq!(listed.providers.len(), 2);
        assert_eq!(listed.computers.len(), 1);
        assert_eq!(listed.computers[0].resource_key, "bunker-uuid-1");
        assert_eq!(
            listed.computers[0].capabilities.privacy_tier,
            maple_agent::sandbox::PrivacyTier::ConfidentialTee
        );

        let expected_storage_key = [0xA5u8; 32];
        store1
            .upsert_sandbox_provider_resource(
                account1,
                &SandboxResourceUpsert {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: "bunker-uuid-1",
                    display_name: "maple-bunker-dev",
                    region: Some("titanium-4"),
                    region_display: Some("titanium-4"),
                    linked_endpoint_id: None,
                    metadata: &serde_json::json!({
                        "containerId": "bunker-uuid-1",
                        "instanceId": "inst-uuid-1",
                        "volumeId": "vol-uuid-1",
                        "account": "/maple"
                    }),
                    secret_blob: Some(Some(expected_storage_key.as_slice())),
                },
                2000,
            )
            .unwrap();

        // B-02: an empty/filtered list() response must NEVER delete saved Bunker storage_keys.
        *empty_list_toggle.lock().unwrap() = true;
        let _ = manager1.list().await.unwrap();
        let still_there = store1
            .sandbox_provider_resource(
                account1,
                SandboxProviderKind::TinfoilBunker,
                "bunker-uuid-1",
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            still_there.secret_blob.as_deref().map(Vec::as_slice),
            Some(expected_storage_key.as_slice())
        );
        *empty_list_toggle.lock().unwrap() = false;

        // B-03: Disconnect clears only auth and preserves owner_ed25519_seed + registry_id.
        let disc = manager1
            .disconnect_provider(SandboxProviderKind::TinfoilBunker)
            .await
            .unwrap();
        assert!(!disc.connected);
        assert_eq!(
            disc.setup_public_key.as_deref(),
            Some(orig_owner_pub.as_str())
        );
        let reconnected = manager1
            .tinfoil_save_api_key("admin_mock_key_rotated")
            .await
            .unwrap();
        assert!(reconnected.connected);
        assert_eq!(
            reconnected.setup_public_key.as_deref(),
            Some(orig_owner_pub.as_str())
        );

        let exported = manager1
            .tinfoil_export_recovery("recovery-passphrase-123")
            .unwrap();
        assert_eq!(exported.bunker_count, 1);

        // B-04: importing a conflicting owner key over an existing keyed Bunker must fail closed.
        let other_payload = TinfoilRecoveryPayload::from_raw_owner_seed(
            &[0x11u8; 32],
            Vec::new(),
            Some("https://registry.tinfoil.sh/scopes/3328b2fc5ea64751b49c1c88adee94c3".into()),
        );
        let other_bundle =
            encrypt_recovery_bundle(&other_payload, "recovery-passphrase-123").unwrap();
        assert!(
            manager1
                .tinfoil_import_recovery(&other_bundle, "recovery-passphrase-123")
                .await
                .is_err()
        );
        assert_eq!(
            manager1
                .load_tinfoil_credential(account1)
                .unwrap()
                .unwrap()
                .owner_public_key,
            orig_owner_pub
        );

        // Controller 2 (replacement Mac): connect Tinfoil separately, then import recovery bundle.
        let temp2 = tempfile::tempdir().unwrap();
        let backend2 = Arc::new(LocalBackend::isolated_for_test(temp2.path()));
        let store2 = backend2.store().unwrap().clone();
        let account2 = store2.upsert_account("user-tf-1", 1000).unwrap();
        store2
            .replace_credentials(
                None,
                account2,
                backend2.remote_api_url(),
                "sess-tf-2",
                1,
                &tokens,
                1000,
            )
            .unwrap();
        let _ = backend2.validate_persisted_auth().await;
        let (events2, _) = tokio::sync::broadcast::channel(16);
        let receipts2 = Arc::new(crate::host::receipts::Receipts::new(Arc::clone(&store2)));
        let remote2 = RemoteManager::new(Arc::clone(&backend2), events2, receipts2);
        let manager2 = Arc::new(Manager::new(backend2, remote2).with_tinfoil_api_url(api_url));

        // Must connect Tinfoil first before importing recovery.
        assert!(
            manager2
                .tinfoil_import_recovery(&exported.bundle_json, "recovery-passphrase-123")
                .await
                .is_err()
        );
        let status2 = manager2
            .tinfoil_save_api_key("admin_mock_key_123")
            .await
            .unwrap();
        assert_ne!(
            status2.setup_public_key.as_deref(),
            Some(orig_owner_pub.as_str())
        );

        // Wrong passphrase refused.
        assert!(
            manager2
                .tinfoil_import_recovery(&exported.bundle_json, "wrong-passphrase")
                .await
                .is_err()
        );

        let imported = manager2
            .tinfoil_import_recovery(&exported.bundle_json, "recovery-passphrase-123")
            .await
            .unwrap();
        assert_eq!(imported.imported_bunkers, 1);
        assert!(imported.owner_key_restored);

        // Owner key and 32-byte storage_key restored identically!
        let restored_cred = manager2.load_tinfoil_credential(account2).unwrap().unwrap();
        assert_eq!(restored_cred.owner_public_key, orig_owner_pub);
        assert_eq!(
            restored_cred.registry_id.as_deref(),
            Some("https://registry.tinfoil.sh/scopes/3328b2fc5ea64751b49c1c88adee94c3")
        );
        let restored_row = store2
            .sandbox_provider_resource(
                account2,
                SandboxProviderKind::TinfoilBunker,
                "bunker-uuid-1",
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            restored_row.secret_blob.as_deref().map(Vec::as_slice),
            Some(expected_storage_key.as_slice())
        );

        server_handle.abort();
    }

    /// Live Dev qualification against `https://api.tinfoil.sh` standalone Bunker
    /// (`NO_MONITOR=1`) and Dev OpenSecret (`https://enclave.secretgpt.ai`).
    #[tokio::test]
    #[ignore = "live Dev qualification against api.tinfoil.sh standalone Bunker and enclave.secretgpt.ai"]
    async fn live_dev_tinfoil_bunker_full_lifecycle() {
        let admin_key = std::env::var("TINFOIL_ADMIN_KEY").expect("TINFOIL_ADMIN_KEY env var");
        let email = std::env::var("DEV_TEST_EMAIL").expect("DEV_TEST_EMAIL env var");
        let password = std::env::var("DEV_TEST_PASSWORD").expect("DEV_TEST_PASSWORD env var");
        let artifact_url =
            std::env::var("MAPLE_QUAL_ARTIFACT_URL").expect("MAPLE_QUAL_ARTIFACT_URL env var");
        let artifact_sha = std::env::var("MAPLE_QUAL_ARTIFACT_SHA256")
            .expect("MAPLE_QUAL_ARTIFACT_SHA256 env var");

        let api_url = std::env::var("MAPLE_SANDBOX_API_URL")
            .unwrap_or_else(|_| "https://enclave.secretgpt.ai".to_owned());

        let temp = tempfile::tempdir().unwrap();
        let backend = Arc::new(LocalBackend::isolated_for_test_with_api_url(
            temp.path(),
            api_url.clone(),
        ));
        let store = backend.store().unwrap().clone();
        let (events, _) = tokio::sync::broadcast::channel(32);
        let receipts = Arc::new(crate::host::receipts::Receipts::new(Arc::clone(&store)));
        let remote = RemoteManager::new(Arc::clone(&backend), events, receipts);
        let manager = Arc::new(Manager::new(Arc::clone(&backend), Arc::clone(&remote)));

        // Step 1: Sign in controller against live Dev Nitro OpenSecret.
        let login_snap = backend
            .login(email, password)
            .await
            .expect("Dev OpenSecret login failed");
        let user_id = login_snap.user_id.clone();
        let account = store.account_id(&user_id).unwrap().unwrap();
        eprintln!("[tf-qual 1/7] Signed in to Dev Nitro OpenSecret ({api_url})");

        // Step 2: Connect Tinfoil with Admin API key & verify registry + container access.
        let status = manager
            .tinfoil_save_api_key(&admin_key)
            .await
            .expect("Tinfoil Admin API key verification");
        assert!(status.connected);
        eprintln!(
            "[tf-qual 2/7] Tinfoil connected (account={:?}, owner_key={})",
            status.account_label,
            status.setup_public_key.as_deref().unwrap_or("")
        );

        let cred = manager.load_tinfoil_credential(account).unwrap().unwrap();
        let provider = TinfoilProvider::new(cred).expect("tinfoil provider");

        // Stage artifact via env so create_tinfoil pulls the Dev Linux build.
        let bunker_name = format!(
            "maple-qual-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..6]
        );
        // SAFETY: live ignored qualification test runs single-threaded with `--test-threads=1`.
        unsafe {
            std::env::set_var("MAPLE_SANDBOX_LINUX_TARBALL_URL", &artifact_url);
            std::env::set_var("MAPLE_SANDBOX_LINUX_TARBALL_SHA256", &artifact_sha);
            std::env::set_var("MAPLE_SANDBOX_API_URL", &api_url);
        }

        // Step 3: Create standalone Bunker -> Attest -> Unlock -> Install under /workspace -> PoP auth + CPace pair.
        let created = manager
            .create(SandboxCreateRequest {
                provider_kind: SandboxProviderKind::TinfoilBunker,
                name: Some(bunker_name.clone()),
            })
            .await;

        // Track container_id for unconditional cleanup even if a later step fails.
        let container_id = match &created {
            Ok(view) => view.resource_key.clone(),
            Err(err) => {
                // Clean up any partial Bunker created with our name.
                if let Ok(rows) = provider.list_bunker_containers().await {
                    for row in rows {
                        if row.name == bunker_name {
                            let _ = provider.delete_resource(&row.id).await;
                        }
                    }
                }
                let _ = backend.logout_and_clear(&user_id).await;
                remote.shutdown().await;
                panic!("Live Dev Tinfoil Bunker create failed: {err}");
            }
        };

        let view = created.unwrap();
        let endpoint_id = view
            .linked_endpoint_id
            .clone()
            .expect("linked endpoint_id after Tinfoil create");
        eprintln!(
            "[tf-qual 3/7] Created, attested, unlocked, installed, and paired Bunker {} (endpoint={endpoint_id})",
            view.resource_key
        );

        let body_result: Result<(), String> = async {
            let saved_instance_id = store
                .sandbox_provider_resource(
                    account,
                    SandboxProviderKind::TinfoilBunker,
                    &container_id,
                )
                .map_err(|e| format!("store read failed: {e}"))?
                .and_then(|row| {
                    serde_json::from_value::<TinfoilBunkerMetadata>(row.metadata).ok()
                })
                .map(|m| m.instance_id)
                .ok_or("Missing pinned SANDBOX_INSTANCE_ID after Tinfoil create")?;

            let desktop_probe_script = r#"set -euo pipefail
systemctl is-active --quiet maple-sandbox-desktop.service
systemctl is-active --quiet maple-work-host.service
MAIN_PID="$(systemctl show -p MainPID --value maple-work-host.service)"
test "$MAIN_PID" -gt 1
# `maple-agent` hardens itself with PR_SET_DUMPABLE=0, so reading its
# `/proc/$MAIN_PID/environ` requires root (`sudo`).
sudo python3 -I - "$MAIN_PID" <<'PY'
import os, shutil, subprocess, sys

pid = int(sys.argv[1])
with open(f"/proc/{pid}/environ", "rb") as f:
    env = dict(
        item.split(b"=", 1)
        for item in f.read().split(b"\0")
        if b"=" in item
    )
def get(k):
    return env.get(k.encode(), b"").decode("utf-8", "replace")

assert get("MAPLE_MANAGED_X11_DESKTOP") == "1", f"missing MAPLE_MANAGED_X11_DESKTOP: {get('MAPLE_MANAGED_X11_DESKTOP')!r}"
assert get("DISPLAY").startswith(":"), f"bad DISPLAY: {get('DISPLAY')!r}"
assert os.path.isfile(get("XAUTHORITY")), f"missing XAUTHORITY file: {get('XAUTHORITY')!r}"
assert get("DBUS_SESSION_BUS_ADDRESS").startswith("unix:"), f"bad DBUS: {get('DBUS_SESSION_BUS_ADDRESS')!r}"
assert "/run/user/" not in get("DBUS_SESSION_BUS_ADDRESS"), f"unexpected systemd user bus: {get('DBUS_SESSION_BUS_ADDRESS')!r}"
assert get("XDG_RUNTIME_DIR") == "/run/maple-work-host", f"bad XDG_RUNTIME_DIR: {get('XDG_RUNTIME_DIR')!r}"
assert get("FONTCONFIG_FILE"), "missing FONTCONFIG_FILE"
assert b"LD_LIBRARY_PATH" not in env, f"LD_LIBRARY_PATH leaked: {get('LD_LIBRARY_PATH')!r}"
assert b"WAYLAND_DISPLAY" not in env, f"WAYLAND_DISPLAY leaked: {get('WAYLAND_DISPLAY')!r}"
assert shutil.which("chromium", path=get("PATH")), f"chromium missing from host PATH: {get('PATH')!r}"

probe_env = {
    "DISPLAY": get("DISPLAY"),
    "XAUTHORITY": get("XAUTHORITY"),
    "DBUS_SESSION_BUS_ADDRESS": get("DBUS_SESSION_BUS_ADDRESS"),
    "PATH": get("PATH"),
}
subprocess.run(["xdpyinfo"], env=probe_env, check=True, stdout=subprocess.DEVNULL)
a11y = subprocess.run(
    [
        "sudo", "-u", "sandbox", "env",
        f"DISPLAY={get('DISPLAY')}",
        f"XAUTHORITY={get('XAUTHORITY')}",
        f"DBUS_SESSION_BUS_ADDRESS={get('DBUS_SESSION_BUS_ADDRESS')}",
        f"PATH={get('PATH')}",
        "dbus-send", "--session", "--dest=org.a11y.Bus", "--type=method_call",
        "--print-reply", "/org/a11y/bus", "org.a11y.Bus.GetAddress",
    ],
    check=True,
    capture_output=True,
    text=True,
)
assert "unix:" in a11y.stdout, f"unexpected AT-SPI GetAddress output: {a11y.stdout!r}"
print(
    f"desktop-ok pid={pid} display={get('DISPLAY')} dbus={get('DBUS_SESSION_BUS_ADDRESS')} "
    f"chromium={shutil.which('chromium', path=get('PATH'))} import={shutil.which('import', path=get('PATH'))}"
)
PY
"#;

            // Step 4: Live encrypted Iroh RPC to the Bunker + verify supervised desktop env.
            let peer_info = remote
                .dispatch(Request {
                    id: 1,
                    method: "remote_peer_info".to_owned(),
                    send_id: None,
                    params: serde_json::json!([user_id, endpoint_id]),
                })
                .await
                .map_err(|e| format!("remote_peer_info failed: {e}"))?;
            eprintln!("[tf-qual 4/7] Live Iroh RPC remote_peer_info OK: {peer_info}");

            let probe_out = provider
                .exec_guest_pinned(
                    &container_id,
                    &saved_instance_id,
                    desktop_probe_script,
                    DRAIN_TIMEOUT,
                )
                .await
                .map_err(|e| format!("desktop env probe SSH failed: {e}"))?;
            if probe_out.exit_code != 0 {
                return Err(format!(
                    "desktop env probe failed (exit {}): {}",
                    probe_out.exit_code,
                    summarize_stderr(&probe_out.stderr, &probe_out.stdout)
                ));
            }
            eprintln!(
                "[tf-qual 4b/7] Supervised desktop + host env verified: {}",
                probe_out.stdout.trim()
            );

            // Step 5: Stop -> list() while stopped (verify B-02 key retention!) -> Start + auto-re-attest + auto-unlock -> verify Iroh reconnects.
            manager
                .action(SandboxActionRequest {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: container_id.clone(),
                    action: SandboxAction::Stop,
                })
                .await
                .map_err(|e| format!("Stop failed: {e}"))?;
            let listed_stopped = manager.list().await?;
            let stopped_view = listed_stopped
                .computers
                .iter()
                .find(|c| c.resource_key == container_id)
                .ok_or("Stopped Bunker disappeared from SandboxManager::list!")?;
            let saved_while_stopped = store
                .sandbox_provider_resource(
                    account,
                    SandboxProviderKind::TinfoilBunker,
                    &container_id,
                )
                .map_err(|e| format!("store read failed: {e}"))?
                .ok_or("Stopped Bunker row deleted from SQLite!")?;
            if saved_while_stopped.secret_blob.is_none() {
                return Err("Stopped Bunker lost its workspace storage key in SQLite!".into());
            }
            eprintln!(
                "[tf-qual 5a/7] Stopped Bunker list() OK (power_state={:?}, storage_key preserved)",
                stopped_view.power_state
            );
            manager
                .action(SandboxActionRequest {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: container_id.clone(),
                    action: SandboxAction::Start,
                })
                .await
                .map_err(|e| format!("Start + re-unlock failed: {e}"))?;

            let mut reconnected = false;
            for _ in 0..10 {
                if remote
                    .dispatch(Request {
                        id: 2,
                        method: "remote_peer_info".to_owned(),
                        send_id: None,
                        params: serde_json::json!([user_id, endpoint_id]),
                    })
                    .await
                    .is_ok()
                {
                    reconnected = true;
                    break;
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            if !reconnected {
                return Err(
                    "Bunker did not reconnect over Iroh after Stop -> Start + re-unlock".into(),
                );
            }
            eprintln!("[tf-qual 5/7] Stop -> Start + re-attest + re-unlock + Iroh reconnect OK");
            let post_start_probe = provider
                .exec_guest_pinned(
                    &container_id,
                    &saved_instance_id,
                    desktop_probe_script,
                    DRAIN_TIMEOUT,
                )
                .await
                .map_err(|e| format!("post-Start desktop env probe SSH failed: {e}"))?;
            if post_start_probe.exit_code != 0 {
                return Err(format!(
                    "post-Start desktop env probe failed (exit {}): {}",
                    post_start_probe.exit_code,
                    summarize_stderr(&post_start_probe.stderr, &post_start_probe.stdout)
                ));
            }
            eprintln!(
                "[tf-qual 5b/7] Post-Start desktop + host env verified: {}",
                post_start_probe.stdout.trim()
            );

            // Step 6: 4-item encrypted recovery export check + Revoke/Reauthorize check.
            let exported = manager.tinfoil_export_recovery("qual-recovery-pass-42")?;
            if exported.bunker_count == 0 {
                return Err("Recovery export did not include the created Bunker".into());
            }
            let session = backend.remote_session(&user_id).await?;
            let sessions = session
                .list_sessions()
                .await
                .map_err(|e| format!("list_sessions failed: {e}"))?;
            let managed = sessions
                .iter()
                .find(|s| {
                    s.category == "managed_work_host"
                        && s.revoked_at.is_none()
                        && s.host_public_key
                            .as_deref()
                            .is_some_and(|k| k.eq_ignore_ascii_case(&endpoint_id))
                })
                .ok_or("managed_work_host session missing from /v1/sessions")?;
            let managed_sid = uuid::Uuid::parse_str(&managed.session_id)
                .map_err(|e| format!("Invalid session_id: {e}"))?;
            session
                .revoke_managed_host(managed_sid)
                .await
                .map_err(|e| format!("revoke_managed_host failed: {e}"))?;
            let listed_revoked = manager.list().await?;
            let c_rev = listed_revoked
                .computers
                .iter()
                .find(|c| c.resource_key == container_id)
                .ok_or("Bunker missing after revoke")?;
            if !c_rev.reauthorize_needed {
                return Err("Expected reauthorize_needed == true after revoke".into());
            }
            let reauth = manager
                .action(SandboxActionRequest {
                    provider_kind: SandboxProviderKind::TinfoilBunker,
                    resource_key: container_id.clone(),
                    action: SandboxAction::Reauthorize,
                })
                .await
                .map_err(|e| format!("Reauthorize failed: {e}"))?;
            let reauth_ep = reauth
                .computer
                .as_ref()
                .and_then(|c| c.linked_endpoint_id.as_deref())
                .unwrap_or("");
            if !reauth_ep.eq_ignore_ascii_case(&endpoint_id) {
                return Err(format!(
                    "Expected same endpoint_id {endpoint_id} after reauthorize, got {reauth_ep}"
                ));
            }
            eprintln!(
                "[tf-qual 6/7] 4-item recovery export ({} bunker) + Revoke -> Reauthorize (same endpoint) OK",
                exported.bunker_count
            );
            let post_reauth_probe = provider
                .exec_guest_pinned(
                    &container_id,
                    &saved_instance_id,
                    desktop_probe_script,
                    DRAIN_TIMEOUT,
                )
                .await
                .map_err(|e| format!("post-Reauthorize desktop env probe SSH failed: {e}"))?;
            if post_reauth_probe.exit_code != 0 {
                return Err(format!(
                    "post-Reauthorize desktop env probe failed (exit {}): {}",
                    post_reauth_probe.exit_code,
                    summarize_stderr(&post_reauth_probe.stderr, &post_reauth_probe.stdout)
                ));
            }
            eprintln!(
                "[tf-qual 6b/7] Post-Reauthorize desktop + host env verified: {}",
                post_reauth_probe.stdout.trim()
            );

            Ok(())
        }
        .await;

        // Step 7: Unconditional teardown (Delete via SandboxManager + fallback provider delete).
        let delete_res = manager
            .action(SandboxActionRequest {
                provider_kind: SandboxProviderKind::TinfoilBunker,
                resource_key: container_id.clone(),
                action: SandboxAction::Delete,
            })
            .await;
        if delete_res.is_err() {
            let _ = provider.delete_resource(&container_id).await;
        }
        let _ = backend.logout_and_clear(&user_id).await;
        remote.shutdown().await;

        let remaining = provider.list_bunker_containers().await.unwrap_or_default();
        assert!(
            !remaining.iter().any(|r| r.id == container_id),
            "Test Bunker {container_id} was not cleaned up!"
        );
        eprintln!(
            "[tf-qual 7/7] Delete & clean teardown verified (remaining Bunkers: {})",
            remaining.len()
        );

        body_result.expect("Live Dev Tinfoil Bunker qualification failed");
        delete_res.expect("SandboxManager Delete failed");
    }

    #[tokio::test]
    async fn tinfoil_oauth_cancel_hooks_host_cancel_and_api_key_revokes_previous_grant() {
        use axum::routing::{get, post};
        use axum::{Form, Json, Router};
        use std::sync::Mutex;

        let revoked = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let revoked_capture = revoked.clone();
        let mock = Router::new()
            .route(
                "/oauth/token/revoke",
                post(move |Form(form): Form<HashMap<String, String>>| {
                    let revoked_capture = revoked_capture.clone();
                    async move {
                        revoked_capture.lock().unwrap().push((
                            form.get("client_id").cloned().unwrap_or_default(),
                            form.get("token").cloned().unwrap_or_default(),
                        ));
                        axum::http::StatusCode::OK
                    }
                }),
            )
            .route(
                "/api/config-registry/v2/account",
                get(|| async {
                    Json(serde_json::json!({
                        "owner_id": "owner-1",
                        "owner_kind": "organization",
                        "namespaces": ["/maple"],
                        "scope": "https://registry.tinfoil.sh/scopes/abc"
                    }))
                }),
            )
            .route(
                "/api/containers",
                get(|| async { Json(serde_json::json!([])) }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock).await.unwrap();
        });
        let base_url = format!("http://{addr}");

        let temp = tempfile::tempdir().unwrap();
        let backend = Arc::new(LocalBackend::isolated_for_test(temp.path()));
        let store = backend.store().unwrap().clone();
        let account = store.upsert_account("user-oauth-test", 1000).unwrap();
        let tokens = maple_agent::store::records::CredentialTokens {
            access_token: maple_agent::store::records::SecretString::new("acc".into()),
            refresh_token: Some(maple_agent::store::records::SecretString::new("ref".into())),
        };
        store
            .replace_credentials(
                None,
                account,
                backend.remote_api_url(),
                "sess-oauth-1",
                1,
                &tokens,
                1000,
            )
            .unwrap();
        let _ = backend.validate_persisted_auth().await;

        // 1. Host cancel_oauth() must immediately wake & cancel active sandbox OAuth attempts.
        let (epoch, mut rx) = backend.begin_sandbox_oauth_attempt();
        assert_eq!(*rx.borrow(), epoch);
        backend.cancel_oauth();
        rx.changed().await.unwrap();
        assert_ne!(*rx.borrow(), epoch);

        // 2. Saving an Admin API key over a stored legacy ClerkOAuth credential must
        //    cancel any active OAuth attempt and revoke the superseded refresh token.
        let legacy_cred = TinfoilCredential::new_clerk_oauth(
            "clerk_access_old".into(),
            Some("clerk_refresh_old".into()),
            0,
            "clerk_client_legacy".into(),
            base_url.clone(),
            Some("user-oauth-test".into()),
            Some("alice@maple.ai".into()),
            None,
            None,
        )
        .unwrap();
        store
            .save_sandbox_provider_credentials(
                account,
                SandboxProviderKind::TinfoilBunker,
                legacy_cred.to_secret_payload().unwrap(),
                chrono::Utc::now().timestamp_millis(),
            )
            .unwrap();

        let (events, _) = tokio::sync::broadcast::channel(8);
        let receipts = Arc::new(crate::host::receipts::Receipts::new(Arc::clone(&store)));
        let remote = RemoteManager::new(Arc::clone(&backend), events, receipts);
        let manager =
            Arc::new(Manager::new(Arc::clone(&backend), remote).with_tinfoil_api_url(base_url));

        let (epoch2, mut rx2) = backend.begin_sandbox_oauth_attempt();
        let status = manager.tinfoil_save_api_key("admin_new_key").await.unwrap();
        assert!(status.connected);
        assert_eq!(status.auth_mode.as_deref(), Some("admin_api_key"));
        assert_ne!(*rx2.borrow_and_update(), epoch2);
        assert_eq!(
            *revoked.lock().unwrap(),
            vec![(
                "clerk_client_legacy".to_owned(),
                "clerk_refresh_old".to_owned()
            )]
        );
    }
}
