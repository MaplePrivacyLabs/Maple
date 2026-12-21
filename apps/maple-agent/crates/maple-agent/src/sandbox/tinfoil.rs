//! Native Rust Tinfoil standalone Bunker (`NO_MONITOR=1`) provider adapter.
//!
//! Zero external `tinfoil` CLI or `ssh` binary dependency:
//! - Pure-HTTPS controlplane (`https://api.tinfoil.sh`) with dual auth:
//!   first-party Tinfoil OAuth PKCE (`S256`, `scope=bunkers:manage`) via Maple
//!   Work's registered public OAuth App (1-click sign-in for personal or org
//!   accounts) and `admin_...` Admin API key fallback.
//! - Offline hardware + Sigstore attestation verification via `tinfoil-verifier`
//!   v0.3.1 against `Pin::repo("tinfoilsh/confidential-agent-sandbox")` plus
//!   optional private config registry ID (`GET /api/config-registry/v2/account`).
//! - Pure-Rust attested SSH via `russh` pinned byte-for-byte to the endorsed
//!   `host-ssh` SPKI key extracted from verified attestation facts.
//! - Owner workspace unlock over SSH Unix-socket forward (`/run/workspace/owner.sock`
//!   `GET /status` + `POST /unlock`), falling back cleanly to
//!   `/usr/local/bin/workspace-unlock --status` / `--initialize` when socket
//!   forwarding is refused.

use super::oauth::{
    ProviderOAuthConfig, TinfoilAuthContext, configured_tinfoil_oauth_client_id, now_unix_ms,
    refresh_oauth_token,
};
use super::{
    GuestExecOutput, PrivacyTier, ProviderCapabilities, ProviderPowerState,
    ProviderResourceSnapshot, ResumeOutcome, SandboxProvider, SandboxProviderKind,
};
use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rand::RngCore;
use russh::client::Handle;
use russh::keys::ssh_key::private::{Ed25519Keypair, KeypairData};
use russh::keys::ssh_key::public::{EcdsaPublicKey, Ed25519PublicKey, KeyData};
use russh::keys::{PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{ChannelMsg, Disconnect};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use spki::der::Decode as _;
use spki::{ObjectIdentifier, SubjectPublicKeyInfoRef};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tinfoil_verifier::{
    ConfigTrust, KEY_SPKI_V1_FORMAT, PUBLIC_REGISTRY_ID, Pin, Policy, Verifier,
};
use tokio::sync::RwLock;
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const DEFAULT_CONTROLPLANE_URL: &str = "https://api.tinfoil.sh";
pub const TINFOIL_CONSOLE_URL: &str = "https://dash.tinfoil.sh";
pub const DEFAULT_SANDBOX_REPO: &str = "tinfoilsh/confidential-agent-sandbox";
/// Pinned latest stable standalone Bunker release tag (`cvm-version: 0.15.8`)
/// used when GitHub release discovery is unavailable or rate-limited.
pub const DEFAULT_SANDBOX_TAG: &str = "v0.1.60";
pub const SANDBOX_TAG_ENV: &str = "MAPLE_TINFOIL_SANDBOX_TAG";
pub const SANDBOX_OWNER_ENV: &str = "SANDBOX_OWNER_PUBLIC_KEY";
pub const SANDBOX_INSTANCE_ENV: &str = "SANDBOX_INSTANCE_ID";
pub const SANDBOX_NO_MONITOR_ENV: &str = "NO_MONITOR";
pub const SANDBOX_WORKSPACE_SLOT: &str = "workspace";
pub const SANDBOX_LOGIN_USER: &str = "sandbox";
pub const SANDBOX_OWNER_SOCKET: &str = "/run/workspace/owner.sock";
pub const ATTESTED_HOST_KEY_ID: &str = "host-ssh";
/// Controlplane requires workspace_size_gb to be one of: 2, 4, 8, 16, 32, or 64.
pub const DEFAULT_WORKSPACE_SIZE_GB: u32 = 16;

const OID_EC_PUBLIC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const OID_ED25519: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.101.112");

const PROVISION_POLL_INTERVAL: Duration = Duration::from_secs(2);
const PROVISION_TIMEOUT: Duration = Duration::from_secs(300);
const STOP_TIMEOUT: Duration = Duration::from_secs(90);
const DEPLOY_CONFLICT_RETRY_TIMEOUT: Duration = Duration::from_secs(45);
/// Initial LUKS/ext4 workspace format on a brand-new 30 GiB Bunker can take minutes.
const UNLOCK_TIMEOUT: Duration = Duration::from_secs(360);
const POST_UNLOCK_SSH_READY_TIMEOUT: Duration = Duration::from_secs(90);
const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_GUEST_OUTPUT_BYTES: usize = 256 * 1024;
const OAUTH_REFRESH_SKEW_MS: i64 = 60_000;

/// Capability flags for Tinfoil standalone Bunkers.
pub const fn tinfoil_capabilities() -> ProviderCapabilities {
    ProviderCapabilities {
        supports_pause: false,
        supports_stop: true,
        supports_restart: true,
        supports_upgrade: true,
        requires_owner_unlock: true,
        privacy_tier: PrivacyTier::ConfidentialTee,
    }
}

/// Auth mode stored inside `sandbox_provider_credentials` for Tinfoil.
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum TinfoilAuth {
    /// Organization/user `admin_...` API key fallback.
    AdminApiKey { key: String },
    /// First-party Tinfoil OAuth App (`scope=bunkers:manage`) token (`bkr_...`)
    /// for personal or organization accounts.
    BunkerOAuth {
        access_token: String,
        #[zeroize(skip)]
        #[serde(default)]
        expires_at_ms: i64,
        #[zeroize(skip)]
        #[serde(default)]
        client_id: String,
        #[zeroize(skip)]
        #[serde(default)]
        user_id: Option<String>,
        #[zeroize(skip)]
        #[serde(default)]
        email: Option<String>,
        #[zeroize(skip)]
        #[serde(default)]
        context_type: Option<String>,
        #[zeroize(skip)]
        #[serde(default)]
        organization_id: Option<String>,
        #[zeroize(skip)]
        #[serde(default)]
        organization_name: Option<String>,
    },
    /// Legacy Clerk OAuth PKCE (`S256`) token set retained for backward
    /// compatibility with credentials saved by earlier development builds.
    ClerkOAuth {
        access_token: String,
        #[serde(default)]
        refresh_token: Option<String>,
        #[zeroize(skip)]
        #[serde(default)]
        expires_at_ms: i64,
        #[zeroize(skip)]
        #[serde(default)]
        client_id: String,
        #[zeroize(skip)]
        #[serde(default)]
        issuer: String,
        #[zeroize(skip)]
        #[serde(default)]
        user_id: Option<String>,
        #[zeroize(skip)]
        #[serde(default)]
        email: Option<String>,
    },
}

impl std::fmt::Debug for TinfoilAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AdminApiKey { .. } => f
                .debug_struct("AdminApiKey")
                .field("key", &"[REDACTED]")
                .finish(),
            Self::BunkerOAuth {
                expires_at_ms,
                client_id,
                user_id,
                email,
                context_type,
                organization_id,
                organization_name,
                ..
            } => f
                .debug_struct("BunkerOAuth")
                .field("access_token", &"[REDACTED]")
                .field("expires_at_ms", expires_at_ms)
                .field("client_id", client_id)
                .field("user_id", user_id)
                .field("email", email)
                .field("context_type", context_type)
                .field("organization_id", organization_id)
                .field("organization_name", organization_name)
                .finish(),
            Self::ClerkOAuth {
                expires_at_ms,
                client_id,
                user_id,
                email,
                ..
            } => f
                .debug_struct("ClerkOAuth")
                .field("access_token", &"[REDACTED]")
                .field("refresh_token", &"[REDACTED]")
                .field("expires_at_ms", expires_at_ms)
                .field("client_id", client_id)
                .field("user_id", user_id)
                .field("email", email)
                .finish(),
        }
    }
}

/// Host-only Tinfoil credential persisted as an opaque JSON blob in SQLite
/// `sandbox_provider_credentials` (never crosses host → GUI IPC).
#[derive(Clone, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct TinfoilCredential {
    /// Revocable provider login auth (`None` after Disconnect, while preserving
    /// `owner_ed25519_seed` and `registry_id` so existing Bunkers stay unlockable).
    #[serde(default)]
    pub auth: Option<TinfoilAuth>,
    /// 32-byte Ed25519 owner private seed (`umk` identity measured into Bunkers).
    pub owner_ed25519_seed: [u8; 32],
    /// OpenSSH `ssh-ed25519 AAAA...` line derived from `owner_ed25519_seed`.
    #[zeroize(skip)]
    pub owner_public_key: String,
    /// Private config registry URI from `GET /api/config-registry/v2/account`.
    #[zeroize(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_id: Option<String>,
    /// Non-secret account label (e.g. email or `/maple` namespace).
    #[zeroize(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_label: Option<String>,
}

impl std::fmt::Debug for TinfoilCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TinfoilCredential")
            .field("auth", &self.auth)
            .field("owner_ed25519_seed", &"[REDACTED]")
            .field("owner_public_key", &self.owner_public_key)
            .field("registry_id", &self.registry_id)
            .field("account_label", &self.account_label)
            .finish()
    }
}

impl TinfoilCredential {
    pub fn generate_owner_seed() -> Result<[u8; 32], String> {
        let mut seed = [0u8; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut seed)
            .map_err(|_| "Could not generate Tinfoil owner key entropy.".to_owned())?;
        Ok(seed)
    }

    pub fn public_key_from_seed(seed: &[u8; 32]) -> Result<String, String> {
        let kp = Ed25519Keypair::from_seed(seed);
        let pub_key = PublicKey::new(KeyData::Ed25519(kp.public), "");
        pub_key
            .to_openssh()
            .map_err(|e| format!("Could not format Ed25519 OpenSSH public key: {e}"))
    }

    pub fn new_admin_api_key(
        key: impl Into<String>,
        existing_seed: Option<[u8; 32]>,
        existing_registry_id: Option<String>,
    ) -> Result<Self, String> {
        let trimmed = key.into().trim().to_owned();
        if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("Enter a valid Tinfoil API key.".into());
        }
        let seed = match existing_seed {
            Some(s) => s,
            None => Self::generate_owner_seed()?,
        };
        let owner_public_key = Self::public_key_from_seed(&seed)?;
        Ok(Self {
            auth: Some(TinfoilAuth::AdminApiKey { key: trimmed }),
            owner_ed25519_seed: seed,
            owner_public_key,
            registry_id: existing_registry_id,
            account_label: None,
        })
    }

    pub fn new_bunker_oauth(
        access_token: String,
        expires_at_ms: i64,
        client_id: String,
        context: Option<&TinfoilAuthContext>,
        existing_seed: Option<[u8; 32]>,
        existing_registry_id: Option<String>,
    ) -> Result<Self, String> {
        let trimmed = access_token.trim().to_owned();
        if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err("Received an invalid Tinfoil Bunker access token.".into());
        }
        let seed = match existing_seed {
            Some(s) => s,
            None => Self::generate_owner_seed()?,
        };
        let owner_public_key = Self::public_key_from_seed(&seed)?;
        let account_label = context.and_then(TinfoilAuthContext::display_label);
        Ok(Self {
            auth: Some(TinfoilAuth::BunkerOAuth {
                access_token: trimmed,
                expires_at_ms,
                client_id,
                user_id: context.and_then(|c| c.user_id.clone()),
                email: context.and_then(|c| c.email.clone()),
                context_type: context.and_then(|c| c.context_type.clone()),
                organization_id: context
                    .and_then(|c| c.organization.as_ref())
                    .map(|o| o.id.clone())
                    .filter(|s| !s.is_empty()),
                organization_name: context
                    .and_then(|c| c.organization.as_ref())
                    .map(|o| o.name.clone())
                    .filter(|s| !s.is_empty()),
            }),
            owner_ed25519_seed: seed,
            owner_public_key,
            registry_id: existing_registry_id,
            account_label,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_clerk_oauth(
        access_token: String,
        refresh_token: Option<String>,
        expires_at_ms: i64,
        client_id: String,
        issuer: String,
        user_id: Option<String>,
        email: Option<String>,
        existing_seed: Option<[u8; 32]>,
        existing_registry_id: Option<String>,
    ) -> Result<Self, String> {
        let seed = match existing_seed {
            Some(s) => s,
            None => Self::generate_owner_seed()?,
        };
        let owner_public_key = Self::public_key_from_seed(&seed)?;
        let account_label = email.clone();
        Ok(Self {
            auth: Some(TinfoilAuth::ClerkOAuth {
                access_token,
                refresh_token,
                expires_at_ms,
                client_id,
                issuer,
                user_id,
                email,
            }),
            owner_ed25519_seed: seed,
            owner_public_key,
            registry_id: existing_registry_id,
            account_label,
        })
    }

    pub fn is_connected(&self) -> bool {
        self.auth.is_some()
    }

    /// Clear only revocable provider auth on Disconnect, preserving the
    /// irreplaceable `owner_ed25519_seed`, `owner_public_key`, and `registry_id`.
    pub fn clear_auth(&mut self) {
        if let Some(mut old) = self.auth.take() {
            old.zeroize();
        }
        self.account_label = None;
    }

    pub fn auth_mode_label(&self) -> Option<&'static str> {
        match self.auth.as_ref()? {
            TinfoilAuth::AdminApiKey { .. } => Some("admin_api_key"),
            TinfoilAuth::BunkerOAuth { .. } | TinfoilAuth::ClerkOAuth { .. } => Some("oauth"),
        }
    }

    pub fn to_storage_bytes(&self) -> Result<Vec<u8>, String> {
        serde_json::to_vec(self).map_err(|e| format!("Could not encode Tinfoil credentials: {e}"))
    }

    pub fn from_storage_bytes(bytes: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(bytes)
            .map_err(|e| format!("Could not decode stored Tinfoil credentials: {e}"))
    }

    pub fn to_secret_payload(&self) -> Result<crate::store::records::SecretString, String> {
        let json = serde_json::to_string(self)
            .map_err(|e| format!("Could not encode Tinfoil credentials: {e}"))?;
        Ok(crate::store::records::SecretString::new(json))
    }

    pub fn from_secret_payload(
        payload: &crate::store::records::SecretString,
    ) -> Result<Self, String> {
        Self::from_storage_bytes(payload.expose().as_bytes())
    }

    pub fn owner_private_key(&self) -> PrivateKey {
        let kp = Ed25519Keypair::from_seed(&self.owner_ed25519_seed);
        PrivateKey::new(KeypairData::Ed25519(kp), "").expect("valid Ed25519 keypair")
    }
}

/// Non-secret Bunker metadata stored in `sandbox_provider_resources.metadata`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TinfoilBunkerMetadata {
    pub container_id: String,
    pub instance_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ssh_port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
}

/// Verified Bunker attestation facts needed for attested SSH.
#[derive(Clone, Debug)]
pub struct AttestedBunker {
    pub host_key: PublicKey,
    pub freshness_expires_at: Option<SystemTime>,
    pub code_tag: String,
}

/// Result of creating a standalone Bunker (includes non-secret metadata to persist
/// immediately alongside the controller-generated 32-byte `storage_key`).
#[derive(Clone, Debug)]
pub struct CreatedTinfoilBunker {
    pub snapshot: ProviderResourceSnapshot,
    pub metadata: TinfoilBunkerMetadata,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AccountRegistryResponse {
    #[serde(default)]
    pub owner_id: String,
    #[serde(default)]
    pub owner_kind: String,
    #[serde(default)]
    pub namespaces: Vec<String>,
    #[serde(default)]
    pub scope: String,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    T: Default + Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Clone, Debug, Deserialize)]
pub struct TinfoilContainer {
    pub id: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub repo: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub config: String,
    #[serde(default)]
    pub config_name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub status: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub current_tag: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub domain: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub host_name: String,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub ssh_port: u16,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub debug: bool,
    #[serde(default)]
    pub error_message: Option<String>,
    #[serde(default)]
    pub network_policy: Option<serde_json::Value>,
    /// Controlplane returns `variables` either as a base64-encoded JSON string
    /// (e.g. `"e30="`) or as a JSON object.
    #[serde(default)]
    pub variables: Option<serde_json::Value>,
    #[serde(default)]
    pub volumes: Option<HashMap<String, String>>,
}

impl TinfoilContainer {
    pub fn parsed_variables(&self) -> HashMap<String, String> {
        let Some(raw) = &self.variables else {
            return HashMap::new();
        };
        match raw {
            serde_json::Value::Object(map) => map
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
                .collect(),
            serde_json::Value::String(b64) => {
                if let Ok(decoded) = STANDARD.decode(b64.trim())
                    && let Ok(map) = serde_json::from_slice::<HashMap<String, String>>(&decoded)
                {
                    return map;
                }
                HashMap::new()
            }
            _ => HashMap::new(),
        }
    }

    /// Strict filter: only non-debug standalone `confidential-agent-sandbox` Bunkers
    /// (`network_policy == None`, `NO_MONITOR == "1"` when variables are present).
    /// Never matches production inference containers or Perimeters.
    pub fn is_standalone_bunker(&self) -> bool {
        if self.repo != DEFAULT_SANDBOX_REPO || self.debug || self.network_policy.is_some() {
            return false;
        }
        let vars = self.parsed_variables();
        // List view may omit variables on older API revisions; when present,
        // require NO_MONITOR=1 if any variables exist.
        vars.is_empty() || vars.get(SANDBOX_NO_MONITOR_ENV).map(String::as_str) == Some("1")
    }

    pub fn to_snapshot(&self) -> ProviderResourceSnapshot {
        let power_state = map_container_status(&self.status);
        let region = (!self.host_name.trim().is_empty()).then(|| self.host_name.clone());
        ProviderResourceSnapshot {
            provider_kind: SandboxProviderKind::TinfoilBunker,
            resource_key: self.id.clone(),
            vm_name: self.name.clone(),
            pool_id: None,
            region: region.clone(),
            region_display: region,
            power_state,
            tags: vec!["tinfoil-bunker".to_owned()],
        }
    }

    /// Returns `true` when this container's owner public key (from `variables`
    /// or measured `config`) matches `expected_owner_pub`.
    pub fn owner_public_key(&self) -> Option<String> {
        if let Some(pk) = self
            .parsed_variables()
            .get(SANDBOX_OWNER_ENV)
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
        {
            return Some(pk);
        }
        if !self.config.trim().is_empty()
            && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&self.config)
            && let Some(containers) = parsed.get("containers").and_then(|v| v.as_array())
            && containers.len() == 1
        {
            let env = extract_container_env(&containers[0]);
            if let Some(pk) = env
                .get(SANDBOX_OWNER_ENV)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
            {
                return Some(pk);
            }
        }
        None
    }

    pub fn matches_owner_public_key(&self, expected_owner_pub: &str) -> bool {
        let expected = expected_owner_pub.trim();
        !expected.is_empty()
            && self
                .owner_public_key()
                .is_some_and(|actual| actual.trim() == expected)
    }

    pub fn to_metadata(
        &self,
        pinned_instance_id: Option<&str>,
        account: Option<String>,
    ) -> TinfoilBunkerMetadata {
        let vars = self.parsed_variables();
        let instance_id = pinned_instance_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| vars.get(SANDBOX_INSTANCE_ENV).cloned())
            .unwrap_or_default();
        let volume_id = self
            .volumes
            .as_ref()
            .and_then(|v| v.get(SANDBOX_WORKSPACE_SLOT))
            .cloned()
            .filter(|v| !v.is_empty());
        TinfoilBunkerMetadata {
            container_id: self.id.clone(),
            instance_id,
            volume_id,
            domain: (!self.domain.trim().is_empty()).then(|| self.domain.clone()),
            ssh_port: (self.ssh_port > 0).then_some(self.ssh_port),
            host_name: (!self.host_name.trim().is_empty()).then(|| self.host_name.clone()),
            tag: (!self.current_tag.trim().is_empty()).then(|| self.current_tag.clone()),
            account,
        }
    }
}

pub fn map_container_status(status: &str) -> ProviderPowerState {
    match status.trim().to_ascii_lowercase().as_str() {
        "running" => ProviderPowerState::Running,
        "deploying" | "pending" | "starting" | "provisioning" | "creating" | "updating" => {
            ProviderPowerState::Provisioning
        }
        "stopped" | "stopping" => ProviderPowerState::Stopped,
        "failed" | "error" => ProviderPowerState::Error,
        _ => ProviderPowerState::Unknown,
    }
}

#[derive(Debug, Deserialize)]
struct OwnerStatusResponse {
    #[serde(default)]
    protocol: String,
    #[serde(default)]
    instance_id: String,
    #[serde(default)]
    volume: String,
}

#[derive(Debug, Serialize)]
struct OwnerUnlockRequest {
    disk_key: String,
    allow_initialize: bool,
}

/// Workspace lock state reported by a running Bunker's owner service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BunkerWorkspaceState {
    Locked,
    Unlocked,
}

/// Callback invoked whenever Clerk OAuth refreshes tokens so the controller
/// can CAS-persist the rotated tokens into SQLite `sandbox_provider_credentials`.
pub type CredentialPersistHook = Arc<dyn Fn(TinfoilCredential) + Send + Sync>;

pub struct TinfoilProvider {
    http: reqwest::Client,
    base_url: String,
    credential: Arc<RwLock<TinfoilCredential>>,
    persist_hook: Option<CredentialPersistHook>,
}

impl TinfoilProvider {
    pub fn new(credential: TinfoilCredential) -> Result<Self, String> {
        Self::with_base_url(credential, DEFAULT_CONTROLPLANE_URL, None)
    }

    pub fn with_base_url(
        credential: TinfoilCredential,
        base_url: impl Into<String>,
        persist_hook: Option<CredentialPersistHook>,
    ) -> Result<Self, String> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .user_agent("maple-work/sandbox")
            .build()
            .map_err(|e| format!("Could not initialize Tinfoil HTTP client: {e}"))?;
        Ok(Self {
            http,
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            credential: Arc::new(RwLock::new(credential)),
            persist_hook,
        })
    }

    pub async fn credential_snapshot(&self) -> TinfoilCredential {
        self.credential.read().await.clone()
    }

    /// Return a valid bearer token, transparently refreshing Clerk OAuth tokens
    /// when within 60 seconds of expiry.
    async fn bearer_token(&self) -> Result<String, String> {
        let current = self.credential.read().await.clone();
        let Some(auth) = current.auth.as_ref() else {
            return Err(
                "Tinfoil is disconnected. Reconnect your Tinfoil account in Settings.".into(),
            );
        };
        match auth {
            TinfoilAuth::AdminApiKey { key } => Ok(key.clone()),
            TinfoilAuth::BunkerOAuth {
                access_token,
                expires_at_ms,
                ..
            } => {
                if *expires_at_ms > 0 && now_unix_ms() >= *expires_at_ms {
                    return Err(
                        "Tinfoil access expired. Reconnect Tinfoil in Settings → Remote computers."
                            .into(),
                    );
                }
                Ok(access_token.clone())
            }
            TinfoilAuth::ClerkOAuth {
                access_token,
                refresh_token,
                expires_at_ms,
                client_id,
                issuer,
                ..
            } => {
                let now = now_unix_ms();
                if *expires_at_ms == 0 || now + OAUTH_REFRESH_SKEW_MS < *expires_at_ms {
                    return Ok(access_token.clone());
                }
                let Some(rt) = refresh_token.as_deref().filter(|s| !s.is_empty()) else {
                    return Err(
                        "Tinfoil session expired. Please reconnect Tinfoil in Settings.".into(),
                    );
                };
                let cid = if client_id.is_empty() {
                    configured_tinfoil_oauth_client_id().ok_or_else(|| {
                        "Tinfoil OAuth client ID is not configured; reconnect Tinfoil.".to_owned()
                    })?
                } else {
                    client_id.clone()
                };
                let config = ProviderOAuthConfig::tinfoil_clerk_legacy(issuer.clone(), cid);
                let refreshed = refresh_oauth_token(&self.http, &config, rt).await?;
                let new_access = refreshed.access_token.clone();
                let new_refresh = refreshed
                    .refresh_token
                    .clone()
                    .or_else(|| refresh_token.clone());
                let new_expires = refreshed
                    .expires_in
                    .map(|secs| now_unix_ms() + (secs as i64) * 1000)
                    .unwrap_or(0);

                let mut guard = self.credential.write().await;
                if let Some(TinfoilAuth::ClerkOAuth {
                    access_token: a,
                    refresh_token: r,
                    expires_at_ms: exp,
                    ..
                }) = &mut guard.auth
                {
                    *a = new_access.clone();
                    *r = new_refresh;
                    *exp = new_expires;
                }
                let updated = guard.clone();
                drop(guard);
                if let Some(hook) = &self.persist_hook {
                    hook(updated);
                }
                Ok(new_access)
            }
        }
    }

    async fn api_request<T: for<'de> Deserialize<'de>>(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<T, String> {
        let token = self.bearer_token().await?;
        let url = format!("{}{}", self.base_url, path);
        let mut req = self.http.request(method.clone(), &url).bearer_auth(token);
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Tinfoil API {method} {path} failed: {e}"))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("Could not read Tinfoil API response: {e}"))?;
        if !status.is_success() {
            return Err(format_controlplane_error(status.as_u16(), &text));
        }
        serde_json::from_str::<T>(&text)
            .map_err(|e| format!("Invalid JSON from Tinfoil API {path}: {e}"))
    }

    async fn api_request_empty(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&serde_json::Value>,
    ) -> Result<(), String> {
        let token = self.bearer_token().await?;
        let url = format!("{}{}", self.base_url, path);
        let mut req = self.http.request(method.clone(), &url).bearer_auth(token);
        if let Some(b) = body {
            req = req.json(b);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Tinfoil API {method} {path} failed: {e}"))?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(format_controlplane_error(status.as_u16(), &text));
        }
        Ok(())
    }

    pub async fn fetch_auth_context(&self) -> Result<TinfoilAuthContext, String> {
        self.api_request(reqwest::Method::GET, "/api/auth/context", None)
            .await
    }

    pub async fn fetch_account_registry(&self) -> Result<AccountRegistryResponse, String> {
        self.api_request(
            reqwest::Method::GET,
            "/api/config-registry/v2/account",
            None,
        )
        .await
    }

    pub async fn get_container(&self, container_id: &str) -> Result<TinfoilContainer, String> {
        let clean = validate_container_id(container_id)?;
        let row: TinfoilContainer = self
            .api_request(
                reqwest::Method::GET,
                &format!("/api/containers/{clean}"),
                None,
            )
            .await?;
        if !row.id.trim().eq_ignore_ascii_case(clean) {
            return Err(format!(
                "Tinfoil control plane returned unexpected container ID '{}' when polling '{clean}'.",
                row.id
            ));
        }
        Ok(row)
    }

    pub async fn list_bunker_containers(&self) -> Result<Vec<TinfoilContainer>, String> {
        let rows: Vec<TinfoilContainer> = self
            .api_request(reqwest::Method::GET, "/api/containers", None)
            .await?;
        Ok(rows
            .into_iter()
            .filter(TinfoilContainer::is_standalone_bunker)
            .collect())
    }

    /// Resolve the latest published `tinfoilsh/confidential-agent-sandbox` tag:
    /// 1. `MAPLE_TINFOIL_SANDBOX_TAG` env override if set
    /// 2. GitHub public releases API (`releases/latest`)
    /// 3. Pinned `DEFAULT_SANDBOX_TAG` (`v0.1.60`) fallback
    pub async fn resolve_sandbox_tag(&self) -> String {
        if let Ok(tag) = std::env::var(SANDBOX_TAG_ENV) {
            let trimmed = tag.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        let resp = self
            .http
            .get(format!(
                "https://api.github.com/repos/{DEFAULT_SANDBOX_REPO}/releases/latest"
            ))
            .timeout(Duration::from_secs(8))
            .send()
            .await;
        if let Ok(r) = resp
            && r.status().is_success()
            && let Ok(val) = r.json::<serde_json::Value>().await
            && let Some(tag) = val.get("tag_name").and_then(|v| v.as_str())
        {
            let trimmed = tag.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        DEFAULT_SANDBOX_TAG.to_owned()
    }

    /// Create a standalone Bunker (`NO_MONITOR=1`, `owner_key_mode: "umk"`,
    /// no `network_policy`) and poll until `running` (or surface `error_message`
    /// immediately on `failed`).
    pub async fn create_bunker(
        &self,
        requested_name: Option<&str>,
    ) -> Result<CreatedTinfoilBunker, String> {
        let tag = self.resolve_sandbox_tag().await;
        let instance_id = Uuid::new_v4().to_string();
        let cred = self.credential.read().await.clone();
        let name = sanitize_bunker_name(requested_name);

        let body = serde_json::json!({
            "name": name,
            "repo": DEFAULT_SANDBOX_REPO,
            "tag": tag,
            "owner_key_mode": "umk",
            "workspace_size_gb": DEFAULT_WORKSPACE_SIZE_GB,
            "variables": {
                SANDBOX_NO_MONITOR_ENV: "1",
                SANDBOX_INSTANCE_ENV: instance_id,
                SANDBOX_OWNER_ENV: cred.owner_public_key,
            }
        });

        log::info!("Creating Tinfoil Bunker with tag {tag}");
        let created: TinfoilContainer = self
            .api_request(reqwest::Method::POST, "/api/containers", Some(&body))
            .await?;
        log::info!(
            "Created Tinfoil Bunker {} (status={}); waiting for running",
            created.id,
            created.status
        );

        let running = self
            .wait_until_running(&created.id, PROVISION_TIMEOUT)
            .await?;
        log::info!(
            "Tinfoil Bunker {} is running on host {:?} (tag={})",
            running.id,
            running.host_name,
            running.current_tag
        );
        let metadata = running.to_metadata(Some(&instance_id), cred.account_label.clone());
        let snapshot = running.to_snapshot();
        Ok(CreatedTinfoilBunker { snapshot, metadata })
    }

    pub async fn wait_until_running(
        &self,
        container_id: &str,
        timeout: Duration,
    ) -> Result<TinfoilContainer, String> {
        let deadline = Instant::now() + timeout;
        loop {
            let row = self.get_container(container_id).await?;
            match row.status.trim().to_ascii_lowercase().as_str() {
                "running" => {
                    if !row.domain.trim().is_empty() && row.ssh_port > 0 {
                        return Ok(row);
                    }
                }
                "failed" | "error" => {
                    let msg = row
                        .error_message
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("Bunker deployment failed on Tinfoil.");
                    log::warn!(
                        "Tinfoil Bunker {} entered {} state: {msg}",
                        row.id,
                        row.status
                    );
                    return Err(format!("Tinfoil Bunker failed to start: {msg}"));
                }
                "stopped" => {
                    return Err("Tinfoil Bunker stopped before reaching running state.".into());
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "Timed out waiting for Tinfoil Bunker '{}' to boot (last status: {}).",
                    row.name, row.status
                ));
            }
            tokio::time::sleep(PROVISION_POLL_INTERVAL).await;
        }
    }

    pub async fn wait_until_stopped(
        &self,
        container_id: &str,
        timeout: Duration,
    ) -> Result<(), String> {
        let deadline = Instant::now() + timeout;
        loop {
            let row = self.get_container(container_id).await?;
            match row.status.trim().to_ascii_lowercase().as_str() {
                "stopped" => return Ok(()),
                "failed" | "error" => return Ok(()),
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "Timed out waiting for Tinfoil Bunker '{}' to stop (last status: {}).",
                    row.name, row.status
                ));
            }
            tokio::time::sleep(PROVISION_POLL_INTERVAL).await;
        }
    }

    /// Fetch and verify a standalone Bunker's attestation document via
    /// Controlplane relay (`GET /api/containers/{id}/owner/attestation?nonce=<hex>`)
    /// using `tinfoil-verifier` v0.3.1, returning the endorsed `host-ssh` key.
    ///
    /// Validates the measured `container.config` JSON (workload image,
    /// `NO_MONITOR=1`, controller `SANDBOX_OWNER_PUBLIC_KEY`, and locally
    /// persisted `SANDBOX_INSTANCE_ID`) before hashing it into `Pin::project`.
    pub async fn attest_bunker(
        &self,
        container: &TinfoilContainer,
        expected_instance_id: &str,
    ) -> Result<AttestedBunker, String> {
        let clean = validate_container_id(&container.id)?;
        let (registry_id, owner_pub) = {
            let guard = self.credential.read().await;
            (guard.registry_id.clone(), guard.owner_public_key.clone())
        };
        let pin = build_attestation_pin(container, &owner_pub, expected_instance_id)?;
        let nonce = tinfoil_verifier::random_nonce()
            .map_err(|e| format!("Could not generate attestation nonce: {e}"))?;
        let nonce_hex = hex::encode(nonce);
        let path = format!("/api/containers/{clean}/owner/attestation?nonce={nonce_hex}");
        let token = self.bearer_token().await?;
        let url = format!("{}{}", self.base_url, path);
        let resp = self
            .http
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|e| format!("Could not fetch Bunker attestation: {e}"))?;
        let status = resp.status();
        let doc_bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("Could not read Bunker attestation document: {e}"))?;
        if !status.is_success() {
            let body = String::from_utf8_lossy(&doc_bytes);
            return Err(format!(
                "Bunker attestation fetch failed: {}",
                format_controlplane_error(status.as_u16(), &body)
            ));
        }

        verify_bunker_attestation_bytes(&doc_bytes, &nonce, &pin, registry_id.as_deref())
    }

    /// Open a native `russh` session to a running standalone Bunker, pinned
    /// byte-for-byte to the attested `host-ssh` public key.
    async fn connect_attested_ssh(
        &self,
        container: &TinfoilContainer,
        attested: &AttestedBunker,
    ) -> Result<Handle<PinnedHostHandler>, String> {
        if let Some(exp) = attested.freshness_expires_at
            && SystemTime::now() >= exp
        {
            return Err("Bunker attestation expired before connecting; retry verification.".into());
        }
        if container.domain.trim().is_empty() || container.ssh_port == 0 {
            return Err("Bunker does not have a published SSH address yet.".into());
        }
        let addr = format!("{}:{}", container.domain.trim(), container.ssh_port);
        let config = Arc::new(russh::client::Config {
            inactivity_timeout: Some(Duration::from_secs(300)),
            keepalive_interval: Some(Duration::from_secs(15)),
            ..Default::default()
        });
        let handler = PinnedHostHandler {
            expected_key: attested.host_key.clone(),
        };
        let mut session = tokio::time::timeout(
            SSH_CONNECT_TIMEOUT,
            russh::client::connect(config, addr.as_str(), handler),
        )
        .await
        .map_err(|_| format!("Timed out connecting via SSH to Bunker {addr}."))?
        .map_err(|e| format!("Attested SSH connection to {addr} failed: {e}"))?;

        let owner_key = self.credential.read().await.owner_private_key();
        let auth = session
            .authenticate_publickey(
                SANDBOX_LOGIN_USER,
                PrivateKeyWithHashAlg::new(Arc::new(owner_key), None),
            )
            .await
            .map_err(|e| format!("Tinfoil Bunker owner SSH authentication failed: {e}"))?;
        if !auth.success() {
            return Err("Tinfoil Bunker rejected this controller's owner SSH key.".into());
        }
        Ok(session)
    }

    /// Verify that `container_id` is a standalone Bunker owned by this
    /// controller before issuing any mutating or guest-exec operation.
    async fn assert_owned_standalone_bunker(
        &self,
        container_id: &str,
    ) -> Result<TinfoilContainer, String> {
        let container = self.get_container(container_id).await?;
        if !container.is_standalone_bunker() {
            return Err(format!(
                "Refusing action on '{}': container is not a standalone Maple-managed Tinfoil Bunker.",
                container.name
            ));
        }
        let owner_pub = self.credential.read().await.owner_public_key.clone();
        if !container.matches_owner_public_key(&owner_pub) {
            return Err(format!(
                "Refusing action on '{}': Bunker belongs to a different owner key.",
                container.name
            ));
        }
        Ok(container)
    }

    /// Check whether a running Bunker's encrypted `/workspace` is locked or unlocked.
    pub async fn check_workspace_state(
        &self,
        container_id: &str,
        expected_instance_id: &str,
    ) -> Result<BunkerWorkspaceState, String> {
        let container = self.assert_owned_standalone_bunker(container_id).await?;
        if !container.status.trim().eq_ignore_ascii_case("running") {
            return Err(format!(
                "Bunker is not running (status: {}).",
                container.status
            ));
        }
        let attested = self.attest_bunker(&container, expected_instance_id).await?;
        let session = self.connect_attested_ssh(&container, &attested).await?;
        let state = probe_workspace_state(&session, expected_instance_id).await;
        let _ = session
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;
        state
    }

    /// Attest a running standalone Bunker, unlock its encrypted `/workspace`
    /// with the 32-byte `storage_key` (if currently locked), and wait for the
    /// post-unlock `systemd` `sshd` to accept attested SSH commands.
    pub async fn attest_and_unlock_workspace(
        &self,
        container_id: &str,
        storage_key: &[u8; 32],
        expected_instance_id: &str,
    ) -> Result<AttestedBunker, String> {
        let container = self.assert_owned_standalone_bunker(container_id).await?;
        if !container.status.trim().eq_ignore_ascii_case("running") {
            return Err(format!(
                "Bunker '{}' is not running (status: {}).",
                container.name, container.status
            ));
        }
        let attested = self.attest_bunker(&container, expected_instance_id).await?;
        let session = self.connect_attested_ssh(&container, &attested).await?;
        let state = probe_workspace_state(&session, expected_instance_id).await?;
        if state == BunkerWorkspaceState::Unlocked {
            let _ = session
                .disconnect(Disconnect::ByApplication, "", "en")
                .await;
            return Ok(attested);
        }

        // Unlock via owner socket forward first, falling back to workspace-unlock CLI.
        let unlock_res = unlock_via_owner_socket(&session, storage_key).await;
        match unlock_res {
            Ok(()) => {}
            Err(OwnerSocketError::ChannelRefused) => {
                unlock_via_cli_fallback(&session, storage_key, expected_instance_id).await?;
            }
            Err(OwnerSocketError::Other(err)) => return Err(err),
        }
        let _ = session
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;

        // entrypoint.sh kills bootstrap sshd and execs /sbin/init (systemd) after
        // unlock, reusing the same attested host-ssh key. Wait for the full guest
        // sshd to accept normal shell commands.
        self.wait_for_unlocked_ssh(&container, &attested).await?;
        Ok(attested)
    }

    /// Execute a script inside a running Bunker after attesting against its
    /// locally persisted `SANDBOX_INSTANCE_ID`.
    pub async fn exec_guest_pinned(
        &self,
        resource_key: &str,
        expected_instance_id: &str,
        script: &str,
        timeout: Duration,
    ) -> Result<GuestExecOutput, String> {
        let container = self.assert_owned_standalone_bunker(resource_key).await?;
        if !container.status.trim().eq_ignore_ascii_case("running") {
            return Err(format!(
                "Bunker '{}' is not running (status: {}).",
                container.name, container.status
            ));
        }
        let attested = self.attest_bunker(&container, expected_instance_id).await?;
        let session = self.connect_attested_ssh(&container, &attested).await?;
        let out = run_ssh_command(&session, "bash -s", Some(script.as_bytes()), timeout).await;
        let _ = session
            .disconnect(Disconnect::ByApplication, "", "en")
            .await;
        out
    }

    async fn start_resource_with_retry(
        &self,
        resource_key: &str,
        conflict_retry_timeout: Duration,
        poll_interval: Duration,
    ) -> Result<(), String> {
        let clean = validate_container_id(resource_key)?;
        let container = self.assert_owned_standalone_bunker(clean).await?;
        let status = container.status.trim().to_ascii_lowercase();
        if matches!(
            status.as_str(),
            "running"
                | "deploying"
                | "pending"
                | "starting"
                | "provisioning"
                | "creating"
                | "updating"
        ) {
            let _ = self.wait_until_running(clean, PROVISION_TIMEOUT).await?;
            return Ok(());
        }
        if status == "stopping" {
            log::info!("Tinfoil Bunker {clean} is still stopping; waiting before deploying");
            self.wait_until_stopped(clean, STOP_TIMEOUT).await?;
        }
        let body = serde_json::json!({});
        let deploy_path = format!("/api/containers/{clean}/deploy");
        let deadline = Instant::now() + conflict_retry_timeout;
        loop {
            match self
                .api_request::<serde_json::Value>(reqwest::Method::POST, &deploy_path, Some(&body))
                .await
            {
                Ok(_) => break,
                Err(err) if is_stop_in_progress_conflict(&err) && Instant::now() < deadline => {
                    log::info!(
                        "Tinfoil Bunker {clean} deploy deferred while stop completes; retrying"
                    );
                    tokio::time::sleep(poll_interval).await;
                }
                Err(err) => return Err(err),
            }
        }
        let _ = self.wait_until_running(clean, PROVISION_TIMEOUT).await?;
        Ok(())
    }

    async fn wait_for_unlocked_ssh(
        &self,
        container: &TinfoilContainer,
        attested: &AttestedBunker,
    ) -> Result<(), String> {
        let deadline = Instant::now() + POST_UNLOCK_SSH_READY_TIMEOUT;
        let mut last_err = String::new();
        while Instant::now() < deadline {
            match self.connect_attested_ssh(container, attested).await {
                Ok(session) => {
                    let check = run_ssh_command(
                        &session,
                        "test -d /workspace && echo maple-bunker-ready",
                        None,
                        Duration::from_secs(10),
                    )
                    .await;
                    let _ = session
                        .disconnect(Disconnect::ByApplication, "", "en")
                        .await;
                    match check {
                        Ok(out)
                            if out.exit_code == 0 && out.stdout.contains("maple-bunker-ready") =>
                        {
                            return Ok(());
                        }
                        Ok(out) => {
                            last_err = format!(
                                "post-unlock probe exited {} ({})",
                                out.exit_code,
                                out.stderr.trim()
                            );
                        }
                        Err(e) => last_err = e,
                    }
                }
                Err(e) => last_err = e,
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
        Err(format!(
            "Bunker unlocked, but post-unlock SSH did not become ready in time: {last_err}"
        ))
    }
}

#[async_trait]
impl SandboxProvider for TinfoilProvider {
    fn kind(&self) -> SandboxProviderKind {
        SandboxProviderKind::TinfoilBunker
    }

    fn capabilities(&self) -> ProviderCapabilities {
        tinfoil_capabilities()
    }

    async fn verify_credentials(&self) -> Result<String, String> {
        let is_bunker_oauth = matches!(
            self.credential.read().await.auth,
            Some(TinfoilAuth::BunkerOAuth { .. })
        );
        let auth_context = if is_bunker_oauth {
            Some(self.fetch_auth_context().await?)
        } else {
            None
        };
        let account = self.fetch_account_registry().await?;
        // Also verify container listing works with this token.
        let _ = self.list_bunker_containers().await?;

        let label = {
            let mut guard = self.credential.write().await;
            let scope = account.scope.trim();
            if !scope.is_empty() {
                if let Some(existing) = guard
                    .registry_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    && existing != scope
                {
                    return Err(format!(
                        "Tinfoil credentials belong to a different config registry ({scope}) than this account's pinned registry ({existing})."
                    ));
                }
                guard.registry_id = Some(scope.to_owned());
            }
            if let (
                Some(ctx),
                Some(TinfoilAuth::BunkerOAuth {
                    user_id,
                    email,
                    context_type,
                    organization_id,
                    organization_name,
                    ..
                }),
            ) = (auth_context.as_ref(), guard.auth.as_mut())
            {
                if ctx.user_id.is_some() {
                    *user_id = ctx.user_id.clone();
                }
                if ctx.email.is_some() {
                    *email = ctx.email.clone();
                }
                if ctx.context_type.is_some() {
                    *context_type = ctx.context_type.clone();
                }
                *organization_id = ctx
                    .organization
                    .as_ref()
                    .map(|o| o.id.clone())
                    .filter(|s| !s.is_empty());
                *organization_name = ctx
                    .organization
                    .as_ref()
                    .map(|o| o.name.clone())
                    .filter(|s| !s.is_empty());
            }
            let derived = auth_context
                .as_ref()
                .and_then(TinfoilAuthContext::display_label)
                .or_else(|| match guard.auth.as_ref() {
                    Some(TinfoilAuth::BunkerOAuth {
                        email,
                        organization_name,
                        ..
                    }) => {
                        let e = email.as_deref().map(str::trim).filter(|s| !s.is_empty());
                        let org = organization_name
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty());
                        match (e, org) {
                            (Some(e), Some(o)) => Some(format!("{e} ({o})")),
                            (Some(e), None) => Some(e.to_owned()),
                            (None, Some(o)) => Some(o.to_owned()),
                            (None, None) => None,
                        }
                    }
                    Some(TinfoilAuth::ClerkOAuth { email: Some(e), .. }) if !e.is_empty() => {
                        Some(e.clone())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| {
                    account
                        .namespaces
                        .first()
                        .cloned()
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| {
                            if !account.owner_id.is_empty() {
                                let short_id: String = account.owner_id.chars().take(8).collect();
                                format!("{} ({short_id})", account.owner_kind)
                            } else {
                                "Tinfoil account".to_owned()
                            }
                        })
                });
            guard.account_label = Some(derived.clone());
            let updated = guard.clone();
            drop(guard);
            if let Some(hook) = &self.persist_hook {
                hook(updated);
            }
            derived
        };
        Ok(label)
    }

    async fn list_resources(&self) -> Result<Vec<ProviderResourceSnapshot>, String> {
        let owner_pub = self.credential.read().await.owner_public_key.clone();
        let rows = self.list_bunker_containers().await?;
        Ok(rows
            .iter()
            .filter(|c| c.matches_owner_public_key(&owner_pub))
            .map(TinfoilContainer::to_snapshot)
            .collect())
    }

    async fn create_resource(
        &self,
        requested_name: Option<&str>,
    ) -> Result<ProviderResourceSnapshot, String> {
        Ok(self.create_bunker(requested_name).await?.snapshot)
    }

    async fn start_resource(&self, resource_key: &str) -> Result<(), String> {
        self.start_resource_with_retry(
            resource_key,
            DEPLOY_CONFLICT_RETRY_TIMEOUT,
            PROVISION_POLL_INTERVAL,
        )
        .await
    }

    async fn pause_resource(&self, _resource_key: &str) -> Result<(), String> {
        Err("Tinfoil Bunkers do not support Pause. Use Stop instead.".into())
    }

    async fn resume_resource(&self, _resource_key: &str) -> Result<ResumeOutcome, String> {
        Err("Tinfoil Bunkers do not support Resume. Use Start instead.".into())
    }

    async fn stop_resource(&self, resource_key: &str) -> Result<(), String> {
        let clean = validate_container_id(resource_key)?;
        let _ = self.assert_owned_standalone_bunker(clean).await?;
        let _: serde_json::Value = self
            .api_request(
                reqwest::Method::POST,
                &format!("/api/containers/{clean}/stop"),
                None,
            )
            .await?;
        self.wait_until_stopped(clean, STOP_TIMEOUT).await
    }

    async fn restart_resource(&self, resource_key: &str) -> Result<(), String> {
        self.stop_resource(resource_key).await?;
        self.start_resource(resource_key).await
    }

    async fn delete_resource(&self, resource_key: &str) -> Result<(), String> {
        let clean = validate_container_id(resource_key)?;
        let _ = self.assert_owned_standalone_bunker(clean).await?;
        self.api_request_empty(
            reqwest::Method::DELETE,
            &format!("/api/containers/{clean}"),
            None,
        )
        .await
    }

    async fn exec_guest(
        &self,
        _resource_key: &str,
        _script: &str,
        _timeout: Duration,
    ) -> Result<GuestExecOutput, String> {
        Err(
            "Tinfoil Bunker guest commands require a locally persisted instance_id pin via exec_guest_pinned."
                .into(),
        )
    }
}

struct PinnedHostHandler {
    expected_key: PublicKey,
}

impl russh::client::Handler for PinnedHostHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => {
                Ok(key.key_data() == self.expected_key.key_data())
            }
            PublicKeyOrCertificate::Certificate(_) => Ok(false),
        }
    }
}

/// Extract environment key/value pairs from a canonical Tinfoil container JSON
/// object (`env: ["KEY", {"KEY": "VALUE"}, "KEY=VALUE"]` or map form).
fn extract_container_env(container: &serde_json::Value) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Some(env) = container.get("env") else {
        return out;
    };
    let stringify = |v: &serde_json::Value| -> Option<String> {
        match v {
            serde_json::Value::String(s) => Some(s.clone()),
            serde_json::Value::Bool(b) => Some(b.to_string()),
            serde_json::Value::Number(n) => Some(n.to_string()),
            _ => None,
        }
    };
    match env {
        serde_json::Value::Array(items) => {
            for item in items {
                match item {
                    serde_json::Value::Object(map) => {
                        for (k, v) in map {
                            if let Some(val) = stringify(v) {
                                out.insert(k.clone(), val);
                            }
                        }
                    }
                    serde_json::Value::String(s) => {
                        if let Some((k, v)) = s.split_once('=') {
                            out.insert(k.to_owned(), v.to_owned());
                        }
                    }
                    _ => {}
                }
            }
        }
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                if let Some(val) = stringify(v) {
                    out.insert(k.clone(), val);
                }
            }
        }
        _ => {}
    }
    out
}

/// Validate the four security-critical fields of a standalone Bunker's measured
/// `container.config` JSON before hashing it into `Pin::project`:
/// 1. Single container whose pinned image is `tinfoilsh/confidential-agent-sandbox@sha256:<64hex>`
///    (and matching GitHub provenance repo when a `provenance` block is present).
/// 2. `NO_MONITOR` is strictly `"1"` (matching Tinfoil `v0.1.60` `entrypoint.sh`/`main.go`).
/// 3. `SANDBOX_OWNER_PUBLIC_KEY` exactly equals this controller's Ed25519 owner public key.
/// 4. `SANDBOX_INSTANCE_ID` is non-empty and matches the required locally persisted
///    `expected_instance_id`.
///
/// Extra/future config fields added by Tinfoil are intentionally ignored so Bunker upgrades
/// remain non-brittle while preventing a compromised control plane from substituting workloads.
pub fn validate_bunker_config(
    config_json: &str,
    expected_owner_pub: &str,
    expected_instance_id: &str,
) -> Result<String, String> {
    if config_json.trim().is_empty() {
        return Err("Bunker container is missing its measured config body.".into());
    }
    let parsed: serde_json::Value = serde_json::from_str(config_json)
        .map_err(|e| format!("Bunker measured config is not valid JSON: {e}"))?;
    let containers = parsed
        .get("containers")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "Bunker measured config is missing its `containers` array.".to_owned())?;
    if containers.len() != 1 {
        return Err(format!(
            "Bunker measured config must declare exactly 1 container (found {}).",
            containers.len()
        ));
    }
    let container = &containers[0];
    let image = container
        .get("image")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let digest = image
        .strip_prefix("ghcr.io/tinfoilsh/confidential-agent-sandbox@sha256:")
        .or_else(|| image.strip_prefix("tinfoilsh/confidential-agent-sandbox@sha256:"))
        .ok_or_else(|| {
            format!(
                "Bunker measured config runs unexpected container image '{image}' (expected tinfoilsh/confidential-agent-sandbox@sha256:...)."
            )
        })?;
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("Bunker measured config image does not pin a valid SHA-256 digest.".into());
    }
    if let Some(prov_repo) = container
        .get("provenance")
        .and_then(|p| p.get("github"))
        .and_then(|g| g.get("repository"))
        .and_then(|r| r.as_str())
        && prov_repo != DEFAULT_SANDBOX_REPO
    {
        return Err(format!(
            "Bunker measured config provenance repository '{prov_repo}' does not match '{DEFAULT_SANDBOX_REPO}'."
        ));
    }

    let env = extract_container_env(container);
    let no_monitor = env
        .get(SANDBOX_NO_MONITOR_ENV)
        .map(|s| s.trim())
        .unwrap_or("");
    if no_monitor != "1" {
        return Err("Bunker measured config does not enforce NO_MONITOR=1.".into());
    }

    let expected_owner = expected_owner_pub.trim();
    let actual_owner = env.get(SANDBOX_OWNER_ENV).map(|s| s.trim()).unwrap_or("");
    if expected_owner.is_empty() || actual_owner != expected_owner {
        return Err(
            "Bunker measured config SANDBOX_OWNER_PUBLIC_KEY does not match this controller's owner key."
                .into(),
        );
    }

    let expected_id = expected_instance_id.trim();
    if expected_id.is_empty() {
        return Err(
            "Refusing Bunker attestation: this controller has no locally pinned SANDBOX_INSTANCE_ID for this Bunker. Import your Tinfoil recovery bundle first."
                .into(),
        );
    }
    let actual_instance = env
        .get(SANDBOX_INSTANCE_ENV)
        .map(|s| s.trim())
        .unwrap_or("");
    if actual_instance.is_empty() {
        return Err("Bunker measured config is missing SANDBOX_INSTANCE_ID.".into());
    }
    if !actual_instance.eq_ignore_ascii_case(expected_id) {
        return Err(
            "Bunker measured config SANDBOX_INSTANCE_ID does not match the saved Bunker instance."
                .into(),
        );
    }
    Ok(actual_instance.to_owned())
}

/// Build the exact `tinfoil_verifier::Pin` for a Bunker container.
///
/// Managed Bunkers published through Tinfoil's config registry carry
/// `config_name` (`/<org>/<project>/<revision>`) and the measured JSON `config`.
/// We validate the security-critical fields of `config` BEFORE hashing it into
/// `Pin::project("<org>/<project>@<revision>@sha256:<hex>")` so an untrusted
/// control plane cannot substitute an arbitrary endorsed workload.
pub fn build_attestation_pin(
    container: &TinfoilContainer,
    expected_owner_pub: &str,
    expected_instance_id: &str,
) -> Result<Pin, String> {
    let config_name = container
        .config_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            "Bunker container is missing its measured config_name registry reference.".to_owned()
        })?;
    let _ = validate_bunker_config(&container.config, expected_owner_pub, expected_instance_id)?;
    let digest = hex::encode(Sha256::digest(container.config.as_bytes()));
    let trimmed = config_name.trim_start_matches('/');
    let (identity, revision) = trimmed
        .rsplit_once('/')
        .ok_or_else(|| format!("Invalid Tinfoil config_name reference '{config_name}'."))?;
    if identity.is_empty() || revision.is_empty() {
        return Err(format!(
            "Invalid Tinfoil config_name reference '{config_name}'."
        ));
    }
    let project_ref = format!("{identity}@{revision}@sha256:{digest}");
    Ok(Pin::project(project_ref))
}

/// Offline verify a Tinfoil v3 attestation document and extract its endorsed
/// `host-ssh` SPKI public key.
pub fn verify_bunker_attestation_bytes(
    document: &[u8],
    nonce: &[u8],
    pin: &Pin,
    private_registry_id: Option<&str>,
) -> Result<AttestedBunker, String> {
    let config_trust = match private_registry_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) if id != PUBLIC_REGISTRY_ID => ConfigTrust::Registries(vec![id.to_owned()]),
        _ => ConfigTrust::PublicRegistry,
    };
    let verifier = Verifier::new(config_trust, Policy::default())
        .map_err(|e| format!("Could not construct Tinfoil attestation verifier: {e}"))?;
    let report = verifier
        .verify_v3(document, nonce, pin)
        .map_err(|e| format!("Tinfoil Bunker attestation verification failed: {e}"))?;
    let facts = report
        .verified_facts()
        .ok_or_else(|| "Tinfoil attestation report did not produce verified facts.".to_owned())?;
    let spki_hex = facts
        .crypto_material_data(ATTESTED_HOST_KEY_ID, KEY_SPKI_V1_FORMAT)
        .ok_or_else(|| {
            format!("Bunker attestation does not endorse an attested '{ATTESTED_HOST_KEY_ID}' key.")
        })?;
    let spki_der = hex::decode(spki_hex.trim())
        .map_err(|e| format!("Attested host-ssh key is not valid hex: {e}"))?;
    let host_key = parse_spki_ssh_public_key(&spki_der)?;
    Ok(AttestedBunker {
        host_key,
        freshness_expires_at: facts.freshness_expires_at(),
        code_tag: facts.code_tag().to_owned(),
    })
}

/// Convert a DER-encoded SubjectPublicKeyInfo (`key.spki.v1`) into an OpenSSH
/// `PublicKey`, supporting ECDSA (P-256/P-384/P-521) and Ed25519.
pub fn parse_spki_ssh_public_key(spki_der: &[u8]) -> Result<PublicKey, String> {
    let spki = SubjectPublicKeyInfoRef::from_der(spki_der)
        .map_err(|e| format!("Attested host-ssh key is not valid SPKI DER: {e}"))?;
    let key_bytes = spki
        .subject_public_key
        .as_bytes()
        .ok_or_else(|| "Attested host-ssh SPKI bit string is not byte-aligned.".to_owned())?;

    if spki.algorithm.oid == OID_ED25519 {
        let ed = Ed25519PublicKey::try_from(key_bytes)
            .map_err(|e| format!("Invalid Ed25519 SPKI host key: {e}"))?;
        return Ok(PublicKey::new(KeyData::Ed25519(ed), ""));
    }
    if spki.algorithm.oid == OID_EC_PUBLIC_KEY {
        let ec = EcdsaPublicKey::from_sec1_bytes(key_bytes)
            .map_err(|e| format!("Invalid ECDSA SPKI host key: {e}"))?;
        return Ok(PublicKey::new(KeyData::Ecdsa(ec), ""));
    }
    Err(format!(
        "Unsupported attested host-ssh key algorithm OID: {}",
        spki.algorithm.oid
    ))
}

enum OwnerSocketError {
    ChannelRefused,
    Other(String),
}

async fn owner_socket_http(
    session: &Handle<PinnedHostHandler>,
    method: &str,
    path: &str,
    json_body: Option<&[u8]>,
    timeout: Duration,
) -> Result<Vec<u8>, OwnerSocketError> {
    let mut channel = session
        .channel_open_direct_streamlocal(SANDBOX_OWNER_SOCKET)
        .await
        .map_err(|_| OwnerSocketError::ChannelRefused)?;

    let req = match json_body {
        Some(body) => {
            let mut buf = format!(
                "{method} {path} HTTP/1.1\r\nHost: sandbox\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            buf.extend_from_slice(body);
            buf
        }
        None => format!("{method} {path} HTTP/1.1\r\nHost: sandbox\r\nConnection: close\r\n\r\n")
            .into_bytes(),
    };
    channel
        .data(req.as_slice())
        .await
        .map_err(|e| OwnerSocketError::Other(format!("Failed writing to owner socket: {e}")))?;
    let _ = channel.eof().await;

    let mut raw = Vec::new();
    let read_res = tokio::time::timeout(timeout, async {
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    if raw.len() + data.len() > MAX_GUEST_OUTPUT_BYTES {
                        return Err(OwnerSocketError::Other(
                            "Owner socket reply exceeded size limit.".into(),
                        ));
                    }
                    raw.extend_from_slice(&data);
                }
                ChannelMsg::Eof | ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok(())
    })
    .await;
    match read_res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(e),
        Err(_) => {
            return Err(OwnerSocketError::Other(format!(
                "Owner socket call {method} {path} timed out."
            )));
        }
    }

    parse_http_response_body(&raw).map_err(OwnerSocketError::Other)
}

fn parse_http_response_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut resp = httparse::Response::new(&mut headers);
    let body_offset = match resp
        .parse(raw)
        .map_err(|e| format!("Invalid HTTP response from owner socket: {e}"))?
    {
        httparse::Status::Complete(n) => n,
        httparse::Status::Partial => {
            return Err("Incomplete HTTP response from owner socket.".into());
        }
    };
    let code = resp.code.unwrap_or(0);
    let body = &raw[body_offset..];
    let is_chunked = resp.headers.iter().any(|h| {
        h.name.eq_ignore_ascii_case("transfer-encoding")
            && String::from_utf8_lossy(h.value)
                .to_ascii_lowercase()
                .contains("chunked")
    });
    let decoded = if is_chunked {
        decode_chunked_body(body)?
    } else {
        body.to_vec()
    };
    if !(200..300).contains(&code) {
        let msg = String::from_utf8_lossy(&decoded).trim().to_owned();
        return Err(format!("Bunker owner service returned HTTP {code}: {msg}"));
    }
    Ok(decoded)
}

fn decode_chunked_body(mut input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") else {
            return Err("Malformed chunked response from owner socket.".into());
        };
        let size_str = std::str::from_utf8(&input[..crlf])
            .map_err(|_| "Invalid chunk size encoding.".to_owned())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| "Invalid hex chunk size from owner socket.".to_owned())?;
        input = &input[crlf + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size + 2 {
            return Err("Truncated chunk from owner socket.".into());
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
    Ok(out)
}

async fn probe_workspace_state(
    session: &Handle<PinnedHostHandler>,
    expected_instance_id: &str,
) -> Result<BunkerWorkspaceState, String> {
    let expected = expected_instance_id.trim();
    if expected.is_empty() {
        return Err("Missing locally pinned SANDBOX_INSTANCE_ID.".into());
    }
    match owner_socket_http(session, "GET", "/status", None, Duration::from_secs(15)).await {
        Ok(body) => {
            let status: OwnerStatusResponse = serde_json::from_slice(&body)
                .map_err(|e| format!("Invalid Bunker owner status JSON: {e}"))?;
            if status.protocol.trim() != "sandbox-owner-v1" {
                return Err(format!(
                    "Unexpected or missing Bunker owner protocol '{}'.",
                    status.protocol
                ));
            }
            let actual = status.instance_id.trim();
            if actual.is_empty() || !actual.eq_ignore_ascii_case(expected) {
                return Err(
                    "Bunker owner status reports a missing or mismatched instance_id.".into(),
                );
            }
            parse_volume_state(&status.volume)
        }
        Err(OwnerSocketError::ChannelRefused) => {
            // Note: Tinfoil's `sshd-unlock.conf` / `sshd_config` sets `UsePAM yes`
            // and `PermitUserEnvironment no`, so OpenSSH strips container PID 1's
            // environment when spawning the `sandbox` exec shell (`$SANDBOX_INSTANCE_ID`
            // may legitimately be empty). Hardware SEV-SNP/TDX + Sigstore attestation
            // (`validate_bunker_config` -> `Pin::project` -> `PinnedHostHandler`) has
            // already cryptographically bound this SSH host key to `expected_instance_id`;
            // still fail closed if a non-empty value disagrees.
            let id_out = run_ssh_command(
                session,
                "printf '%s' \"${SANDBOX_INSTANCE_ID:-}\"",
                None,
                Duration::from_secs(10),
            )
            .await?;
            let actual = id_out.stdout.trim();
            if !actual.is_empty() && !actual.eq_ignore_ascii_case(expected) {
                return Err("Bunker environment reports a mismatched SANDBOX_INSTANCE_ID.".into());
            }
            let out = run_ssh_command(
                session,
                "/usr/local/bin/workspace-unlock --status",
                None,
                Duration::from_secs(15),
            )
            .await?;
            if out.exit_code != 0 {
                let mount_check = run_ssh_command(
                    session,
                    "test -d /workspace && findmnt -rn -M /mnt/disk -t ext4 -O rw >/dev/null 2>&1 && echo unlocked || echo unknown",
                    None,
                    Duration::from_secs(10),
                )
                .await?;
                if mount_check.stdout.trim() == "unlocked" {
                    return Ok(BunkerWorkspaceState::Unlocked);
                }
                return Err(format!(
                    "Could not inspect Bunker workspace status (exit {}): {}",
                    out.exit_code,
                    out.stderr.trim()
                ));
            }
            parse_volume_state(&out.stdout)
        }
        Err(OwnerSocketError::Other(err)) => Err(err),
    }
}

fn parse_volume_state(raw: &str) -> Result<BunkerWorkspaceState, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "unlocked" => Ok(BunkerWorkspaceState::Unlocked),
        "locked" => Ok(BunkerWorkspaceState::Locked),
        other => Err(format!("Unexpected Bunker workspace status '{other}'.")),
    }
}

async fn unlock_via_owner_socket(
    session: &Handle<PinnedHostHandler>,
    storage_key: &[u8; 32],
) -> Result<(), OwnerSocketError> {
    let mut payload = serde_json::to_vec(&OwnerUnlockRequest {
        disk_key: URL_SAFE_NO_PAD.encode(storage_key),
        allow_initialize: true,
    })
    .map_err(|e| OwnerSocketError::Other(format!("Could not encode unlock request: {e}")))?;
    let res = owner_socket_http(session, "POST", "/unlock", Some(&payload), UNLOCK_TIMEOUT).await;
    payload.zeroize();
    let body = res?;
    if !body.is_empty()
        && let Ok(status) = serde_json::from_slice::<OwnerStatusResponse>(&body)
    {
        if status.volume.trim().eq_ignore_ascii_case("unlocked") {
            return Ok(());
        }
        return Err(OwnerSocketError::Other(format!(
            "Bunker workspace remained '{}' after unlock.",
            status.volume
        )));
    }
    Ok(())
}

async fn unlock_via_cli_fallback(
    session: &Handle<PinnedHostHandler>,
    storage_key: &[u8; 32],
    expected_instance_id: &str,
) -> Result<(), String> {
    let expected = expected_instance_id.trim();
    if expected.is_empty() {
        return Err("Refusing CLI unlock: missing locally pinned SANDBOX_INSTANCE_ID.".into());
    }
    // See `probe_workspace_state`: `sshd-unlock.conf` strips container PID 1's
    // environment, while hardware attestation + `Pin::project` already proved
    // `expected_instance_id` for this SSH host key; reject any mismatch if set.
    let id_out = run_ssh_command(
        session,
        "printf '%s' \"${SANDBOX_INSTANCE_ID:-}\"",
        None,
        Duration::from_secs(10),
    )
    .await?;
    let actual = id_out.stdout.trim();
    if !actual.is_empty() && !actual.eq_ignore_ascii_case(expected) {
        return Err("Refusing CLI unlock: Bunker reports a mismatched SANDBOX_INSTANCE_ID.".into());
    }
    let out = run_ssh_command(
        session,
        "/usr/local/bin/workspace-unlock --initialize",
        Some(storage_key.as_slice()),
        UNLOCK_TIMEOUT,
    )
    .await?;
    if out.exit_code != 0 {
        return Err(format!(
            "Bunker workspace unlock failed (exit {}): {}",
            out.exit_code,
            out.stderr.trim()
        ));
    }
    Ok(())
}

async fn run_ssh_command(
    session: &Handle<PinnedHostHandler>,
    command: &str,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<GuestExecOutput, String> {
    let mut channel = session
        .channel_open_session()
        .await
        .map_err(|e| format!("Could not open SSH exec channel: {e}"))?;
    channel
        .exec(true, command)
        .await
        .map_err(|e| format!("Could not start SSH command: {e}"))?;
    if let Some(input) = stdin_bytes {
        channel
            .data(input)
            .await
            .map_err(|e| format!("Could not write SSH command stdin: {e}"))?;
    }
    let _ = channel.eof().await;

    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut exit_code: Option<i32> = None;

    let res = tokio::time::timeout(timeout, async {
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } => {
                    append_bounded(&mut stdout, &data, MAX_GUEST_OUTPUT_BYTES);
                }
                ChannelMsg::ExtendedData { data, ext: 1 } => {
                    append_bounded(&mut stderr, &data, MAX_GUEST_OUTPUT_BYTES);
                }
                ChannelMsg::ExitStatus { exit_status } => {
                    exit_code = Some(exit_status as i32);
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }
    })
    .await;

    if res.is_err() {
        return Err(format!(
            "Bunker SSH command timed out after {}s.",
            timeout.as_secs()
        ));
    }

    Ok(GuestExecOutput {
        exit_code: exit_code.unwrap_or(0),
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

fn append_bounded(target: &mut Vec<u8>, chunk: &[u8], limit: usize) {
    if target.len() >= limit {
        return;
    }
    let remaining = limit - target.len();
    target.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
}

fn validate_container_id(id: &str) -> Result<&str, String> {
    let trimmed = id.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("Invalid Tinfoil Bunker container ID.".into());
    }
    Ok(trimmed)
}

fn sanitize_bunker_name(requested: Option<&str>) -> String {
    let raw = requested.unwrap_or("").trim();
    let mut out = String::new();
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            out.push(lower);
        } else if (lower == '-' || lower == '_' || lower == ' ')
            && !out.ends_with('-')
            && !out.is_empty()
        {
            out.push('-');
        }
        if out.len() >= 28 {
            break;
        }
    }
    let trimmed = out.trim_matches('-').to_owned();
    if trimmed.len() >= 3 && trimmed.as_bytes()[0].is_ascii_alphabetic() {
        trimmed
    } else {
        let suffix = &Uuid::new_v4().simple().to_string()[..6];
        format!("maple-bunker-{suffix}")
    }
}

fn is_stop_in_progress_conflict(err: &str) -> bool {
    err.contains("HTTP 409:") && err.to_ascii_lowercase().contains("wait for stop")
}

fn format_controlplane_error(status: u16, body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(msg) = val
            .get("error")
            .or_else(|| val.get("message"))
            .and_then(|v| v.as_str())
    {
        let trimmed = msg.trim();
        if !trimmed.is_empty() {
            if status == 401 && trimmed.to_ascii_lowercase().contains("bunker token") {
                return "Tinfoil access expired or was disconnected (HTTP 401). Reconnect Tinfoil in Settings → Remote computers.".to_owned();
            }
            return format!("HTTP {status}: {trimmed}");
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        format!("Tinfoil controlplane returned HTTP {status}.")
    } else {
        let snippet: String = trimmed.chars().take(240).collect();
        format!("HTTP {status}: {snippet}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{delete, get, post};
    use axum::{Json, Router};

    #[test]
    fn standalone_bunker_filter_ignores_production_inference_and_perimeters() {
        let inference: TinfoilContainer = serde_json::from_value(serde_json::json!({
            "id": "e3b37134-147b-4e5a-a5e1-31368b8fbf1b",
            "name": "i01",
            "repo": "MaplePrivacyLabs/inference-deepseek-uncensored",
            "status": "running",
            "variables": "e30=",
            "debug": false,
            "network_policy": null
        }))
        .unwrap();
        assert!(!inference.is_standalone_bunker());

        let perimeter_bunker: TinfoilContainer = serde_json::from_value(serde_json::json!({
            "id": "11111111-1111-4111-8111-111111111111",
            "name": "routed-bunker",
            "repo": DEFAULT_SANDBOX_REPO,
            "status": "running",
            "variables": STANDARD.encode(r#"{"SANDBOX_INSTANCE_ID":"abc"}"#),
            "debug": false,
            "network_policy": { "public": false, "egress_mode": "restricted", "egress": [] }
        }))
        .unwrap();
        assert!(!perimeter_bunker.is_standalone_bunker());

        let null_fields_row: TinfoilContainer = serde_json::from_value(serde_json::json!({
            "id": "33333333-3333-4333-8333-333333333333",
            "name": "ds41-arm-a",
            "repo": null,
            "config": null,
            "config_name": null,
            "status": "stopped",
            "current_tag": null,
            "domain": null,
            "host_name": null,
            "ssh_port": null,
            "debug": null,
            "network_policy": null
        }))
        .unwrap();
        assert!(!null_fields_row.is_standalone_bunker());
        assert_eq!(null_fields_row.ssh_port, 0);

        let owner_pub = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAITestOwnerKeyForUnitTest";
        let instance_id = "660e8400-e29b-41d4-a716-446655440001";
        let valid_config = serde_json::json!({
            "containers": [{
                "image": format!("ghcr.io/tinfoilsh/confidential-agent-sandbox@sha256:{}", "a".repeat(64)),
                "env": [
                    { "NO_MONITOR": "1" },
                    { "SANDBOX_OWNER_PUBLIC_KEY": owner_pub },
                    { "SANDBOX_INSTANCE_ID": instance_id }
                ]
            }]
        })
        .to_string();
        let standalone: TinfoilContainer = serde_json::from_value(serde_json::json!({
            "id": "22222222-2222-4222-8222-222222222222",
            "name": "maple-bunker-1",
            "repo": DEFAULT_SANDBOX_REPO,
            "config": valid_config,
            "config_name": "/maple/maple-bunker-1/rev-1",
            "status": "running",
            "host_name": "titanium-4",
            "domain": "maple-bunker-1.bunkers.tinfoil.dev",
            "ssh_port": 2222,
            "variables": STANDARD.encode(r#"{"NO_MONITOR":"1","SANDBOX_INSTANCE_ID":"660e8400-e29b-41d4-a716-446655440001"}"#),
            "volumes": { "workspace": "770e8400-e29b-41d4-a716-446655440002" },
            "debug": false,
            "network_policy": null
        }))
        .unwrap();
        assert!(standalone.is_standalone_bunker());
        let pin = build_attestation_pin(&standalone, owner_pub, instance_id).unwrap();
        let expected_digest = hex::encode(Sha256::digest(valid_config.as_bytes()));
        assert_eq!(
            pin.project.as_deref(),
            Some(format!("maple/maple-bunker-1@rev-1@sha256:{expected_digest}").as_str())
        );
        let meta = standalone.to_metadata(None, Some("/maple".to_owned()));
        assert_eq!(meta.instance_id, "660e8400-e29b-41d4-a716-446655440001");
        assert_eq!(
            meta.volume_id.as_deref(),
            Some("770e8400-e29b-41d4-a716-446655440002")
        );
    }

    #[test]
    fn credential_debug_redacts_secrets_and_round_trips() {
        let cred =
            TinfoilCredential::new_admin_api_key("admin_super_secret_123", None, None).unwrap();
        assert!(cred.owner_public_key.starts_with("ssh-ed25519 "));
        let dbg = format!("{cred:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains("admin_super_secret_123"));
        let bytes = cred.to_storage_bytes().unwrap();
        let restored = TinfoilCredential::from_storage_bytes(&bytes).unwrap();
        assert_eq!(restored.owner_public_key, cred.owner_public_key);
        assert_eq!(restored.auth_mode_label(), Some("admin_api_key"));
    }

    #[test]
    fn parse_spki_accepts_ed25519_and_p256_public_keys() {
        // Minimal valid Ed25519 SPKI DER: 302a 3005 06032b6570 032100 <32 bytes>
        let mut ed_spki = vec![
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        let kp = Ed25519Keypair::from_seed(&[0x42u8; 32]);
        ed_spki.extend_from_slice(&kp.public.0);
        let parsed = parse_spki_ssh_public_key(&ed_spki).unwrap();
        assert_eq!(parsed.key_data(), &KeyData::Ed25519(kp.public));

        // Real uncompressed NIST P-256 generator point SPKI DER:
        let p256_spki = hex::decode(
            "3059301306072a8648ce3d020106082a8648ce3d030107034200046b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c2964fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
        )
        .unwrap();
        let ec = parse_spki_ssh_public_key(&p256_spki).unwrap();
        assert!(matches!(
            ec.key_data(),
            KeyData::Ecdsa(EcdsaPublicKey::NistP256(_))
        ));
    }

    #[test]
    fn http_owner_socket_parser_handles_plain_and_chunked() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 19\r\n\r\n{\"volume\":\"locked\"}";
        assert_eq!(
            parse_http_response_body(plain).unwrap(),
            br#"{"volume":"locked"}"#
        );

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n15\r\n{\"volume\":\"unlocked\"}\r\n0\r\n\r\n";
        assert_eq!(
            parse_http_response_body(chunked).unwrap(),
            br#"{"volume":"unlocked"}"#
        );

        let err = b"HTTP/1.1 409 Conflict\r\nContent-Length: 6\r\n\r\nlocked";
        assert!(
            parse_http_response_body(err)
                .unwrap_err()
                .contains("HTTP 409")
        );
    }

    #[tokio::test]
    async fn controlplane_verify_list_stop_start_delete_round_trip() {
        let cred = TinfoilCredential::new_admin_api_key("admin_test_key", None, None).unwrap();
        let owner_pub = cred.owner_public_key.clone();
        let vars_owned = STANDARD.encode(
            serde_json::json!({
                "NO_MONITOR": "1",
                "SANDBOX_INSTANCE_ID": "inst-1",
                "SANDBOX_OWNER_PUBLIC_KEY": owner_pub,
            })
            .to_string(),
        );
        let vars_other_owner = STANDARD.encode(
            serde_json::json!({
                "NO_MONITOR": "1",
                "SANDBOX_INSTANCE_ID": "inst-other",
                "SANDBOX_OWNER_PUBLIC_KEY": "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIother",
            })
            .to_string(),
        );
        let vars_owned_get = vars_owned.clone();
        let vars_other_get = vars_other_owner.clone();

        let app = Router::new()
            .route(
                "/api/config-registry/v2/account",
                get(|| async {
                    Json(serde_json::json!({
                        "owner_id": "70746b18-b9e5-414d-9a54-49773ac13880",
                        "owner_kind": "organization",
                        "namespaces": ["/maple"],
                        "scope": "https://registry.tinfoil.sh/scopes/abc123"
                    }))
                }),
            )
            .route(
                "/api/containers",
                get(move || {
                    let vars_owned = vars_owned.clone();
                    let vars_other_owner = vars_other_owner.clone();
                    async move {
                        Json(serde_json::json!([
                            {
                                "id": "i01-prod",
                                "name": "i01",
                                "repo": "MaplePrivacyLabs/inference-deepseek-uncensored",
                                "status": "running",
                                "variables": "e30=",
                                "debug": false,
                                "network_policy": null
                            },
                            {
                                "id": "bunker-teammate",
                                "name": "teammate-bunker",
                                "repo": DEFAULT_SANDBOX_REPO,
                                "status": "running",
                                "host_name": "titanium-4",
                                "variables": vars_other_owner,
                                "debug": false,
                                "network_policy": null
                            },
                            {
                                "id": "bunker-1",
                                "name": "maple-bunker-alpha",
                                "repo": DEFAULT_SANDBOX_REPO,
                                "status": "running",
                                "host_name": "titanium-4",
                                "domain": "bunker.tinfoil.dev",
                                "ssh_port": 2222,
                                "variables": vars_owned,
                                "debug": false,
                                "network_policy": null
                            }
                        ]))
                    }
                }),
            )
            .route(
                "/api/containers/bunker-1",
                get(move || {
                    let vars_owned_get = vars_owned_get.clone();
                    async move {
                        Json(serde_json::json!({
                            "id": "bunker-1",
                            "name": "maple-bunker-alpha",
                            "repo": DEFAULT_SANDBOX_REPO,
                            "status": "stopped",
                            "host_name": "titanium-4",
                            "domain": "bunker.tinfoil.dev",
                            "ssh_port": 2222,
                            "variables": vars_owned_get,
                            "debug": false,
                            "network_policy": null
                        }))
                    }
                }),
            )
            .route(
                "/api/containers/bunker-teammate",
                get(move || {
                    let vars_other_get = vars_other_get.clone();
                    async move {
                        Json(serde_json::json!({
                            "id": "bunker-teammate",
                            "name": "teammate-bunker",
                            "repo": DEFAULT_SANDBOX_REPO,
                            "status": "running",
                            "variables": vars_other_get,
                            "debug": false,
                            "network_policy": null
                        }))
                    }
                }),
            )
            .route(
                "/api/containers/i01-prod",
                get(|| async {
                    Json(serde_json::json!({
                        "id": "i01-prod",
                        "name": "i01",
                        "repo": "MaplePrivacyLabs/inference-deepseek-uncensored",
                        "status": "running",
                        "variables": "e30=",
                        "debug": false,
                        "network_policy": null
                    }))
                }),
            )
            .route(
                "/api/containers/bunker-1/stop",
                post(|| async {
                    Json(serde_json::json!({ "id": "bunker-1", "status": "stopped" }))
                }),
            )
            .route(
                "/api/containers/bunker-1",
                delete(|| async { axum::http::StatusCode::NO_CONTENT }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let provider =
            TinfoilProvider::with_base_url(cred, format!("http://{addr}"), None).unwrap();
        let label = provider.verify_credentials().await.unwrap();
        assert_eq!(label, "/maple");
        assert_eq!(
            provider.credential_snapshot().await.registry_id.as_deref(),
            Some("https://registry.tinfoil.sh/scopes/abc123")
        );

        let resources = provider.list_resources().await.unwrap();
        assert_eq!(resources.len(), 1);
        assert_eq!(resources[0].resource_key, "bunker-1");
        assert_eq!(resources[0].power_state, ProviderPowerState::Running);

        // Prod inference enclaves and teammates' Bunkers must be refused before mutating.
        assert!(provider.stop_resource("i01-prod").await.is_err());
        assert!(provider.delete_resource("i01-prod").await.is_err());
        assert!(provider.delete_resource("bunker-teammate").await.is_err());

        provider.stop_resource("bunker-1").await.unwrap();
        provider.delete_resource("bunker-1").await.unwrap();
    }

    #[test]
    fn validate_bunker_config_enforces_four_critical_fields_and_ignores_extra_fields() {
        let digest = "a".repeat(64);
        let owner = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAItestownerkey";
        let valid = serde_json::json!({
            "cvm-version": format!("0.15.8@sha256:{digest}"),
            "future-field": { "ignored": true },
            "containers": [{
                "name": "workspace",
                "image": format!("ghcr.io/tinfoilsh/confidential-agent-sandbox@sha256:{digest}"),
                "provenance": {
                    "github": {
                        "repository": "tinfoilsh/confidential-agent-sandbox",
                        "repository_id": "123",
                        "workflow": "release.yml",
                        "ref": "refs/tags/v0.1.60",
                        "commit": "abcdef"
                    }
                },
                "env": [
                    { "SANDBOX_OWNER_PUBLIC_KEY": owner },
                    { "SANDBOX_INSTANCE_ID": "inst-42" },
                    { "NO_MONITOR": "1" },
                    { "EXTRA_FUTURE_ENV": "allowed" }
                ]
            }]
        })
        .to_string();

        assert_eq!(
            validate_bunker_config(&valid, owner, "inst-42").unwrap(),
            "inst-42"
        );
        assert!(validate_bunker_config(&valid, owner, "").is_err());
        assert!(validate_bunker_config(&valid, owner, "   ").is_err());
        assert!(validate_bunker_config(&valid, owner, "inst-other").is_err());
        assert!(validate_bunker_config(&valid, "ssh-ed25519 AAAAwrong", "inst-42").is_err());
        let no_mon_zero = valid.replace(r#""NO_MONITOR":"1""#, r#""NO_MONITOR":"0""#);
        assert!(validate_bunker_config(&no_mon_zero, owner, "inst-42").is_err());
        let no_mon_true = valid.replace(r#""NO_MONITOR":"1""#, r#""NO_MONITOR":"true""#);
        assert!(validate_bunker_config(&no_mon_true, owner, "inst-42").is_err());
        let wrong_img = valid.replace("confidential-agent-sandbox", "confidential-inference");
        assert!(validate_bunker_config(&wrong_img, owner, "inst-42").is_err());
    }

    #[test]
    fn tinfoil_credential_clear_auth_preserves_owner_seed_and_registry() {
        let mut cred = TinfoilCredential::new_admin_api_key(
            "admin_secret_1",
            None,
            Some("https://registry.tinfoil.sh/scopes/orig".into()),
        )
        .unwrap();
        let orig_seed = cred.owner_ed25519_seed;
        let orig_pub = cred.owner_public_key.clone();
        assert!(cred.is_connected());
        cred.clear_auth();
        assert!(!cred.is_connected());
        assert_eq!(cred.owner_ed25519_seed, orig_seed);
        assert_eq!(cred.owner_public_key, orig_pub);
        assert_eq!(
            cred.registry_id.as_deref(),
            Some("https://registry.tinfoil.sh/scopes/orig")
        );
    }

    #[tokio::test]
    async fn bunker_oauth_verify_fetches_auth_context_and_rejects_expired() {
        let cred = TinfoilCredential::new_bunker_oauth(
            "bkr_secret_token_xyz".to_owned(),
            0,
            "oauthc_test".to_owned(),
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(cred.auth_mode_label(), Some("oauth"));
        let debug_str = format!("{cred:?}");
        assert!(!debug_str.contains("bkr_secret_token_xyz"));
        assert!(debug_str.contains("[REDACTED]"));

        let app = Router::new()
            .route(
                "/api/auth/context",
                get(|| async {
                    Json(serde_json::json!({
                        "context_type": "personal",
                        "organization": null,
                        "user_id": "user_abc",
                        "email": "tony@opensecret.cloud"
                    }))
                }),
            )
            .route(
                "/api/config-registry/v2/account",
                get(|| async {
                    Json(serde_json::json!({
                        "owner_id": "de096d7b-a4da-4705-84c3-57c5e7cd5790",
                        "owner_kind": "user",
                        "namespaces": ["/user-de096d7b"],
                        "scope": "https://registry.tinfoil.sh/scopes/personal123"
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
            axum::serve(listener, app).await.unwrap();
        });

        let provider =
            TinfoilProvider::with_base_url(cred, format!("http://{addr}"), None).unwrap();
        let label = provider.verify_credentials().await.unwrap();
        assert_eq!(label, "tony@opensecret.cloud");
        let snap = provider.credential_snapshot().await;
        assert_eq!(
            snap.registry_id.as_deref(),
            Some("https://registry.tinfoil.sh/scopes/personal123")
        );

        let expired = TinfoilCredential::new_bunker_oauth(
            "bkr_expired_token".to_owned(),
            1,
            "oauthc_test".to_owned(),
            None,
            None,
            None,
        )
        .unwrap();
        let expired_provider =
            TinfoilProvider::with_base_url(expired, format!("http://{addr}"), None).unwrap();
        let err = expired_provider.verify_credentials().await.unwrap_err();
        assert!(err.contains("expired"), "unexpected error: {err}");

        let err_401 = format_controlplane_error(
            401,
            r#"{"code":"UNAUTHORIZED","error":"invalid or expired Bunker token"}"#,
        );
        assert!(
            err_401.contains("Reconnect Tinfoil"),
            "unexpected 401 msg: {err_401}"
        );
    }

    #[tokio::test]
    async fn start_resource_waits_for_stop_in_progress_and_retries_409() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let cred = TinfoilCredential::new_admin_api_key("admin_test_key", None, None).unwrap();
        let vars_owned = STANDARD.encode(
            serde_json::json!({
                "NO_MONITOR": "1",
                "SANDBOX_INSTANCE_ID": "inst-409",
                "SANDBOX_OWNER_PUBLIC_KEY": cred.owner_public_key,
            })
            .to_string(),
        );
        let get_calls = Arc::new(AtomicUsize::new(0));
        let deploy_calls = Arc::new(AtomicUsize::new(0));

        let get_calls_route = Arc::clone(&get_calls);
        let deploy_calls_route = Arc::clone(&deploy_calls);
        let vars_route = vars_owned.clone();

        let app = Router::new()
            .route(
                "/api/containers/bunker-409",
                get(move || {
                    let n = get_calls_route.fetch_add(1, Ordering::SeqCst);
                    let deployed = deploy_calls_route.load(Ordering::SeqCst) >= 2;
                    let status = if deployed {
                        "running"
                    } else if n == 0 {
                        "failed"
                    } else {
                        "stopped"
                    };
                    let vars = vars_route.clone();
                    async move {
                        Json(serde_json::json!({
                            "id": "bunker-409",
                            "name": "maple-bunker-409",
                            "repo": DEFAULT_SANDBOX_REPO,
                            "status": status,
                            "host_name": "titanium-4",
                            "domain": "bunker-409.tinfoil.dev",
                            "ssh_port": 2222,
                            "variables": vars,
                            "debug": false,
                            "network_policy": null
                        }))
                    }
                }),
            )
            .route(
                "/api/containers/bunker-409/deploy",
                post({
                    let deploy_calls = Arc::clone(&deploy_calls);
                    move || {
                        let attempt = deploy_calls.fetch_add(1, Ordering::SeqCst);
                        async move {
                            if attempt == 0 {
                                (
                                    axum::http::StatusCode::CONFLICT,
                                    Json(serde_json::json!({
                                        "error": "wait for stop to complete before deploying"
                                    })),
                                )
                            } else {
                                (
                                    axum::http::StatusCode::OK,
                                    Json(serde_json::json!({
                                        "id": "bunker-409",
                                        "status": "deploying"
                                    })),
                                )
                            }
                        }
                    }
                }),
            );

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });

        let provider =
            TinfoilProvider::with_base_url(cred, format!("http://{addr}"), None).unwrap();
        provider
            .start_resource_with_retry(
                "bunker-409",
                Duration::from_secs(2),
                Duration::from_millis(20),
            )
            .await
            .unwrap();
        assert_eq!(deploy_calls.load(Ordering::SeqCst), 2);
        assert!(is_stop_in_progress_conflict(
            "HTTP 409: wait for stop to complete before deploying"
        ));
        assert!(!is_stop_in_progress_conflict(
            "HTTP 409: container name already exists"
        ));
    }

    /// Live qualification of Tinfoil's first-party `bunkers:manage` OAuth flow
    /// against a **Personal** Tinfoil account: browser PKCE sign-in, hard guard
    /// refusing organization accounts, standalone Bunker create -> native Rust
    /// `tinfoil-verifier` attestation + pinned `russh` unlock -> guest exec ->
    /// stop -> start -> re-attest/unlock -> unconditional delete & revoke.
    #[tokio::test]
    #[ignore = "live Personal Tinfoil OAuth Bunker lifecycle qualification (opens browser)"]
    async fn live_tinfoil_bunker_oauth_personal_lifecycle() {
        use super::super::oauth::{
            CallbackOutcome, DEFAULT_TINFOIL_OAUTH_CLIENT_ID, LoopbackOAuthListener, PkcePair,
            ProviderOAuthConfig, exchange_authorization_code, fetch_auth_context,
            revoke_oauth_token,
        };

        let config = ProviderOAuthConfig::tinfoil(DEFAULT_TINFOIL_OAUTH_CLIENT_ID);
        let state_file = std::env::var("TINFOIL_OAUTH_STATE_FILE").ok();
        let callback_override = std::env::var("TINFOIL_OAUTH_CALLBACK_URL").ok();
        let prep_only = std::env::var("TINFOIL_OAUTH_PREP_ONLY").ok().as_deref() == Some("1");

        let (code, redirect_uri, verifier, responder) = if let Some(cb_url) = callback_override {
            let sf = state_file
                .as_deref()
                .expect("TINFOIL_OAUTH_STATE_FILE required with TINFOIL_OAUTH_CALLBACK_URL");
            let raw = std::fs::read_to_string(sf).expect("read oauth state file");
            let _ = std::fs::remove_file(sf);
            let saved: serde_json::Value = serde_json::from_str(&raw).expect("parse oauth state");
            let expected_state = saved["state"].as_str().expect("saved state").to_owned();
            let redirect_uri = saved["redirect_uri"]
                .as_str()
                .expect("saved redirect_uri")
                .to_owned();
            let verifier = saved["verifier"]
                .as_str()
                .expect("saved verifier")
                .to_owned();
            let parsed = reqwest::Url::parse(&cb_url).expect("parse callback url");
            let mut got_code: Option<String> = None;
            let mut got_state: Option<String> = None;
            let mut got_err: Option<String> = None;
            for (k, v) in parsed.query_pairs() {
                match k.as_ref() {
                    "code" => got_code = Some(v.into_owned()),
                    "state" => got_state = Some(v.into_owned()),
                    "error" => got_err = Some(v.into_owned()),
                    _ => {}
                }
            }
            assert_eq!(
                got_state.as_deref(),
                Some(expected_state.as_str()),
                "OAuth state mismatch"
            );
            if let Some(err) = got_err {
                panic!("OAuth callback returned error: {err}");
            }
            (
                got_code.expect("missing code in callback url"),
                redirect_uri,
                verifier,
                None,
            )
        } else {
            let pkce = PkcePair::generate().expect("pkce");
            let listener = LoopbackOAuthListener::bind(&config.callback_path, config.fixed_port)
                .expect("loopback listener");
            let redirect_uri = listener.redirect_uri();
            let auth_url = listener
                .build_authorize_url(&config, &pkce)
                .expect("authorize url");
            if let Some(sf) = state_file.as_deref() {
                let parsed = reqwest::Url::parse(&auth_url).expect("parse auth url");
                let state = parsed
                    .query_pairs()
                    .find(|(k, _)| k == "state")
                    .map(|(_, v)| v.into_owned())
                    .expect("state param");
                let payload = serde_json::json!({
                    "state": state,
                    "redirect_uri": redirect_uri,
                    "verifier": pkce.verifier(),
                });
                #[cfg(unix)]
                {
                    use std::io::Write as _;
                    use std::os::unix::fs::OpenOptionsExt as _;
                    let mut f = std::fs::OpenOptions::new()
                        .write(true)
                        .create(true)
                        .truncate(true)
                        .mode(0o600)
                        .open(sf)
                        .expect("write oauth state file");
                    f.write_all(payload.to_string().as_bytes())
                        .expect("write oauth state bytes");
                }
                #[cfg(not(unix))]
                {
                    std::fs::write(sf, payload.to_string()).expect("write oauth state file");
                }
            }
            eprintln!("[tf-oauth-qual] LISTENING: {redirect_uri}");
            eprintln!("[tf-oauth-qual] AUTH_URL: {auth_url}");
            if prep_only {
                return;
            }
            #[cfg(target_os = "macos")]
            {
                let _ = std::process::Command::new("open").arg(&auth_url).spawn();
            }

            let outcome = listener.wait_for_callback().await.expect("oauth callback");
            let (code, responder) = match outcome {
                CallbackOutcome::Code { code, responder } => (code, responder),
                CallbackOutcome::Error { error, responder } => {
                    responder
                        .finish_error("Sign-in cancelled", "Return to your terminal.")
                        .await;
                    panic!("OAuth callback returned error: {error}");
                }
            };
            (
                code,
                redirect_uri,
                pkce.verifier().to_owned(),
                Some(responder),
            )
        };

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .user_agent("maple-work/sandbox")
            .build()
            .expect("oauth http client");
        let tokens = exchange_authorization_code(&http, &config, &code, &redirect_uri, &verifier)
            .await
            .expect("token exchange");
        assert_eq!(tokens.scope.as_deref(), Some("bunkers:manage"));
        let access_token = tokens.access_token.clone();

        let ctx = fetch_auth_context(&http, &config, &access_token)
            .await
            .expect("auth context");
        if ctx.context_type.as_deref() != Some("personal") || ctx.organization.is_some() {
            let _ = revoke_oauth_token(&http, &config, &access_token).await;
            if let Some(r) = responder {
                r.finish_error(
                    "Personal account required",
                    "Selected an organization account; token revoked without creating resources.",
                )
                .await;
            }
            panic!(
                "Refusing to run on non-personal account (context_type={:?}, org={:?}); token revoked.",
                ctx.context_type, ctx.organization
            );
        }
        if let Some(r) = responder {
            r.finish_ok(
                "Tinfoil Personal connected",
                "Running live Bunker lifecycle test now — you can close this tab.",
            )
            .await;
        }
        eprintln!(
            "[tf-oauth-qual 1/6] Authenticated personal account (context_type={:?}, label={:?})",
            ctx.context_type,
            ctx.display_label()
        );

        let expires_at_ms = tokens
            .expires_in
            .map(|secs| now_unix_ms() + (secs as i64) * 1000)
            .unwrap_or(0);
        let cred = TinfoilCredential::new_bunker_oauth(
            access_token.clone(),
            expires_at_ms,
            config.client_id.clone(),
            Some(&ctx),
            None,
            None,
        )
        .expect("bunker oauth cred");
        let provider = TinfoilProvider::new(cred).expect("tinfoil provider");

        let bunker_name = format!("maple-oauth-{}", &Uuid::new_v4().simple().to_string()[..6]);
        let mut storage_key = [0u8; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut storage_key)
            .expect("storage key entropy");

        let lifecycle: Result<(), String> = async {
            let label = provider.verify_credentials().await?;
            let snap = provider.credential_snapshot().await;
            eprintln!(
                "[tf-oauth-qual 2/6] Verified credentials (label={label}, registry_id={:?})",
                snap.registry_id
            );

            let created = provider.create_bunker(Some(&bunker_name)).await?;
            let container_id = created.metadata.container_id.clone();
            let instance_id = created.metadata.instance_id.clone();
            eprintln!(
                "[tf-oauth-qual 3/6] Created & booted Bunker {container_id} (host={:?}, tag={:?})",
                created.metadata.host_name, created.metadata.tag
            );

            let run_result: Result<(), String> = async {
                let attested = provider
                    .attest_and_unlock_workspace(&container_id, &storage_key, &instance_id)
                    .await?;
                eprintln!(
                    "[tf-oauth-qual 4/6] Attested & unlocked workspace (host_key_alg={:?})",
                    attested.host_key.algorithm()
                );

                let out = provider
                    .exec_guest_pinned(
                        &container_id,
                        &instance_id,
                        "uname -srm && test -d /workspace && echo WORKSPACE_OK",
                        Duration::from_secs(30),
                    )
                    .await?;
                if out.exit_code != 0 || !out.stdout.contains("WORKSPACE_OK") {
                    return Err(format!(
                        "Guest exec failed (exit={}): stdout={} stderr={}",
                        out.exit_code, out.stdout, out.stderr
                    ));
                }
                eprintln!("[tf-oauth-qual 5/6] Guest exec ok: {}", out.stdout.trim());

                provider.stop_resource(&container_id).await?;
                provider.start_resource(&container_id).await?;
                provider
                    .attest_and_unlock_workspace(&container_id, &storage_key, &instance_id)
                    .await?;
                eprintln!("[tf-oauth-qual 6/6] Stop -> Start -> Re-attest & Re-unlock passed!");
                Ok(())
            }
            .await;

            // Unconditional Bunker cleanup.
            let del_res = provider.delete_resource(&container_id).await;
            let remaining = provider.list_resources().await.unwrap_or_default();
            eprintln!(
                "[tf-oauth-qual cleanup] delete={del_res:?}, remaining_bunkers={}",
                remaining.len()
            );
            run_result?;
            del_res?;
            if !remaining.is_empty() {
                return Err(format!(
                    "Expected 0 remaining Bunkers after delete, found {}",
                    remaining.len()
                ));
            }
            Ok(())
        }
        .await;

        storage_key.zeroize();
        // Clean up any partial Bunker if create failed mid-way.
        if lifecycle.is_err()
            && let Ok(rows) = provider.list_bunker_containers().await
        {
            for row in rows {
                if row.name == bunker_name {
                    let _ = provider.delete_resource(&row.id).await;
                }
            }
        }
        // Unconditional OAuth token revocation + post-revoke 401 check.
        let revoke_res = revoke_oauth_token(&http, &config, &access_token).await;
        let post_revoke = fetch_auth_context(&http, &config, &access_token).await;
        eprintln!(
            "[tf-oauth-qual revoke] revoke={revoke_res:?}, post_revoke_context_err={}",
            post_revoke.is_err()
        );

        lifecycle.expect("live Tinfoil Personal Bunker OAuth lifecycle failed");
        revoke_res.expect("revoke_oauth_token failed");
        assert!(
            post_revoke.is_err(),
            "token should be rejected after /oauth/revoke"
        );
    }
}
