use maple_sdk::{
    ClientApp, InferenceRequest, InferenceResponse, OpenSecretClient, ReleaseVerifier,
    WebContentsV2Request, WebContentsV2Response, WebExtractRequest, WebExtractResponse,
    WebSearchRequest, WebSearchResponse, WebSearchV2Request, WebSearchV2Response,
};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::{Mutex, RwLock, RwLockReadGuard};
use tokio_util::sync::CancellationToken;

const CREDENTIAL_VALIDATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MapleApiAuthRequest {
    pub user_id: String,
    pub api_url: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
}

/// Account profile as reported by the backend (`GET /protected/user`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MapleAccount {
    pub user_id: String,
    pub email: Option<String>,
    pub name: Option<String>,
    pub email_verified: bool,
    pub login_method: MapleLoginMethod,
    /// RFC 3339 creation time.
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MapleLoginMethod {
    Email,
    Github,
    Google,
    Apple,
    Guest,
}

impl MapleLoginMethod {
    pub fn label(self) -> &'static str {
        match self {
            Self::Email => "Email",
            Self::Github => "GitHub",
            Self::Google => "Google",
            Self::Apple => "Apple",
            Self::Guest => "Anonymous",
        }
    }

    /// Whether the account has a password the backend can change or check.
    pub fn has_password(self) -> bool {
        matches!(self, Self::Email | Self::Guest)
    }
}

impl From<maple_sdk::LoginMethod> for MapleLoginMethod {
    fn from(method: maple_sdk::LoginMethod) -> Self {
        match method {
            maple_sdk::LoginMethod::Email => Self::Email,
            maple_sdk::LoginMethod::Github => Self::Github,
            maple_sdk::LoginMethod::Google => Self::Google,
            maple_sdk::LoginMethod::Apple => Self::Apple,
            maple_sdk::LoginMethod::Guest => Self::Guest,
        }
    }
}

impl From<maple_sdk::AppUser> for MapleAccount {
    fn from(user: maple_sdk::AppUser) -> Self {
        Self {
            user_id: user.id.to_string(),
            email: user.email,
            name: user.name,
            email_verified: user.email_verified,
            login_method: user.login_method.into(),
            created_at: user.created_at.to_rfc3339(),
        }
    }
}

/// One API key as listed by the backend; the key value is never listed.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MapleApiKey {
    #[serde(default)]
    pub public_id: Option<String>,
    pub name: String,
    /// RFC 3339 creation time.
    pub created_at: String,
    #[serde(default)]
    pub revoked_at: Option<String>,
}

/// A freshly created API key. `key` is shown once and never again.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct MapleApiKeyCreated {
    #[serde(default)]
    pub public_id: Option<String>,
    pub name: String,
    pub key: String,
    pub created_at: String,
}

impl<'de> Deserialize<'de> for MapleApiKeyCreated {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Wire {
            #[serde(default)]
            public_id: Option<String>,
            name: String,
            // If a later field fails decoding, the partially decoded key must
            // be wiped before serde discards the incomplete response.
            key: zeroize::Zeroizing<String>,
            created_at: String,
        }
        let mut wire = Wire::deserialize(deserializer)?;
        Ok(Self {
            public_id: wire.public_id,
            name: wire.name,
            key: std::mem::take(&mut *wire.key),
            created_at: wire.created_at,
        })
    }
}

/// One durable user or managed-host session returned by `GET /v1/sessions`.
/// Contains only public/safe audit metadata (never bearer or refresh tokens).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MapleAccountSession {
    pub session_id: String,
    pub category: String,
    pub is_current: bool,
    #[serde(default)]
    pub is_active: Option<bool>,
    #[serde(default)]
    pub client_app: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub host_public_key: Option<String>,
    pub approved_at: i64,
    pub last_refreshed_at: i64,
    pub inactivity_expires_at: i64,
    #[serde(default)]
    pub absolute_expires_at: Option<i64>,
    #[serde(default)]
    pub revoked_at: Option<i64>,
    #[serde(default)]
    pub revocation_reason: Option<String>,
}

impl From<maple_sdk::SessionSummary> for MapleAccountSession {
    fn from(summary: maple_sdk::SessionSummary) -> Self {
        Self {
            session_id: summary.session_id.to_string(),
            category: summary.category,
            is_current: summary.is_current,
            is_active: Some(summary.is_active),
            client_app: summary.client_app,
            device_name: summary.device_name,
            host_public_key: summary.host_public_key,
            approved_at: summary.approved_at,
            last_refreshed_at: summary.last_refreshed_at,
            inactivity_expires_at: summary.inactivity_expires_at,
            absolute_expires_at: summary.absolute_expires_at,
            revoked_at: summary.revoked_at,
            revocation_reason: summary.revocation_reason,
        }
    }
}

/// Response from revoking a single account session (`POST /v1/sessions/:id/revoke`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MapleRevokedSession {
    pub session_id: String,
    pub category: String,
    pub revoked_at: i64,
}

/// Response from revoking all other account sessions (`POST /v1/sessions/revoke-others`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MapleRevokedOtherSessions {
    pub revoked_count: u64,
    pub revoked_user_count: u64,
    pub revoked_managed_host_count: u64,
    pub revoked_at: i64,
}

/// An account-management call that failed. The HTTP status is kept so the
/// UI can name the cause (a wrong password, a duplicate key name) without
/// echoing backend detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MapleAccountError {
    /// The session was refused; the caller should treat it as signed out.
    Unauthorized,
    /// The backend rejected the request with this status.
    Status(u16),
    /// Transport, attestation, or session failure.
    Other(String),
}

impl std::fmt::Display for MapleAccountError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => f.write_str(AUTH_REJECTED_MESSAGE),
            Self::Status(status) => write!(f, "Maple API request failed ({status})"),
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl From<String> for MapleAccountError {
    fn from(message: String) -> Self {
        if is_auth_rejection(&message) {
            Self::Unauthorized
        } else {
            Self::Other(message)
        }
    }
}

/// A fresh client-held secret for the two-step deletion and reset flows:
/// `(plaintext, sha256 hex)`. Only the hash goes to the server up front.
pub fn new_confirmation_secret() -> (String, String) {
    use rand::RngCore;
    use sha2::{Digest, Sha256};
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let plaintext: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let hashed = format!("{:x}", Sha256::digest(plaintext.as_bytes()));
    (plaintext, hashed)
}

fn map_account_error(error: maple_sdk::Error) -> MapleAccountError {
    log::warn!(
        "OpenSecret SDK account operation failed ({})",
        crate::agent::provider::opensecret_error_category(&error)
    );
    match error {
        maple_sdk::Error::Authentication(_)
        | maple_sdk::Error::Api {
            status: 401 | 403, ..
        } => MapleAccountError::Unauthorized,
        maple_sdk::Error::Api { status, .. } => MapleAccountError::Status(status),
        _ => MapleAccountError::Other("Maple API request failed".to_string()),
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MapleApiAuthSnapshot {
    pub user_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub native_instance_id: String,
    /// Opaque identity for one in-memory authenticated session. Unlike the
    /// native instance id, this changes after sign-out and a later sign-in so
    /// hosts can compare-and-clear persisted credentials without an ABA race.
    pub session_id: String,
    pub revision: u64,
}

/// Observes credential rotations performed by the SDK during API calls.
///
/// The snapshot carries the tokens that are now live, so the host can
/// persist them; a session restored from stale tokens fails validation.
/// Implementations must not log the snapshot.
pub trait MapleApiAuthEventSink: Send + Sync {
    fn auth_changed(&self, snapshot: &MapleApiAuthSnapshot);
}

pub struct NoopAuthEventSink;

impl MapleApiAuthEventSink for NoopAuthEventSink {
    fn auth_changed(&self, _snapshot: &MapleApiAuthSnapshot) {}
}

struct CredentialedClient {
    generation: u64,
    api_url: String,
    client: Arc<OpenSecretClient>,
}

struct MapleApiSessionInner {
    active: bool,
    revision: u64,
    credentials: CredentialedClient,
}

/// A stable, account-scoped handle shared by Maple's native provider and tools.
///
/// Replacing browser credentials swaps the underlying client atomically. Calls
/// already in flight retain their client snapshot, while their late refreshes
/// are prevented from overwriting a newer generation.
pub struct MapleApiSession {
    user_id: String,
    account_scope: String,
    native_instance_id: String,
    session_id: String,
    event_sink: Arc<dyn MapleApiAuthEventSink>,
    inner: RwLock<MapleApiSessionInner>,
    /// Timestamp of the last failed/timed-out model catalog fetch, used to
    /// avoid back-to-back stalls when offline.
    catalog_fetch_failed_at: std::sync::Mutex<Option<std::time::Instant>>,
    /// A model catalog a test serves in place of the backend's.
    #[cfg(test)]
    test_catalog: std::sync::Mutex<Option<maple_sdk::ModelCatalogResponse>>,
    /// Holds a test's catalog lookups until it gives the gate permits.
    #[cfg(test)]
    test_catalog_gate: std::sync::Mutex<Option<Arc<tokio::sync::Semaphore>>>,
}

pub(crate) struct MapleApiAuthLease<'a> {
    _inner: RwLockReadGuard<'a, MapleApiSessionInner>,
}

struct ClientSnapshot {
    generation: u64,
    client: Arc<OpenSecretClient>,
    tokens_before: TokenPair,
}

struct CancelOperationOnDrop(CancellationToken);

impl Drop for CancelOperationOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[derive(Clone, PartialEq, Eq)]
struct TokenPair {
    access_token: String,
    refresh_token: Option<String>,
}

impl MapleApiSession {
    fn new(
        event_sink: Arc<dyn MapleApiAuthEventSink>,
        user_id: String,
        account_scope: String,
        native_instance_id: String,
        api_url: String,
        client: Arc<OpenSecretClient>,
    ) -> Result<Self, String> {
        capture_tokens(&client)?;
        Ok(Self {
            user_id,
            account_scope,
            native_instance_id,
            session_id: new_opaque_auth_id(),
            event_sink,
            inner: RwLock::new(MapleApiSessionInner {
                active: true,
                revision: 1,
                credentials: CredentialedClient {
                    generation: 1,
                    api_url,
                    client,
                },
            }),
            catalog_fetch_failed_at: std::sync::Mutex::new(None),
            #[cfg(test)]
            test_catalog: std::sync::Mutex::new(None),
            #[cfg(test)]
            test_catalog_gate: std::sync::Mutex::new(None),
        })
    }

    pub(crate) fn account_scope(&self) -> &str {
        &self.account_scope
    }

    async fn replace_client(
        &self,
        api_url: String,
        client: Arc<OpenSecretClient>,
    ) -> Result<MapleApiAuthSnapshot, String> {
        let replacement_tokens = capture_tokens(&client)?;
        let mut inner = self.inner.write().await;
        if !inner.active {
            return Err("Maple API authentication is no longer active".to_string());
        }

        let current_tokens = capture_tokens(&inner.credentials.client)?;
        if inner.credentials.api_url == api_url && current_tokens == replacement_tokens {
            return snapshot_from_inner(
                &self.user_id,
                &self.native_instance_id,
                &self.session_id,
                &inner,
            );
        }

        let generation = inner
            .credentials
            .generation
            .checked_add(1)
            .ok_or_else(|| "Maple API credential generation exhausted".to_string())?;
        inner.revision = inner
            .revision
            .checked_add(1)
            .ok_or_else(|| "Maple API authentication revision exhausted".to_string())?;
        inner.credentials = CredentialedClient {
            generation,
            api_url,
            client,
        };
        snapshot_from_inner(
            &self.user_id,
            &self.native_instance_id,
            &self.session_id,
            &inner,
        )
    }

    async fn invalidate(&self) {
        self.inner.write().await.active = false;
    }

    pub(crate) async fn active_lease(&self) -> Result<MapleApiAuthLease<'_>, String> {
        let inner = self.inner.read().await;
        if !inner.active {
            return Err("Maple API authentication is no longer active".to_string());
        }
        Ok(MapleApiAuthLease { _inner: inner })
    }

    #[cfg(test)]
    pub(crate) async fn invalidate_for_test(&self) {
        self.invalidate().await;
    }

    async fn client_snapshot(&self) -> Result<ClientSnapshot, String> {
        let inner = self.inner.read().await;
        if !inner.active {
            return Err("Maple API authentication is no longer active".to_string());
        }
        let client = Arc::clone(&inner.credentials.client);
        Ok(ClientSnapshot {
            generation: inner.credentials.generation,
            tokens_before: capture_tokens(&client)?,
            client,
        })
    }

    async fn record_refresh(&self, snapshot: &ClientSnapshot) -> Result<(), String> {
        let tokens_after = capture_tokens(&snapshot.client)?;
        if tokens_after == snapshot.tokens_before {
            return Ok(());
        }

        let published = {
            let mut inner = self.inner.write().await;
            if !inner.active
                || inner.credentials.generation != snapshot.generation
                || !Arc::ptr_eq(&inner.credentials.client, &snapshot.client)
            {
                return Ok(());
            }
            inner.revision = inner
                .revision
                .checked_add(1)
                .ok_or_else(|| "Maple API authentication revision exhausted".to_string())?;
            snapshot_from_inner(
                &self.user_id,
                &self.native_instance_id,
                &self.session_id,
                &inner,
            )?
        };

        self.event_sink.auth_changed(&published);
        Ok(())
    }

    pub(crate) async fn auth_snapshot(&self) -> Result<MapleApiAuthSnapshot, String> {
        let inner = self.inner.read().await;
        if !inner.active {
            return Err("Maple API authentication is no longer active".to_string());
        }
        snapshot_from_inner(
            &self.user_id,
            &self.native_instance_id,
            &self.session_id,
            &inner,
        )
    }

    /// Run an account-management response through refresh reconciliation
    /// without letting missing/cleared tokens mask a 401/403 auth rejection.
    async fn finish_account_response<T>(
        &self,
        snapshot: &ClientSnapshot,
        response: maple_sdk::Result<T>,
    ) -> Result<T, MapleAccountError> {
        match response {
            Ok(value) => {
                self.record_refresh(snapshot).await?;
                Ok(value)
            }
            Err(error) => {
                let _ = self.record_refresh(snapshot).await;
                Err(map_account_error(error))
            }
        }
    }

    async fn finish_sdk_response<T>(
        &self,
        snapshot: &ClientSnapshot,
        response: maple_sdk::Result<T>,
        map_error: fn(maple_sdk::Error) -> String,
    ) -> Result<T, String> {
        match response {
            Ok(value) => {
                self.record_refresh(snapshot).await?;
                Ok(value)
            }
            Err(error) => {
                let _ = self.record_refresh(snapshot).await;
                Err(map_error(error))
            }
        }
    }

    /// Mint a third-party JWT for `audience` (for example the Maple billing
    /// API) with the current enclave credentials.
    pub async fn third_party_token(&self, audience: String) -> Result<String, String> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot
            .client
            .generate_third_party_token(Some(audience))
            .await;
        Ok(self
            .finish_sdk_response(&snapshot, response, map_sdk_error)
            .await?
            .token)
    }

    /// Whether this exact signed-in session has not been invalidated locally.
    pub async fn remote_session_active(&self) -> bool {
        self.inner.read().await.active
    }

    pub async fn register_remote_device(
        &self,
        request: maple_sdk::remote::RegisterRemoteDevice,
    ) -> Result<maple_sdk::remote::RemoteDevice, String> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.register_remote_device(request).await;
        self.finish_sdk_response(&snapshot, response, map_remote_error)
            .await
    }

    pub async fn list_remote_devices(&self) -> Result<maple_sdk::remote::RemoteDeviceList, String> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.list_remote_devices().await;
        self.finish_sdk_response(&snapshot, response, map_remote_error)
            .await
    }

    pub async fn request_remote_admission(
        &self,
        request: maple_sdk::remote::RemoteAdmissionRequest,
    ) -> Result<maple_sdk::remote::RemoteAdmission, String> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.request_remote_admission(request).await;
        self.finish_sdk_response(&snapshot, response, map_remote_error)
            .await
    }

    pub async fn check_remote_admission(
        &self,
        request: maple_sdk::remote::CheckRemoteAdmission,
    ) -> Result<maple_sdk::remote::RemoteAdmissionCheck, String> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.check_remote_admission(request).await;
        self.finish_sdk_response(&snapshot, response, map_remote_error)
            .await
    }

    /// The account profile behind this session.
    pub async fn account(&self) -> Result<MapleAccount, MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.get_user().await;
        Ok(self
            .finish_account_response(&snapshot, response)
            .await?
            .user
            .into())
    }

    /// Ask the backend to email a fresh verification code.
    pub async fn request_verification_email(&self) -> Result<(), MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.request_new_verification_code().await;
        self.finish_account_response(&snapshot, response).await
    }

    /// Change the password. The backend rotates the token pair; the SDK
    /// stores it and `record_refresh` publishes it to the persistence sink.
    pub async fn change_password(
        &self,
        current_password: String,
        new_password: String,
    ) -> Result<(), MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot
            .client
            .change_password(current_password, new_password)
            .await;
        self.finish_account_response(&snapshot, response).await
    }

    /// Start account deletion: the backend emails a confirmation code.
    /// `hashed_secret` is the SHA-256 hex of a client-held secret that
    /// [`Self::confirm_account_deletion`] presents in plain text.
    pub async fn request_account_deletion(
        &self,
        hashed_secret: String,
    ) -> Result<(), MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot
            .client
            .request_account_deletion(hashed_secret)
            .await;
        self.finish_account_response(&snapshot, response).await
    }

    /// Finish account deletion with the emailed code. The account is gone
    /// on success; the caller drops the session without a server logout.
    pub async fn confirm_account_deletion(
        &self,
        confirmation_code: String,
        plaintext_secret: String,
    ) -> Result<(), MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        snapshot
            .client
            .confirm_account_deletion(confirmation_code, plaintext_secret)
            .await
            .map_err(map_account_error)
    }

    /// API keys on the account, as the server lists them.
    pub async fn list_api_keys(&self) -> Result<Vec<MapleApiKey>, MapleAccountError> {
        self.list_api_keys_filtered(false).await
    }

    /// Active and soft-deleted API keys on the account (for Usage page labels).
    pub async fn list_api_keys_with_revoked(&self) -> Result<Vec<MapleApiKey>, MapleAccountError> {
        self.list_api_keys_filtered(true).await
    }

    async fn list_api_keys_filtered(
        &self,
        include_revoked: bool,
    ) -> Result<Vec<MapleApiKey>, MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = if include_revoked {
            snapshot.client.list_api_keys_with_revoked().await
        } else {
            snapshot.client.list_api_keys().await
        };
        Ok(self
            .finish_account_response(&snapshot, response)
            .await?
            .into_iter()
            .map(|key| MapleApiKey {
                public_id: key.public_id.map(|id| id.to_string()),
                name: key.name,
                created_at: key.created_at.to_rfc3339(),
                revoked_at: key.revoked_at.map(|ts| ts.to_rfc3339()),
            })
            .collect())
    }

    /// Create an API key. The returned key value is the only copy.
    pub async fn create_api_key(
        &self,
        name: String,
    ) -> Result<MapleApiKeyCreated, MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.create_api_key(name).await;
        let created = self.finish_account_response(&snapshot, response).await?;
        Ok(MapleApiKeyCreated {
            public_id: created.public_id.map(|id| id.to_string()),
            name: created.name,
            key: created.key,
            created_at: created.created_at.to_rfc3339(),
        })
    }

    pub async fn delete_api_key(&self, name: &str) -> Result<(), MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.delete_api_key(name).await;
        self.finish_account_response(&snapshot, response).await
    }

    /// Durable user and managed-host sessions on the account (`GET /v1/sessions`).
    pub async fn list_sessions(&self) -> Result<Vec<MapleAccountSession>, MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.list_sessions().await;
        Ok(self
            .finish_account_response(&snapshot, response)
            .await?
            .sessions
            .into_iter()
            .map(MapleAccountSession::from)
            .collect())
    }

    /// Revoke one user or managed-host session by ID (`POST /v1/sessions/:id/revoke`).
    pub async fn revoke_session(
        &self,
        session_id: uuid::Uuid,
    ) -> Result<MapleRevokedSession, MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.revoke_session(session_id).await;
        let revoked = self.finish_account_response(&snapshot, response).await?;
        Ok(MapleRevokedSession {
            session_id: revoked.session_id.to_string(),
            category: revoked.category,
            revoked_at: revoked.revoked_at,
        })
    }

    /// Revoke all other active user sessions (and optionally managed hosts)
    /// while preserving this session (`POST /v1/sessions/revoke-others`).
    pub async fn revoke_other_sessions(
        &self,
        include_managed_hosts: bool,
    ) -> Result<MapleRevokedOtherSessions, MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot
            .client
            .revoke_other_sessions(include_managed_hosts)
            .await;
        let revoked = self.finish_account_response(&snapshot, response).await?;
        Ok(MapleRevokedOtherSessions {
            revoked_count: revoked.revoked_count,
            revoked_user_count: revoked.revoked_user_count,
            revoked_managed_host_count: revoked.revoked_managed_host_count,
            revoked_at: revoked.revoked_at,
        })
    }

    /// Mint a 5-minute single-use managed-host handoff grant for a cloud
    /// sandbox (`POST /auth/managed-host/grant`, controller user session only).
    pub async fn create_managed_host_grant(
        &self,
        request: maple_sdk::ManagedHostGrantRequest,
    ) -> Result<maple_sdk::ManagedHostGrantResponse, MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.create_managed_host_grant(request).await;
        self.finish_account_response(&snapshot, response).await
    }

    /// List managed-host grants belonging to the authenticated user
    /// (`GET /v1/managed-hosts`, controller user session only).
    pub async fn list_managed_hosts(
        &self,
    ) -> Result<maple_sdk::ManagedHostListResponse, MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.list_managed_hosts().await;
        self.finish_account_response(&snapshot, response).await
    }

    /// Revoke a managed-host grant and its active relay lease
    /// (`POST /v1/managed-hosts/:session_id/revoke`, controller user session only).
    pub async fn revoke_managed_host(
        &self,
        session_id: uuid::Uuid,
    ) -> Result<maple_sdk::RevokeManagedHostResponse, MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.revoke_managed_host(session_id).await;
        self.finish_account_response(&snapshot, response).await
    }

    /// Tell OpenSecret about the sign-out (`POST /logout` for user sessions,
    /// `POST /auth/managed-host/logout` for managed hosts) so the server
    /// durably revokes this session's access and refresh tokens (or advances
    /// the legacy cutoff for pre-durable tokens). The session keeps its
    /// credentials object; the caller invalidates it afterwards and treats
    /// network failure as best effort so local sign-out always proceeds.
    pub async fn logout(&self) -> Result<(), MapleAccountError> {
        let snapshot = self.client_snapshot().await?;
        // No `record_refresh`: the SDK clears its tokens on success, and a
        // rotation published now would resurrect credentials being dropped.
        snapshot.client.logout().await.map_err(map_account_error)
    }

    pub(crate) fn note_catalog_fetch_failed(&self) {
        *self
            .catalog_fetch_failed_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(std::time::Instant::now());
    }

    pub(crate) fn clear_catalog_fetch_failed(&self) {
        *self
            .catalog_fetch_failed_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub(crate) fn catalog_fetch_recently_failed(&self, backoff: std::time::Duration) -> bool {
        self.catalog_fetch_failed_at
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some_and(|at| at.elapsed() < backoff)
    }

    pub(crate) async fn model_catalog(&self) -> Result<maple_sdk::ModelCatalogResponse, String> {
        self.model_catalog_with_timeout(None).await
    }

    pub(crate) async fn model_catalog_with_timeout(
        &self,
        timeout: Option<std::time::Duration>,
    ) -> Result<maple_sdk::ModelCatalogResponse, String> {
        #[cfg(test)]
        {
            let gate = self
                .test_catalog_gate
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            if let Some(gate) = gate {
                if let Some(limit) = timeout {
                    if tokio::time::timeout(limit, gate.acquire()).await.is_err() {
                        return Err("request timed out".to_string());
                    }
                } else {
                    let _ = gate.acquire().await;
                }
            }
        }
        #[cfg(test)]
        if let Some(catalog) = self
            .test_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
        {
            return Ok(catalog);
        }
        let snapshot = self.client_snapshot().await?;
        let response = match timeout {
            Some(limit) => {
                match tokio::time::timeout(limit, snapshot.client.get_model_catalog()).await {
                    Ok(response) => response,
                    Err(_) => {
                        let _ = self.record_refresh(&snapshot).await;
                        return Err("request timed out".to_string());
                    }
                }
            }
            None => snapshot.client.get_model_catalog().await,
        };
        self.finish_sdk_response(&snapshot, response, map_sdk_error)
            .await
    }

    /// POST a JSON body to an audio endpoint and collect the whole
    /// response. Audio responses are small (one spoken chunk or one
    /// transcript), so buffering is fine.
    pub(crate) async fn audio_request(
        &self,
        path: &'static str,
        accept: &'static str,
        body: Vec<u8>,
    ) -> Result<AudioResponse, String> {
        use futures_util::TryStreamExt;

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

        let snapshot = self.client_snapshot().await?;
        let response = snapshot.client.send_inference_request(request).await;
        let response = match response {
            Ok(response) => {
                self.record_refresh(&snapshot).await?;
                response
            }
            Err(error) => {
                let _ = self.record_refresh(&snapshot).await;
                log::warn!("Maple audio request failed: {error}");
                return Err("The audio request failed".to_string());
            }
        };
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(http::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .map(|value| value.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let chunks: Vec<bytes::Bytes> = response
            .into_body()
            .try_collect()
            .await
            .map_err(|error| format!("The audio response could not be read: {error}"))?;
        Ok(AudioResponse {
            status,
            content_type,
            body: chunks.concat(),
        })
    }

    pub(crate) async fn send_inference_request(
        self: Arc<Self>,
        request: InferenceRequest,
        cancel_token: CancellationToken,
    ) -> Result<InferenceResponse, maple_sdk::Error> {
        let snapshot = self
            .client_snapshot()
            .await
            .map_err(maple_sdk::Error::Authentication)?;
        let operation_cancel = cancel_token.child_token();
        let _cancel_on_drop = CancelOperationOnDrop(operation_cancel.clone());
        let session = Arc::clone(&self);
        let operation = tokio::spawn(async move {
            let response = tokio::select! {
                biased;
                _ = operation_cancel.cancelled() => {
                    Err(maple_sdk::Error::Other("Inference request was cancelled".to_string()))
                }
                response = snapshot.client.send_inference_request(request) => response,
            };
            if let Err(error) = session.record_refresh(&snapshot).await {
                log::warn!("Failed to reconcile refreshed Maple API credentials: {error}");
            }
            response
        });
        operation.await.map_err(map_operation_join_error)?
    }

    pub(crate) async fn web_search(
        self: Arc<Self>,
        request: WebSearchRequest,
        cancel_token: CancellationToken,
    ) -> Result<WebSearchResponse, maple_sdk::Error> {
        let snapshot = self
            .client_snapshot()
            .await
            .map_err(maple_sdk::Error::Authentication)?;
        let operation_cancel = cancel_token.child_token();
        let _cancel_on_drop = CancelOperationOnDrop(operation_cancel.clone());
        let session = Arc::clone(&self);
        let operation = tokio::spawn(async move {
            let response = tokio::select! {
                biased;
                _ = operation_cancel.cancelled() => {
                    Err(maple_sdk::Error::Other("Web search was cancelled".to_string()))
                }
                response = snapshot.client.web_search(request) => response,
            };
            if let Err(error) = session.record_refresh(&snapshot).await {
                log::warn!("Failed to reconcile refreshed Maple API credentials: {error}");
            }
            response
        });
        operation.await.map_err(map_operation_join_error)?
    }

    pub(crate) async fn web_extract(
        self: Arc<Self>,
        request: WebExtractRequest,
        cancel_token: CancellationToken,
    ) -> Result<WebExtractResponse, maple_sdk::Error> {
        let snapshot = self
            .client_snapshot()
            .await
            .map_err(maple_sdk::Error::Authentication)?;
        let operation_cancel = cancel_token.child_token();
        let _cancel_on_drop = CancelOperationOnDrop(operation_cancel.clone());
        let session = Arc::clone(&self);
        let operation = tokio::spawn(async move {
            let response = tokio::select! {
                biased;
                _ = operation_cancel.cancelled() => {
                    Err(maple_sdk::Error::Other("Web extraction was cancelled".to_string()))
                }
                response = snapshot.client.web_extract(request) => response,
            };
            if let Err(error) = session.record_refresh(&snapshot).await {
                log::warn!("Failed to reconcile refreshed Maple API credentials: {error}");
            }
            response
        });
        operation.await.map_err(map_operation_join_error)?
    }

    pub(crate) async fn web_search_v2(
        self: Arc<Self>,
        request: WebSearchV2Request,
        cancel_token: CancellationToken,
    ) -> Result<WebSearchV2Response, maple_sdk::Error> {
        let snapshot = self
            .client_snapshot()
            .await
            .map_err(maple_sdk::Error::Authentication)?;
        let operation_cancel = cancel_token.child_token();
        let _cancel_on_drop = CancelOperationOnDrop(operation_cancel.clone());
        let session = Arc::clone(&self);
        let operation = tokio::spawn(async move {
            let response = tokio::select! {
                biased;
                _ = operation_cancel.cancelled() => {
                    Err(maple_sdk::Error::Other("Web search was cancelled".to_string()))
                }
                response = snapshot.client.web_search_v2(request) => response,
            };
            if let Err(error) = session.record_refresh(&snapshot).await {
                log::warn!("Failed to reconcile refreshed Maple API credentials: {error}");
            }
            response
        });
        operation.await.map_err(map_operation_join_error)?
    }

    pub(crate) async fn web_contents_v2(
        self: Arc<Self>,
        request: WebContentsV2Request,
        cancel_token: CancellationToken,
    ) -> Result<WebContentsV2Response, maple_sdk::Error> {
        let snapshot = self
            .client_snapshot()
            .await
            .map_err(maple_sdk::Error::Authentication)?;
        let operation_cancel = cancel_token.child_token();
        let _cancel_on_drop = CancelOperationOnDrop(operation_cancel.clone());
        let session = Arc::clone(&self);
        let operation = tokio::spawn(async move {
            let response = tokio::select! {
                biased;
                _ = operation_cancel.cancelled() => {
                    Err(maple_sdk::Error::Other("Web contents fetch was cancelled".to_string()))
                }
                response = snapshot.client.web_contents_v2(request) => response,
            };
            if let Err(error) = session.record_refresh(&snapshot).await {
                log::warn!("Failed to reconcile refreshed Maple API credentials: {error}");
            }
            response
        });
        operation.await.map_err(map_operation_join_error)?
    }
}

#[cfg(any(test, feature = "test-support"))]
struct TestMapleApiAuthEventSink;

#[cfg(any(test, feature = "test-support"))]
impl MapleApiAuthEventSink for TestMapleApiAuthEventSink {
    fn auth_changed(&self, _snapshot: &MapleApiAuthSnapshot) {}
}

#[cfg(test)]
impl MapleApiSession {
    /// Serve `catalog` as the backend's model catalog.
    pub(crate) fn set_test_catalog(&self, catalog: maple_sdk::ModelCatalogResponse) {
        *self
            .test_catalog
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(catalog);
    }

    /// Hold catalog lookups until `gate` has permits.
    #[cfg(unix)]
    pub(crate) fn set_test_catalog_gate(&self, gate: Arc<tokio::sync::Semaphore>) {
        *self
            .test_catalog_gate
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(gate);
    }
}

/// A verifier for the configured environment, separate from every other test's.
#[cfg(any(test, feature = "test-support"))]
pub(crate) fn test_release_verifier() -> ReleaseVerifier {
    let environment = crate::open_secret_config::configured_pcr0_environment().unwrap();
    ReleaseVerifier::new(environment).unwrap()
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) fn test_maple_api_session(user_id: &str) -> Arc<MapleApiSession> {
    let user_id = normalized_user_id(user_id).unwrap();
    let account_scope = account_scope(&user_id).unwrap();
    let client = build_client(
        "http://127.0.0.1:1",
        &test_release_verifier(),
        "test-access-token".to_string(),
        None,
        None,
    )
    .unwrap();
    Arc::new(
        MapleApiSession::new(
            Arc::new(TestMapleApiAuthEventSink),
            user_id,
            account_scope,
            "test-native-instance".to_string(),
            "http://127.0.0.1:1".to_string(),
            client,
        )
        .unwrap(),
    )
}

fn map_operation_join_error(error: tokio::task::JoinError) -> maple_sdk::Error {
    log::warn!("Maple API operation task failed: {error}");
    maple_sdk::Error::Other("Maple API operation failed".to_string())
}

#[async_trait::async_trait]
pub(crate) trait MapleWebTransport: Send + Sync {
    async fn web_search(
        self: Arc<Self>,
        request: WebSearchRequest,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<WebSearchResponse>;

    async fn web_extract(
        self: Arc<Self>,
        request: WebExtractRequest,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<WebExtractResponse>;

    async fn web_search_v2(
        self: Arc<Self>,
        _request: WebSearchV2Request,
        _cancel_token: CancellationToken,
    ) -> maple_sdk::Result<WebSearchV2Response> {
        Err(maple_sdk::Error::Other(
            "Web search V2 is not supported by this transport".to_string(),
        ))
    }

    async fn web_contents_v2(
        self: Arc<Self>,
        _request: WebContentsV2Request,
        _cancel_token: CancellationToken,
    ) -> maple_sdk::Result<WebContentsV2Response> {
        Err(maple_sdk::Error::Other(
            "Web contents V2 is not supported by this transport".to_string(),
        ))
    }
}

#[async_trait::async_trait]
impl MapleWebTransport for MapleApiSession {
    async fn web_search(
        self: Arc<Self>,
        request: WebSearchRequest,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<WebSearchResponse> {
        MapleApiSession::web_search(self, request, cancel_token).await
    }

    async fn web_extract(
        self: Arc<Self>,
        request: WebExtractRequest,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<WebExtractResponse> {
        MapleApiSession::web_extract(self, request, cancel_token).await
    }

    async fn web_search_v2(
        self: Arc<Self>,
        request: WebSearchV2Request,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<WebSearchV2Response> {
        MapleApiSession::web_search_v2(self, request, cancel_token).await
    }

    async fn web_contents_v2(
        self: Arc<Self>,
        request: WebContentsV2Request,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<WebContentsV2Response> {
        MapleApiSession::web_contents_v2(self, request, cancel_token).await
    }
}

#[async_trait::async_trait]
impl crate::agent::provider::MapleInferenceTransport for MapleApiSession {
    async fn send_inference_request(
        self: Arc<Self>,
        request: InferenceRequest,
        cancel_token: CancellationToken,
    ) -> maple_sdk::Result<InferenceResponse> {
        MapleApiSession::send_inference_request(self, request, cancel_token).await
    }
}

fn snapshot_from_inner(
    user_id: &str,
    native_instance_id: &str,
    session_id: &str,
    inner: &MapleApiSessionInner,
) -> Result<MapleApiAuthSnapshot, String> {
    let tokens = capture_tokens(&inner.credentials.client)?;
    Ok(MapleApiAuthSnapshot {
        user_id: user_id.to_string(),
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        native_instance_id: native_instance_id.to_string(),
        session_id: session_id.to_string(),
        revision: inner.revision,
    })
}

fn capture_tokens(client: &OpenSecretClient) -> Result<TokenPair, String> {
    let tokens = client
        .get_tokens()
        .map_err(map_sdk_error)?
        .ok_or_else(|| "Maple API access token is missing".to_string())?;
    let access_token = (!tokens.access_token.trim().is_empty())
        .then_some(tokens.access_token)
        .ok_or_else(|| "Maple API access token is missing".to_string())?;
    let refresh_token = tokens
        .refresh_token
        .filter(|token| !token.trim().is_empty());
    Ok(TokenPair {
        access_token,
        refresh_token,
    })
}

/// Error text for credentials the backend refused.
pub const AUTH_REJECTED_MESSAGE: &str = "Maple API authentication was rejected";
/// Error text for credentials that belong to another account than expected.
pub const AUTH_WRONG_ACCOUNT_MESSAGE: &str =
    "Maple API authentication belongs to a different account";

/// True when `message` (from [`MapleApiAuthState::set_auth`]) means the
/// backend positively refused the credentials, as opposed to a transport
/// error or timeout where the credentials may still be valid.
pub fn is_auth_rejection(message: &str) -> bool {
    message == AUTH_REJECTED_MESSAGE || message == AUTH_WRONG_ACCOUNT_MESSAGE
}

fn map_remote_error(error: maple_sdk::Error) -> String {
    match error {
        maple_sdk::Error::Authentication(_)
        | maple_sdk::Error::Api {
            status: 401 | 403, ..
        } => AUTH_REJECTED_MESSAGE.to_owned(),
        maple_sdk::Error::Api { status: 429, .. } => {
            "Remote enrollment limit reached. Try again later.".into()
        }
        maple_sdk::Error::Api { status: 400, .. } => {
            "Remote enrollment request was rejected. Refresh devices and try again.".into()
        }
        _ => "Remote enrollment service is unavailable. Try again when connected.".into(),
    }
}

fn map_sdk_error(error: maple_sdk::Error) -> String {
    log::warn!(
        "OpenSecret SDK authentication operation failed ({})",
        crate::agent::provider::opensecret_error_category(&error)
    );
    match error {
        maple_sdk::Error::Authentication(_)
        | maple_sdk::Error::Api {
            status: 401 | 403, ..
        } => AUTH_REJECTED_MESSAGE.to_string(),
        _ => "Maple API authentication failed".to_string(),
    }
}

/// A buffered response from a Maple audio endpoint.
pub(crate) struct AudioResponse {
    pub status: u16,
    /// Media type without parameters, lower case; empty when absent.
    pub content_type: String,
    pub body: Vec<u8>,
}

pub fn account_scope(user_id: &str) -> Result<String, String> {
    let user_id = normalized_user_id(user_id)?;
    let digest = Sha256::digest(user_id.as_bytes());
    Ok(format!("{digest:x}"))
}

fn normalized_user_id(user_id: &str) -> Result<String, String> {
    let user_id = user_id.trim().to_ascii_lowercase();
    if user_id.is_empty() {
        return Err("Maple API access requires a signed-in account".to_string());
    }
    Ok(user_id)
}

fn normalize_api_url(api_url: &str) -> Result<String, String> {
    let mut url =
        reqwest::Url::parse(api_url.trim()).map_err(|_| "Maple API URL is invalid".to_string())?;
    let host = url
        .host_str()
        .ok_or_else(|| "Maple API URL must include a host".to_string())?;
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err("Maple API URL must use HTTPS or a loopback development address".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Maple API URL must not contain credentials".to_string());
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err("Maple API URL must not contain a query or fragment".to_string());
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err("Maple API URL must not contain a path".to_string());
    }
    url.set_path("");
    Ok(url.as_str().trim_end_matches('/').to_string())
}

/// Construct an unauthenticated OpenSecret client configured with Maple Work's
/// URL policy, release verifier, and `ClientApp::Work` identity. Used by
/// headless managed-host bootstrap (`maple-agent host authorize-managed`).
pub fn build_anonymous_client(
    api_url: &str,
    release_verifier: &ReleaseVerifier,
) -> Result<OpenSecretClient, String> {
    let api_url = normalize_api_url(api_url)?;
    // Fallback comes first for every target; each target enforces separately later.
    let require_release_verification = false;
    OpenSecretClient::new_with_release_verifier(&api_url, release_verifier.clone())
        .and_then(|client| client.with_require_release_verification(require_release_verification))
        .map_err(map_sdk_error)
        .map(|client| client.with_client_app(ClientApp::Work))
}

fn build_client(
    api_url: &str,
    release_verifier: &ReleaseVerifier,
    access_token: String,
    refresh_token: Option<String>,
    managed_host_signer: Option<Arc<dyn maple_sdk::ManagedHostPoPSigner>>,
) -> Result<Arc<OpenSecretClient>, String> {
    if access_token.trim().is_empty() {
        return Err("Maple API access token is missing".to_string());
    }
    let refresh_token = refresh_token.filter(|token| !token.trim().is_empty());
    // Fallback comes first for every target; each target enforces separately later.
    let require_release_verification = false;
    let client = OpenSecretClient::new_with_release_verifier(api_url, release_verifier.clone())
        .and_then(|client| client.with_require_release_verification(require_release_verification))
        .map_err(map_sdk_error)?
        .with_client_app(ClientApp::Work);
    match managed_host_signer {
        Some(signer) => client
            .set_managed_host_tokens(access_token, refresh_token, signer)
            .map_err(map_sdk_error)?,
        None => client
            .set_tokens(access_token, refresh_token)
            .map_err(map_sdk_error)?,
    }
    Ok(Arc::new(client))
}

/// Validate a backend base URL under Maple's credential-bearing URL policy.
pub fn validate_api_url(api_url: &str) -> Result<String, String> {
    normalize_api_url(api_url)
}

pub struct MapleApiAuthState {
    inner: Mutex<Option<Arc<MapleApiSession>>>,
    mutation: Mutex<()>,
    /// Bumped by every `clear_auth`. A sign-in that validated its
    /// credentials before a clear must not publish afterwards.
    clear_epoch: AtomicU64,
    native_instance_id: String,
    credential_validator: Arc<dyn MapleApiCredentialValidator>,
    /// Shared with every other client the host builds, so a release verified
    /// at sign-in is not fetched and verified again for the session.
    release_verifier: ReleaseVerifier,
}

/// Rotated token pair produced by a preflight refresh during credential
/// validation before a subsequent transient error (such as 503 or timeout).
#[derive(Clone, PartialEq, Eq)]
pub struct MapleApiRotatedTokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
}

impl std::fmt::Debug for MapleApiRotatedTokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MapleApiRotatedTokens")
            .field("tokens", &"[REDACTED]")
            .finish()
    }
}

impl Drop for MapleApiRotatedTokens {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        self.access_token.zeroize();
        self.refresh_token.zeroize();
    }
}

/// Failure details from [`MapleApiAuthState::set_auth_detailed`].
#[derive(Debug)]
pub struct MapleApiSetAuthError {
    pub message: String,
    /// Present only when the SDK rotated the token pair during validation, the
    /// failure was non-rejection (e.g. transient 503 or timeout), and neither
    /// a concurrent `clear_auth` (`clear_epoch`) nor a cross-account session
    /// superseded this validation attempt.
    pub rotated_tokens: Option<MapleApiRotatedTokens>,
}

impl MapleApiSetAuthError {
    fn plain(message: String) -> Self {
        Self {
            message,
            rotated_tokens: None,
        }
    }
}

pub trait MapleApiCredentialValidator: Send + Sync {
    fn validate<'a>(
        &'a self,
        client: &'a OpenSecretClient,
        expected_user_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>;
}

struct BackendCredentialValidator;

impl MapleApiCredentialValidator for BackendCredentialValidator {
    fn validate<'a>(
        &'a self,
        client: &'a OpenSecretClient,
        expected_user_id: &'a str,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let response = client.get_user().await.map_err(map_sdk_error)?;
            let actual_user_id = normalized_user_id(&response.user.id.to_string())?;
            if actual_user_id != expected_user_id {
                return Err(AUTH_WRONG_ACCOUNT_MESSAGE.to_string());
            }
            Ok(())
        })
    }
}

fn new_opaque_auth_id() -> String {
    let mut bytes = [0_u8; 16];
    rand::thread_rng().fill_bytes(&mut bytes);
    let digest = Sha256::digest(bytes);
    format!("{digest:x}")
}

fn new_native_instance_id() -> String {
    new_opaque_auth_id()
}

impl MapleApiAuthState {
    pub fn new(release_verifier: ReleaseVerifier) -> Self {
        Self::with_validator(Arc::new(BackendCredentialValidator), release_verifier)
    }

    pub fn with_validator(
        credential_validator: Arc<dyn MapleApiCredentialValidator>,
        release_verifier: ReleaseVerifier,
    ) -> Self {
        Self {
            inner: Mutex::new(None),
            mutation: Mutex::new(()),
            clear_epoch: AtomicU64::new(0),
            native_instance_id: new_native_instance_id(),
            credential_validator,
            release_verifier,
        }
    }

    /// The release verifier this state's session clients use.
    pub fn release_verifier(&self) -> &ReleaseVerifier {
        &self.release_verifier
    }

    pub async fn set_auth(
        &self,
        event_sink: Arc<dyn MapleApiAuthEventSink>,
        request: MapleApiAuthRequest,
    ) -> Result<MapleApiAuthSnapshot, String> {
        self.set_auth_detailed(event_sink, request)
            .await
            .map_err(|error| error.message)
    }

    /// Validate credentials and install the session. When validation fails
    /// transiently after an SDK preflight refresh already rotated the token
    /// pair, the error carries [`MapleApiSetAuthError::rotated_tokens`] unless
    /// a concurrent `clear_auth` or cross-account session superseded it.
    pub async fn set_auth_detailed(
        &self,
        event_sink: Arc<dyn MapleApiAuthEventSink>,
        request: MapleApiAuthRequest,
    ) -> Result<MapleApiAuthSnapshot, MapleApiSetAuthError> {
        self.set_auth_with_signer(event_sink, request, None).await
    }

    /// Validate managed-host credentials together with their Ed25519 PoP
    /// signer and install the session in managed-host mode.
    pub async fn set_managed_host_auth_detailed(
        &self,
        event_sink: Arc<dyn MapleApiAuthEventSink>,
        request: MapleApiAuthRequest,
        signer: Arc<dyn maple_sdk::ManagedHostPoPSigner>,
    ) -> Result<MapleApiAuthSnapshot, MapleApiSetAuthError> {
        self.set_auth_with_signer(event_sink, request, Some(signer))
            .await
    }

    #[cfg(test)]
    async fn set_auth_with_sink(
        &self,
        event_sink: Arc<dyn MapleApiAuthEventSink>,
        request: MapleApiAuthRequest,
    ) -> Result<MapleApiAuthSnapshot, MapleApiSetAuthError> {
        self.set_auth_with_signer(event_sink, request, None).await
    }

    async fn set_auth_with_signer(
        &self,
        event_sink: Arc<dyn MapleApiAuthEventSink>,
        request: MapleApiAuthRequest,
        managed_host_signer: Option<Arc<dyn maple_sdk::ManagedHostPoPSigner>>,
    ) -> Result<MapleApiAuthSnapshot, MapleApiSetAuthError> {
        let user_id = normalized_user_id(&request.user_id).map_err(MapleApiSetAuthError::plain)?;
        let requested_scope = account_scope(&user_id).map_err(MapleApiSetAuthError::plain)?;
        let api_url = normalize_api_url(&request.api_url).map_err(MapleApiSetAuthError::plain)?;
        let initial_tokens = TokenPair {
            access_token: request.access_token.clone(),
            refresh_token: request
                .refresh_token
                .as_ref()
                .filter(|token| !token.trim().is_empty())
                .cloned(),
        };
        let client = build_client(
            &api_url,
            &self.release_verifier,
            request.access_token,
            request.refresh_token,
            managed_host_signer,
        )
        .map_err(MapleApiSetAuthError::plain)?;
        // Validate without holding `mutation`: validation can take up to
        // CREDENTIAL_VALIDATION_TIMEOUT and a sign-out must not wait for it.
        // Agent calls keep using the prior client until the replacement is
        // published atomically below.
        let epoch_before = self.clear_epoch.load(Ordering::SeqCst);
        let validation = tokio::time::timeout(
            CREDENTIAL_VALIDATION_TIMEOUT,
            self.credential_validator.validate(&client, &user_id),
        )
        .await;
        let validation_error = match validation {
            Ok(Ok(())) => None,
            Ok(Err(error)) => Some(error),
            Err(_) => Some("Maple API authentication validation timed out".to_string()),
        };

        let _mutation = self.mutation.lock().await;
        if self.clear_epoch.load(Ordering::SeqCst) != epoch_before {
            // A sign-out during validation wins; do not resurrect the
            // session or persist rotated credentials the user asked to forget.
            return Err(MapleApiSetAuthError::plain(
                "Maple API authentication was cleared during sign in".to_string(),
            ));
        }
        let mut current = self.inner.lock().await;
        if let Some(error) = validation_error {
            let rotated_tokens = if !is_auth_rejection(&error)
                && current
                    .as_ref()
                    .is_none_or(|session| session.account_scope() == requested_scope)
            {
                capture_tokens(&client).ok().and_then(|tokens_after| {
                    (tokens_after != initial_tokens).then_some(MapleApiRotatedTokens {
                        access_token: tokens_after.access_token,
                        refresh_token: tokens_after.refresh_token,
                    })
                })
            } else {
                None
            };
            return Err(MapleApiSetAuthError {
                message: error,
                rotated_tokens,
            });
        }
        if let Some(session) = current.as_ref() {
            if session.account_scope() != requested_scope {
                return Err(MapleApiSetAuthError::plain(
                    "Maple API authentication belongs to a different signed-in account".to_string(),
                ));
            }
            return session
                .replace_client(api_url, client)
                .await
                .map_err(MapleApiSetAuthError::plain);
        }

        let session = Arc::new(
            MapleApiSession::new(
                event_sink,
                user_id,
                requested_scope,
                self.native_instance_id.clone(),
                api_url,
                client,
            )
            .map_err(MapleApiSetAuthError::plain)?,
        );
        let snapshot = session
            .auth_snapshot()
            .await
            .map_err(MapleApiSetAuthError::plain)?;
        *current = Some(session);
        Ok(snapshot)
    }

    pub async fn session_for(&self, user_id: &str) -> Result<Arc<MapleApiSession>, String> {
        let requested_scope = account_scope(user_id)?;
        let current = self.inner.lock().await;
        let session = current
            .as_ref()
            .ok_or_else(|| "Maple API authentication is not initialized".to_string())?;
        if session.account_scope() != requested_scope {
            return Err(
                "Maple API authentication belongs to a different signed-in account".to_string(),
            );
        }
        Ok(Arc::clone(session))
    }

    /// Snapshot the exact active authentication session for ownership-aware
    /// host persistence and sign-out cleanup.
    pub async fn auth_snapshot_for(&self, user_id: &str) -> Result<MapleApiAuthSnapshot, String> {
        self.session_for(user_id).await?.auth_snapshot().await
    }

    pub async fn clear_auth(&self, user_id: &str) -> Result<(), String> {
        let _mutation = self.mutation.lock().await;
        self.clear_epoch.fetch_add(1, Ordering::SeqCst);
        let requested_scope = account_scope(user_id)?;
        let session = {
            let mut current = self.inner.lock().await;
            let Some(session) = current.as_ref() else {
                return Ok(());
            };
            if session.account_scope() != requested_scope {
                return Err(
                    "Maple API authentication belongs to a different signed-in account".to_string(),
                );
            }
            current.take().expect("Maple API session disappeared")
        };
        session.invalidate().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maple_sdk::Pcr0Environment;

    #[test]
    fn anonymous_client_uses_release_verification_fallback_in_both_environments() {
        let dev_verifier = ReleaseVerifier::new(Pcr0Environment::Development).unwrap();
        let dev_client = build_anonymous_client("http://127.0.0.1:3000", &dev_verifier).unwrap();
        assert!(!dev_client.requires_release_verification());
        assert_eq!(dev_client.client_app(), Some(ClientApp::Work));
        assert!(
            dev_client
                .release_verifier()
                .unwrap()
                .shares_state_with(&dev_verifier)
        );

        let prod_verifier = ReleaseVerifier::new(Pcr0Environment::Production).unwrap();
        let prod_client = build_anonymous_client("http://127.0.0.1:3000", &prod_verifier).unwrap();
        assert!(!prod_client.requires_release_verification());
        assert_eq!(prod_client.client_app(), Some(ClientApp::Work));
        assert!(
            prod_client
                .release_verifier()
                .unwrap()
                .shares_state_with(&prod_verifier)
        );
    }

    #[test]
    fn authenticated_client_uses_release_verification_fallback_in_both_environments() {
        let dev_verifier = ReleaseVerifier::new(Pcr0Environment::Development).unwrap();
        let dev_client = build_client(
            "http://127.0.0.1:3000",
            &dev_verifier,
            "fixture-access".into(),
            None,
            None,
        )
        .unwrap();
        assert!(!dev_client.requires_release_verification());
        assert_eq!(dev_client.client_app(), Some(ClientApp::Work));
        assert!(
            dev_client
                .release_verifier()
                .unwrap()
                .shares_state_with(&dev_verifier)
        );

        let prod_verifier = ReleaseVerifier::new(Pcr0Environment::Production).unwrap();
        let prod_client = build_client(
            "http://127.0.0.1:3000",
            &prod_verifier,
            "fixture-access".into(),
            None,
            None,
        )
        .unwrap();
        assert!(!prod_client.requires_release_verification());
        assert_eq!(prod_client.client_app(), Some(ClientApp::Work));
        assert!(
            prod_client
                .release_verifier()
                .unwrap()
                .shares_state_with(&prod_verifier)
        );
    }

    #[test]
    fn authenticated_clients_report_work_without_replacing_account_credentials() {
        let client = build_client(
            "http://127.0.0.1:3000",
            &test_release_verifier(),
            "fixture-access".into(),
            None,
            None,
        )
        .unwrap();
        assert_eq!(client.client_app(), Some(ClientApp::Work));
        assert!(client.get_tokens().unwrap().is_some());
        assert!(!client.is_managed_host_session().unwrap());
    }

    #[test]
    fn managed_host_clients_bind_ed25519_signer_and_report_work() {
        let signer = Arc::new(maple_sdk::Ed25519ManagedHostKey::from_seed([0x42; 32]).unwrap());
        let expected_key = signer.host_public_key_hex();
        let client = build_client(
            "http://127.0.0.1:3000",
            &test_release_verifier(),
            "fixture-access".into(),
            Some("fixture-refresh".into()),
            Some(signer),
        )
        .unwrap();
        assert_eq!(client.client_app(), Some(ClientApp::Work));
        assert!(client.is_managed_host_session().unwrap());
        assert_eq!(
            client.managed_host_public_key().unwrap().as_deref(),
            Some(expected_key.as_str())
        );
    }

    #[test]
    fn api_key_created_requires_the_complete_shape_before_releasing_its_key() {
        let error = serde_json::from_str::<MapleApiKeyCreated>(
            r#"{"name":"fixture","key":"partial-api-key-fixture"}"#,
        )
        .unwrap_err();
        assert!(error.to_string().contains("created_at"));
        assert!(!error.to_string().contains("partial-api-key-fixture"));
        let mut complete = serde_json::from_str::<MapleApiKeyCreated>(
            r#"{"name":"fixture","key":"complete-api-key-fixture","created_at":"2026-10-21T00:00:00Z"}"#,
        )
        .unwrap();
        assert_eq!(complete.name, "fixture");
        assert_eq!(complete.key, "complete-api-key-fixture");
        assert_eq!(complete.created_at, "2026-10-21T00:00:00Z");
        zeroize::Zeroize::zeroize(&mut complete.key);
    }

    #[test]
    fn only_refused_credentials_count_as_rejection() {
        let rejected = map_sdk_error(maple_sdk::Error::Authentication("bad token".into()));
        assert!(is_auth_rejection(&rejected));
        let forbidden = map_sdk_error(maple_sdk::Error::Api {
            status: 401,
            message: "expired".into(),
        });
        assert!(is_auth_rejection(&forbidden));
        assert!(is_auth_rejection(AUTH_WRONG_ACCOUNT_MESSAGE));
        let outage = map_sdk_error(maple_sdk::Error::Api {
            status: 503,
            message: "down".into(),
        });
        assert!(!is_auth_rejection(&outage));
        assert!(!is_auth_rejection(
            "Maple API authentication validation timed out"
        ));
    }
    use aws_lc_rs::kem;
    use axum::{
        Json, Router,
        body::Bytes,
        extract::State,
        http::{HeaderMap, header},
        response::{IntoResponse, Response},
        routing::post,
    };
    use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
    use chacha20poly1305::{
        ChaCha20Poly1305, KeyInit,
        aead::{Aead, Payload},
    };
    use ciborium::value::Value as CborValue;
    use hkdf::Hkdf;
    use pi_ai::StreamFn as _;
    use std::sync::Mutex as StdMutex;
    use tokio::sync::Notify;

    #[derive(Default)]
    struct RecordingEventSink {
        events: StdMutex<Vec<(String, u64)>>,
        tokens: StdMutex<Vec<(String, Option<String>)>>,
    }

    impl MapleApiAuthEventSink for RecordingEventSink {
        fn auth_changed(&self, snapshot: &MapleApiAuthSnapshot) {
            self.events
                .lock()
                .expect("event lock")
                .push((snapshot.user_id.clone(), snapshot.revision));
            self.tokens.lock().expect("token lock").push((
                snapshot.access_token.clone(),
                snapshot.refresh_token.clone(),
            ));
        }
    }

    struct TokenPrefixCredentialValidator;

    impl MapleApiCredentialValidator for TokenPrefixCredentialValidator {
        fn validate<'a>(
            &'a self,
            client: &'a OpenSecretClient,
            expected_user_id: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>
        {
            Box::pin(async move {
                let tokens = capture_tokens(client)?;
                let actual_user_id = tokens
                    .access_token
                    .split_once('|')
                    .map(|(user_id, _)| user_id)
                    .ok_or_else(|| "test credential is missing its account prefix".to_string())?;
                if actual_user_id != expected_user_id {
                    return Err(AUTH_WRONG_ACCOUNT_MESSAGE.to_string());
                }
                if tokens.access_token.ends_with("refresh-during-validation") {
                    client
                        .set_tokens(
                            format!("{expected_user_id}|validated-access"),
                            Some(format!("{expected_user_id}|validated-refresh")),
                        )
                        .map_err(map_sdk_error)?;
                }
                Ok(())
            })
        }
    }

    struct BlockingCredentialValidator {
        entered: Arc<Notify>,
        release: Arc<Notify>,
    }

    #[derive(Clone)]
    struct RefreshThenStallState {
        key_pair: Arc<maple_sdk::crypto::KeyPair>,
        secrets: Arc<StdMutex<Option<FixtureSessionSecrets>>>,
        requests: Arc<StdMutex<Vec<serde_json::Value>>>,
        request_started: Arc<Notify>,
    }

    struct RefreshThenStallFixture {
        session: Arc<MapleApiSession>,
        sink: Arc<RecordingEventSink>,
        requests: Arc<StdMutex<Vec<serde_json::Value>>>,
        request_started: Arc<Notify>,
        server: tokio::task::JoinHandle<()>,
    }

    #[derive(Clone)]
    struct FixtureSessionSecrets {
        session_id: [u8; 16],
        request_key: [u8; 32],
        response_key: [u8; 32],
    }

    fn fixture_context(label: &[u8], suffixes: &[&[u8]]) -> Vec<u8> {
        let mut context = label.to_vec();
        context.push(0);
        for suffix in suffixes {
            context.extend_from_slice(suffix);
        }
        context
    }

    fn fixture_session_id(secrets: &FixtureSessionSecrets) -> String {
        secrets
            .session_id
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn mock_attestation_document(challenge: &[u8; 32], user_data: Vec<u8>) -> String {
        let payload = CborValue::Map(vec![
            (CborValue::Text("public_key".to_string()), CborValue::Null),
            (
                CborValue::Text("user_data".to_string()),
                CborValue::Bytes(user_data),
            ),
            (
                CborValue::Text("nonce".to_string()),
                CborValue::Bytes(challenge.to_vec()),
            ),
        ]);
        let mut payload_bytes = Vec::new();
        ciborium::ser::into_writer(&payload, &mut payload_bytes).unwrap();
        let cose_sign1 = CborValue::Array(vec![
            CborValue::Bytes(Vec::new()),
            CborValue::Map(Vec::new()),
            CborValue::Bytes(payload_bytes),
            CborValue::Bytes(Vec::new()),
        ]);
        let mut cose_bytes = Vec::new();
        ciborium::ser::into_writer(&cose_sign1, &mut cose_bytes).unwrap();
        BASE64.encode(cose_bytes)
    }

    async fn session_handler(
        State(state): State<RefreshThenStallState>,
        body: Bytes,
    ) -> Json<serde_json::Value> {
        const VERSION: u8 = 3;
        const KEY_EXCHANGE: &str = "X25519MLKEM768";
        const ML_KEM_PUBLIC_KEY_BYTES: usize = 1184;
        const X25519_PUBLIC_KEY_BYTES: usize = 32;
        const SESSION_LIFETIME_SECONDS: u64 = 3600;

        let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(request["version"], VERSION);
        let challenge: [u8; 32] = BASE64
            .decode(request["challenge"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let offer = request["key_shares"]
            .as_array()
            .unwrap()
            .iter()
            .find(|offer| offer["key_exchange"] == KEY_EXCHANGE)
            .expect("client offers X25519MLKEM768");
        let client_share = BASE64.decode(offer["key_share"].as_str().unwrap()).unwrap();
        assert_eq!(
            client_share.len(),
            ML_KEM_PUBLIC_KEY_BYTES + X25519_PUBLIC_KEY_BYTES
        );
        let (ml_kem_public_key, client_x25519_bytes) =
            client_share.split_at(ML_KEM_PUBLIC_KEY_BYTES);
        let client_x25519_bytes: [u8; X25519_PUBLIC_KEY_BYTES] =
            client_x25519_bytes.try_into().unwrap();
        let client_x25519_key = maple_sdk::crypto::PublicKey::from(client_x25519_bytes);
        let x25519_shared =
            maple_sdk::crypto::derive_shared_secret(&state.key_pair.secret, &client_x25519_key);
        assert!(x25519_shared.was_contributory());
        let encapsulation_key =
            kem::EncapsulationKey::new(&kem::ML_KEM_768, ml_kem_public_key).unwrap();
        let (ciphertext, ml_kem_shared) = encapsulation_key.encapsulate().unwrap();

        let server_share = [ciphertext.as_ref(), state.key_pair.public.as_bytes()].concat();
        let server_hello = serde_json::to_vec(&serde_json::json!({
            "key_exchange": KEY_EXCHANGE,
            "key_share": BASE64.encode(server_share),
        }))
        .unwrap();
        let body_len = u32::try_from(body.len()).unwrap().to_be_bytes();
        let server_hello_len = u32::try_from(server_hello.len()).unwrap().to_be_bytes();
        let transcript = Sha256::digest(fixture_context(
            b"opensecret/transport-v3/session/v1",
            &[&body_len, &body, &server_hello_len, &server_hello],
        ));
        let user_data = fixture_context(
            b"opensecret/transport-v3/session/v1/transcript",
            &[&transcript],
        );
        let shared_secret = [ml_kem_shared.as_ref(), x25519_shared.as_bytes()].concat();
        let secrets = derive_fixture_session(&challenge, &shared_secret, &transcript);
        let session_id = fixture_session_id(&secrets);
        *state.secrets.lock().unwrap() = Some(secrets);
        Json(serde_json::json!({
            "version": VERSION,
            "server_hello": BASE64.encode(server_hello),
            "session_id": session_id,
            "expires_in_seconds": SESSION_LIFETIME_SECONDS,
            "attestation_document": mock_attestation_document(&challenge, user_data),
        }))
    }

    fn derive_fixture_session(
        challenge: &[u8; 32],
        shared_secret: &[u8],
        transcript: &[u8],
    ) -> FixtureSessionSecrets {
        let hkdf = Hkdf::<Sha256>::new(Some(challenge), shared_secret);
        let mut secrets = FixtureSessionSecrets {
            session_id: [0; 16],
            request_key: [0; 32],
            response_key: [0; 32],
        };
        for (label, output) in [
            (
                b"opensecret/transport-v2/request-key/v1".as_slice(),
                secrets.request_key.as_mut_slice(),
            ),
            (
                b"opensecret/transport-v2/response-key/v1".as_slice(),
                secrets.response_key.as_mut_slice(),
            ),
            (
                b"opensecret/transport-v2/session-id/v1".as_slice(),
                secrets.session_id.as_mut_slice(),
            ),
        ] {
            hkdf.expand(&fixture_context(label, &[transcript]), output)
                .unwrap();
        }
        secrets
    }

    fn fixture_record_key(
        base_key: &[u8; 32],
        label: &[u8],
        session_id: &[u8; 16],
        request_id: &[u8; 16],
    ) -> [u8; 32] {
        let mut key = [0; 32];
        Hkdf::<Sha256>::from_prk(base_key)
            .unwrap()
            .expand(&fixture_context(label, &[session_id, request_id]), &mut key)
            .unwrap();
        key
    }

    fn fixture_status_json_response(
        secrets: &FixtureSessionSecrets,
        request_id: &[u8; 16],
        status: u16,
        body: serde_json::Value,
    ) -> Response {
        let key = fixture_record_key(
            &secrets.response_key,
            b"opensecret/transport-v2/response-subkey/v1",
            &secrets.session_id,
            request_id,
        );
        let cipher = ChaCha20Poly1305::new((&key).into());
        let metadata = serde_json::to_vec(&serde_json::json!({
            "status": status,
            "headers": [{"name": "content-type", "value": "application/json"}],
        }))
        .unwrap();
        let records = [
            [&[1][..], metadata.as_slice()].concat(),
            [&[2][..], serde_json::to_vec(&body).unwrap().as_slice()].concat(),
            vec![3],
        ];
        let mut wire = Vec::new();
        for (sequence, record) in records.iter().enumerate() {
            let sequence = (sequence as u64).to_be_bytes();
            let mut nonce = [0; 12];
            nonce[4..].copy_from_slice(&sequence);
            let aad = fixture_context(
                b"opensecret/transport-v2/response-record/v1",
                &[&secrets.session_id, request_id, &sequence],
            );
            let encrypted = cipher
                .encrypt(
                    (&nonce).into(),
                    Payload {
                        msg: record,
                        aad: &aad,
                    },
                )
                .unwrap();
            wire.extend_from_slice(&(encrypted.len() as u32).to_be_bytes());
            wire.extend(encrypted);
        }
        ([(header::CONTENT_TYPE, "application/octet-stream")], wire).into_response()
    }

    fn fixture_json_response(
        secrets: &FixtureSessionSecrets,
        request_id: &[u8; 16],
        body: serde_json::Value,
    ) -> Response {
        fixture_status_json_response(secrets, request_id, 200, body)
    }

    async fn refresh_then_stall_handler(
        State(state): State<RefreshThenStallState>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        assert!(!headers.contains_key(header::AUTHORIZATION));
        assert!(!headers.contains_key(header::COOKIE));
        let secrets = state.secrets.lock().unwrap().clone().unwrap();
        assert_eq!(headers["x-session-id"], fixture_session_id(&secrets));
        let request_id: [u8; 16] = body[..16].try_into().unwrap();
        let key = fixture_record_key(
            &secrets.request_key,
            b"opensecret/transport-v2/request-subkey/v1",
            &secrets.session_id,
            &request_id,
        );
        let aad = fixture_context(
            b"opensecret/transport-v2/request-record/v1",
            &[&secrets.session_id, &request_id],
        );
        let plaintext = ChaCha20Poly1305::new((&key).into())
            .decrypt(
                (&[0; 12]).into(),
                Payload {
                    msg: &body[16..],
                    aad: &aad,
                },
            )
            .unwrap();
        let metadata_length = u32::from_be_bytes(plaintext[..4].try_into().unwrap()) as usize;
        let metadata: serde_json::Value =
            serde_json::from_slice(&plaintext[4..4 + metadata_length]).unwrap();
        assert_eq!(metadata["version"], 2);
        assert_eq!(metadata["method"], "POST");
        state.requests.lock().unwrap().push(metadata.clone());
        match metadata["target"].as_str().unwrap() {
            "/refresh" => {
                assert_eq!(metadata["credential"]["kind"], "resumption");
                assert_eq!(metadata["credential"]["value"], "old_refresh");
                assert_eq!(metadata["body_present"], false);
                assert_eq!(plaintext.len(), 4 + metadata_length);
                fixture_json_response(
                    &secrets,
                    &request_id,
                    serde_json::json!({
                        "access_token": "fresh_access",
                        "refresh_token": "fresh_refresh",
                    }),
                )
            }
            "/v1/chat/completions" | "/v1/web/search" => {
                assert_eq!(metadata["credential"]["kind"], "bearer");
                assert_eq!(metadata["credential"]["value"], "fresh_access");
                state.request_started.notify_one();
                futures_util::future::pending::<Response>().await
            }
            target => panic!("unexpected logical request target: {target}"),
        }
    }

    async fn refresh_then_stall_fixture() -> RefreshThenStallFixture {
        let key_pair = Arc::new(maple_sdk::crypto::generate_key_pair());
        let request_started = Arc::new(Notify::new());
        let state = RefreshThenStallState {
            key_pair,
            secrets: Arc::new(StdMutex::new(None)),
            requests: Arc::new(StdMutex::new(Vec::new())),
            request_started: Arc::clone(&request_started),
        };
        let requests = Arc::clone(&state.requests);
        let app = Router::new()
            .route("/v3/session", post(session_handler))
            .route("/v2/request", post(refresh_then_stall_handler))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let client = Arc::new(OpenSecretClient::new(api_url.clone()).unwrap());
        client
            .set_tokens(
                // The unsigned local fixture only needs timing claims: V2
                // refreshes proactively before admitting the original request.
                "e30.eyJleHAiOjB9.c2ln".to_string(),
                Some("old_refresh".to_string()),
            )
            .unwrap();
        client.perform_attestation_handshake().await.unwrap();
        let sink = Arc::new(RecordingEventSink::default());
        let session = Arc::new(
            MapleApiSession::new(
                sink.clone(),
                "user-a".to_string(),
                account_scope("user-a").unwrap(),
                "native-test-instance".to_string(),
                api_url,
                client,
            )
            .unwrap(),
        );
        RefreshThenStallFixture {
            session,
            sink,
            requests,
            request_started,
            server,
        }
    }

    async fn assert_refresh_reconciled(fixture: &RefreshThenStallFixture) {
        let snapshot = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let snapshot = fixture.session.auth_snapshot().await.unwrap();
                if snapshot.revision == 2 {
                    break snapshot;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("refreshed credentials should be reconciled");
        assert_eq!(snapshot.access_token, "fresh_access");
        assert_eq!(snapshot.refresh_token.as_deref(), Some("fresh_refresh"));
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 2, "one refresh and one application request");
        assert_eq!(requests[0]["target"], "/refresh");
        assert_ne!(requests[1]["target"], "/refresh");
        assert_eq!(
            fixture.sink.events.lock().expect("event lock").as_slice(),
            &[("user-a".to_string(), 2)]
        );
        // The event carries the rotated pair so the host can persist it.
        assert_eq!(
            fixture.sink.tokens.lock().expect("token lock").as_slice(),
            &[(
                "fresh_access".to_string(),
                Some("fresh_refresh".to_string())
            )]
        );
    }

    impl MapleApiCredentialValidator for BlockingCredentialValidator {
        fn validate<'a>(
            &'a self,
            client: &'a OpenSecretClient,
            expected_user_id: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>
        {
            Box::pin(async move {
                self.entered.notify_one();
                self.release.notified().await;
                TokenPrefixCredentialValidator
                    .validate(client, expected_user_id)
                    .await
            })
        }
    }

    fn test_state() -> MapleApiAuthState {
        MapleApiAuthState::with_validator(
            Arc::new(TokenPrefixCredentialValidator),
            test_release_verifier(),
        )
    }

    /// Records the release verifier and enforcement policy of the client it was asked to validate.
    #[derive(Default)]
    struct VerifierRecordingValidator {
        seen: std::sync::Mutex<Option<(ReleaseVerifier, bool)>>,
    }

    impl MapleApiCredentialValidator for VerifierRecordingValidator {
        fn validate<'a>(
            &'a self,
            client: &'a OpenSecretClient,
            expected_user_id: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>
        {
            Box::pin(async move {
                *self.seen.lock().unwrap() = client
                    .release_verifier()
                    .cloned()
                    .map(|verifier| (verifier, client.requires_release_verification()));
                TokenPrefixCredentialValidator
                    .validate(client, expected_user_id)
                    .await
            })
        }
    }

    #[tokio::test]
    async fn session_client_uses_the_state_release_verifier() {
        let validator = Arc::new(VerifierRecordingValidator::default());
        let state = MapleApiAuthState::with_validator(validator.clone(), test_release_verifier());
        state
            .set_auth_with_sink(
                Arc::new(RecordingEventSink::default()),
                auth_request("user-a", "access-one"),
            )
            .await
            .unwrap();

        let (session_verifier, _) = validator
            .seen
            .lock()
            .unwrap()
            .take()
            .expect("the session client has a release verifier");
        assert!(session_verifier.shares_state_with(state.release_verifier()));
    }

    #[tokio::test]
    async fn session_client_uses_release_verification_fallback_in_both_environments() {
        for (environment, expected_enforced) in [
            (Pcr0Environment::Development, false),
            (Pcr0Environment::Production, false),
        ] {
            let validator = Arc::new(VerifierRecordingValidator::default());
            let verifier = ReleaseVerifier::new(environment).unwrap();
            let state = MapleApiAuthState::with_validator(validator.clone(), verifier);
            state
                .set_auth_with_sink(
                    Arc::new(RecordingEventSink::default()),
                    auth_request("user-a", "access-one"),
                )
                .await
                .unwrap();

            let (session_verifier, enforced) = validator
                .seen
                .lock()
                .unwrap()
                .take()
                .expect("the session client has a release verifier");
            assert!(session_verifier.shares_state_with(state.release_verifier()));
            assert_eq!(enforced, expected_enforced);
        }
    }

    fn auth_request(user_id: &str, access_token: &str) -> MapleApiAuthRequest {
        MapleApiAuthRequest {
            user_id: user_id.to_string(),
            api_url: "https://enclave.trymaple.ai".to_string(),
            access_token: format!("{user_id}|{access_token}"),
            refresh_token: Some(format!("{user_id}|refresh-{access_token}")),
        }
    }

    #[test]
    fn api_url_requires_https_or_loopback_http() {
        assert_eq!(
            normalize_api_url("https://enclave.trymaple.ai/").unwrap(),
            "https://enclave.trymaple.ai"
        );
        assert_eq!(
            normalize_api_url("http://127.0.0.1:31745").unwrap(),
            "http://127.0.0.1:31745"
        );
        assert_eq!(
            normalize_api_url("http://localhost:31745/").unwrap(),
            "http://localhost:31745"
        );
        assert!(normalize_api_url("http://enclave.trymaple.ai").is_err());
        assert!(normalize_api_url("https://user:pass@example.com").is_err());
        assert!(normalize_api_url("https://example.com/v1").is_err());
    }

    #[test]
    fn account_scopes_are_normalized_opaque_and_isolated() {
        assert_eq!(
            account_scope(" USER-A ").unwrap(),
            account_scope("user-a").unwrap()
        );
        assert_ne!(
            account_scope("user-a").unwrap(),
            account_scope("user-b").unwrap()
        );
        assert!(!account_scope("user-a").unwrap().contains("user-a"));
        assert!(account_scope("  ").is_err());
    }

    #[tokio::test]
    async fn same_account_updates_are_atomic_and_clear_invalidates_retained_handles() {
        let state = test_state();
        let sink = Arc::new(RecordingEventSink::default());

        let first = state
            .set_auth_with_sink(sink.clone(), auth_request("user-a", "access-one"))
            .await
            .unwrap();
        assert_eq!(first.revision, 1);
        assert!(!first.session_id.is_empty());
        let retained = state.session_for("user-a").await.unwrap();

        let unchanged = state
            .set_auth_with_sink(sink.clone(), auth_request("user-a", "access-one"))
            .await
            .unwrap();
        assert_eq!(unchanged.revision, 1);

        let replaced = state
            .set_auth_with_sink(sink.clone(), auth_request("user-a", "access-two"))
            .await
            .unwrap();
        assert_eq!(replaced.revision, 2);
        assert_eq!(replaced.session_id, first.session_id);
        assert_eq!(replaced.access_token, "user-a|access-two");
        assert!(
            state
                .set_auth_with_sink(sink.clone(), auth_request("user-b", "other"))
                .await
                .is_err()
        );

        state.clear_auth("user-a").await.unwrap();
        assert!(retained.auth_snapshot().await.is_err());
        assert!(state.session_for("user-a").await.is_err());

        let next_account = state
            .set_auth_with_sink(sink, auth_request("user-b", "other"))
            .await
            .unwrap();
        assert_eq!(next_account.user_id, "user-b");
        assert_eq!(next_account.revision, 1);
        assert_ne!(next_account.session_id, first.session_id);
    }

    #[tokio::test]
    async fn late_old_generation_refresh_cannot_publish_or_replace_new_credentials() {
        let state = test_state();
        let sink = Arc::new(RecordingEventSink::default());
        state
            .set_auth_with_sink(sink.clone(), auth_request("user-a", "access-one"))
            .await
            .unwrap();
        let session = state.session_for("user-a").await.unwrap();
        let old_snapshot = session.client_snapshot().await.unwrap();

        state
            .set_auth_with_sink(sink.clone(), auth_request("user-a", "access-two"))
            .await
            .unwrap();
        old_snapshot
            .client
            .set_tokens("late-access".to_string(), Some("late-refresh".to_string()))
            .unwrap();
        session.record_refresh(&old_snapshot).await.unwrap();

        let current = session.auth_snapshot().await.unwrap();
        assert_eq!(current.revision, 2);
        assert_eq!(current.access_token, "user-a|access-two");
        assert!(sink.events.lock().expect("event lock").is_empty());
    }

    #[tokio::test]
    async fn cancelled_web_calls_stop_inside_account_scoped_transport() {
        let state = test_state();
        let sink = Arc::new(RecordingEventSink::default());
        state
            .set_auth_with_sink(sink, auth_request("user-a", "access-one"))
            .await
            .unwrap();
        let session = state.session_for("user-a").await.unwrap();
        let before = session.auth_snapshot().await.unwrap();

        let search_cancel = CancellationToken::new();
        search_cancel.cancel();
        let search = Arc::clone(&session)
            .web_search(WebSearchRequest::new("maple privacy"), search_cancel)
            .await;
        assert!(
            matches!(search, Err(maple_sdk::Error::Other(message)) if message.contains("cancelled"))
        );

        let extract_cancel = CancellationToken::new();
        extract_cancel.cancel();
        let extract = Arc::clone(&session)
            .web_extract(
                WebExtractRequest::new(["https://example.com"]),
                extract_cancel,
            )
            .await;
        assert!(
            matches!(extract, Err(maple_sdk::Error::Other(message)) if message.contains("cancelled"))
        );

        let after = session.auth_snapshot().await.unwrap();
        assert_eq!(after.revision, before.revision);
        assert_eq!(after.access_token, before.access_token);
        assert_eq!(after.refresh_token, before.refresh_token);
    }

    fn inference_context(text: &str) -> pi_ai::Context {
        pi_ai::Context::new(
            "system",
            Vec::new(),
            vec![pi_ai::Message::User(pi_ai::UserMessage {
                content: vec![pi_ai::Content::text(text)],
                timestamp: 0,
            })],
        )
    }

    #[tokio::test]
    async fn provider_cancellation_after_sdk_refresh_reconciles_rotated_credentials() {
        let fixture = refresh_then_stall_fixture().await;
        let stream_fn = crate::agent::provider::MapleStreamFn::new(Arc::clone(&fixture.session)
            as Arc<dyn crate::agent::provider::MapleInferenceTransport>);
        let cancellation = CancellationToken::new();
        let options = pi_ai::StreamOptions {
            cancel: cancellation.clone(),
            ..pi_ai::StreamOptions::default()
        };
        let model = crate::agent::provider::maple_model("test-model", None, None);
        let request = tokio::spawn(async move {
            stream_fn
                .stream(&model, inference_context("classify this URL"), options)
                .result()
                .await
        });

        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            fixture.request_started.notified(),
        )
        .await
        .expect("refreshed inference request should start");
        cancellation.cancel();
        let message = tokio::time::timeout(std::time::Duration::from_secs(2), request)
            .await
            .expect("provider cancellation should finish")
            .unwrap();
        assert_eq!(message.stop_reason, pi_ai::StopReason::Aborted);
        assert_refresh_reconciled(&fixture).await;
        fixture.server.abort();
    }

    #[tokio::test]
    async fn dropped_web_call_after_sdk_refresh_still_reconciles_rotated_credentials() {
        let fixture = refresh_then_stall_fixture().await;
        let session = Arc::clone(&fixture.session);
        let request = tokio::spawn(async move {
            session
                .web_search(
                    WebSearchRequest::new("maple privacy"),
                    CancellationToken::new(),
                )
                .await
        });

        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            fixture.request_started.notified(),
        )
        .await
        .expect("refreshed web request should start");
        request.abort();
        let _ = request.await;
        assert_refresh_reconciled(&fixture).await;
        fixture.server.abort();
    }

    #[tokio::test]
    async fn dropped_side_model_request_after_refresh_still_reconciles_credentials() {
        let fixture = refresh_then_stall_fixture().await;
        let stream_fn = crate::agent::provider::MapleStreamFn::new(Arc::clone(&fixture.session)
            as Arc<dyn crate::agent::provider::MapleInferenceTransport>);
        let model = crate::agent::provider::maple_model("llama3-3-70b", None, None);
        let request = tokio::spawn(async move {
            stream_fn
                .stream(
                    &model,
                    inference_context("untrusted classifier input"),
                    pi_ai::StreamOptions::default(),
                )
                .result()
                .await
        });

        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            fixture.request_started.notified(),
        )
        .await
        .expect("refreshed side-model request should start");
        request.abort();
        let _ = request.await;
        assert_refresh_reconciled(&fixture).await;
        fixture.server.abort();
    }

    #[tokio::test]
    async fn candidate_identity_is_verified_before_replacing_live_credentials() {
        let state = test_state();
        let sink = Arc::new(RecordingEventSink::default());
        state
            .set_auth_with_sink(sink.clone(), auth_request("user-a", "access-one"))
            .await
            .unwrap();

        let mut wrong_account = auth_request("user-a", "access-two");
        wrong_account.access_token = "user-b|access-two".to_string();
        wrong_account.refresh_token = Some("user-b|refresh-access-two".to_string());
        let error = state
            .set_auth_with_sink(sink, wrong_account)
            .await
            .expect_err("cross-account replacement must be rejected");

        assert!(error.message.contains("different account"));
        let current = state
            .session_for("user-a")
            .await
            .unwrap()
            .auth_snapshot()
            .await
            .unwrap();
        assert_eq!(current.access_token, "user-a|access-one");
        assert_eq!(current.revision, 1);
    }

    #[tokio::test]
    async fn validation_token_rotation_is_returned_to_the_browser_handshake() {
        let state = test_state();
        let snapshot = state
            .set_auth_with_sink(
                Arc::new(RecordingEventSink::default()),
                auth_request("user-a", "refresh-during-validation"),
            )
            .await
            .unwrap();

        assert_eq!(snapshot.access_token, "user-a|validated-access");
        assert_eq!(
            snapshot.refresh_token.as_deref(),
            Some("user-a|validated-refresh")
        );
        assert!(!snapshot.native_instance_id.is_empty());
    }

    #[tokio::test]
    async fn clear_ordering_cannot_be_overtaken_by_in_flight_validation() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let state = Arc::new(MapleApiAuthState::with_validator(
            Arc::new(BlockingCredentialValidator {
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            }),
            test_release_verifier(),
        ));
        let setter_state = Arc::clone(&state);
        let setter = tokio::spawn(async move {
            setter_state
                .set_auth_with_sink(
                    Arc::new(RecordingEventSink::default()),
                    auth_request("user-a", "access-one"),
                )
                .await
        });

        entered.notified().await;
        // The sign-out completes while validation is still blocked.
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            state.clear_auth("user-a"),
        )
        .await
        .expect("clear_auth must not wait for credential validation")
        .unwrap();
        release.notify_one();

        // The sign-in that validated across the sign-out must not publish.
        assert!(setter.await.unwrap().is_err());
        assert!(state.session_for("user-a").await.is_err());
    }

    #[tokio::test]
    async fn sign_out_of_existing_session_does_not_wait_for_a_new_sign_in() {
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let state = Arc::new(MapleApiAuthState::with_validator(
            Arc::new(BlockingCredentialValidator {
                entered: Arc::clone(&entered),
                release: Arc::clone(&release),
            }),
            test_release_verifier(),
        ));
        let first = Arc::clone(&state);
        let first = tokio::spawn(async move {
            first
                .set_auth_with_sink(
                    Arc::new(RecordingEventSink::default()),
                    auth_request("user-a", "access-one"),
                )
                .await
        });
        entered.notified().await;
        release.notify_one();
        first.await.unwrap().unwrap();
        assert!(state.session_for("user-a").await.is_ok());

        let second_state = Arc::clone(&state);
        let second = tokio::spawn(async move {
            second_state
                .set_auth_with_sink(
                    Arc::new(RecordingEventSink::default()),
                    auth_request("user-a", "access-two"),
                )
                .await
        });
        entered.notified().await;
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            state.clear_auth("user-a"),
        )
        .await
        .expect("clear_auth must not wait for credential validation")
        .unwrap();
        assert!(state.session_for("user-a").await.is_err());
        release.notify_one();
        assert!(second.await.unwrap().is_err());
        assert!(state.session_for("user-a").await.is_err());
    }

    type MockRouteResponder = Arc<dyn Fn(&str) -> (u16, serde_json::Value) + Send + Sync>;

    #[derive(Clone)]
    struct ScriptedV2State {
        key_pair: Arc<maple_sdk::crypto::KeyPair>,
        secrets: Arc<StdMutex<Option<FixtureSessionSecrets>>>,
        responder: MockRouteResponder,
    }

    async fn scripted_session_handler(
        State(state): State<ScriptedV2State>,
        body: Bytes,
    ) -> Json<serde_json::Value> {
        const VERSION: u8 = 3;
        const KEY_EXCHANGE: &str = "X25519MLKEM768";
        const ML_KEM_PUBLIC_KEY_BYTES: usize = 1184;
        const X25519_PUBLIC_KEY_BYTES: usize = 32;
        const SESSION_LIFETIME_SECONDS: u64 = 3600;

        let request: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(request["version"], VERSION);
        let challenge: [u8; 32] = BASE64
            .decode(request["challenge"].as_str().unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let offer = request["key_shares"]
            .as_array()
            .unwrap()
            .iter()
            .find(|offer| offer["key_exchange"] == KEY_EXCHANGE)
            .expect("client offers X25519MLKEM768");
        let client_share = BASE64.decode(offer["key_share"].as_str().unwrap()).unwrap();
        assert_eq!(
            client_share.len(),
            ML_KEM_PUBLIC_KEY_BYTES + X25519_PUBLIC_KEY_BYTES
        );
        let (ml_kem_public_key, client_x25519_bytes) =
            client_share.split_at(ML_KEM_PUBLIC_KEY_BYTES);
        let client_x25519_bytes: [u8; X25519_PUBLIC_KEY_BYTES] =
            client_x25519_bytes.try_into().unwrap();
        let client_x25519_key = maple_sdk::crypto::PublicKey::from(client_x25519_bytes);
        let x25519_shared =
            maple_sdk::crypto::derive_shared_secret(&state.key_pair.secret, &client_x25519_key);
        assert!(x25519_shared.was_contributory());
        let encapsulation_key =
            kem::EncapsulationKey::new(&kem::ML_KEM_768, ml_kem_public_key).unwrap();
        let (ciphertext, ml_kem_shared) = encapsulation_key.encapsulate().unwrap();

        let server_share = [ciphertext.as_ref(), state.key_pair.public.as_bytes()].concat();
        let server_hello = serde_json::to_vec(&serde_json::json!({
            "key_exchange": KEY_EXCHANGE,
            "key_share": BASE64.encode(server_share),
        }))
        .unwrap();
        let body_len = u32::try_from(body.len()).unwrap().to_be_bytes();
        let server_hello_len = u32::try_from(server_hello.len()).unwrap().to_be_bytes();
        let transcript = Sha256::digest(fixture_context(
            b"opensecret/transport-v3/session/v1",
            &[&body_len, &body, &server_hello_len, &server_hello],
        ));
        let user_data = fixture_context(
            b"opensecret/transport-v3/session/v1/transcript",
            &[&transcript],
        );
        let shared_secret = [ml_kem_shared.as_ref(), x25519_shared.as_bytes()].concat();
        let secrets = derive_fixture_session(&challenge, &shared_secret, &transcript);
        let session_id = fixture_session_id(&secrets);
        *state.secrets.lock().unwrap() = Some(secrets);
        Json(serde_json::json!({
            "version": VERSION,
            "server_hello": BASE64.encode(server_hello),
            "session_id": session_id,
            "expires_in_seconds": SESSION_LIFETIME_SECONDS,
            "attestation_document": mock_attestation_document(&challenge, user_data),
        }))
    }

    async fn scripted_request_handler(
        State(state): State<ScriptedV2State>,
        body: Bytes,
    ) -> Response {
        let secrets = state.secrets.lock().unwrap().clone().unwrap();
        let request_id: [u8; 16] = body[..16].try_into().unwrap();
        let key = fixture_record_key(
            &secrets.request_key,
            b"opensecret/transport-v2/request-subkey/v1",
            &secrets.session_id,
            &request_id,
        );
        let aad = fixture_context(
            b"opensecret/transport-v2/request-record/v1",
            &[&secrets.session_id, &request_id],
        );
        let plaintext = ChaCha20Poly1305::new((&key).into())
            .decrypt(
                (&[0; 12]).into(),
                Payload {
                    msg: &body[16..],
                    aad: &aad,
                },
            )
            .unwrap();
        let metadata_length = u32::from_be_bytes(plaintext[..4].try_into().unwrap()) as usize;
        let metadata: serde_json::Value =
            serde_json::from_slice(&plaintext[4..4 + metadata_length]).unwrap();
        let target = metadata["target"].as_str().unwrap();
        let (status, response_body) = (state.responder)(target);
        fixture_status_json_response(&secrets, &request_id, status, response_body)
    }

    fn timing_jwt(exp: i64) -> String {
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let header = URL_SAFE_NO_PAD.encode(b"{}");
        let payload = URL_SAFE_NO_PAD.encode(format!(r#"{{"exp":{exp}}}"#));
        format!("{header}.{payload}.sig")
    }

    async fn scripted_session(
        access_token: String,
        refresh_token: Option<String>,
        responder: MockRouteResponder,
    ) -> (
        Arc<MapleApiSession>,
        Arc<RecordingEventSink>,
        tokio::task::JoinHandle<()>,
    ) {
        let state = ScriptedV2State {
            key_pair: Arc::new(maple_sdk::crypto::generate_key_pair()),
            secrets: Arc::new(StdMutex::new(None)),
            responder,
        };
        let app = Router::new()
            .route("/v3/session", post(scripted_session_handler))
            .route("/v2/request", post(scripted_request_handler))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api_url = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = Arc::new(OpenSecretClient::new(api_url.clone()).unwrap());
        client.set_tokens(access_token, refresh_token).unwrap();
        client.perform_attestation_handshake().await.unwrap();
        let sink = Arc::new(RecordingEventSink::default());
        let session = Arc::new(
            MapleApiSession::new(
                sink.clone(),
                "user-a".to_string(),
                account_scope("user-a").unwrap(),
                "native-test-instance".to_string(),
                api_url,
                client,
            )
            .unwrap(),
        );
        (session, sink, server)
    }

    #[tokio::test]
    async fn preflight_refresh_401_preserves_unauthorized_instead_of_missing_token() {
        let responder: MockRouteResponder = Arc::new(|target| match target {
            "/refresh" => (401, serde_json::json!({"error": "revoked"})),
            other => panic!("unexpected target after 401 refresh: {other}"),
        });

        // Each call starts with an expired access token so the SDK runs a
        // preflight `/refresh`, receives 401, and clears its local tokens.
        // `record_refresh` must not mask `Unauthorized` with "access token is missing".
        let (session, _sink, server) =
            scripted_session(timing_jwt(0), Some("r0".into()), Arc::clone(&responder)).await;
        assert_eq!(
            session.list_sessions().await.unwrap_err(),
            MapleAccountError::Unauthorized
        );
        server.abort();

        let (session, _sink, server) =
            scripted_session(timing_jwt(0), Some("r0".into()), Arc::clone(&responder)).await;
        assert_eq!(
            session
                .revoke_session(uuid::Uuid::new_v4())
                .await
                .unwrap_err(),
            MapleAccountError::Unauthorized
        );
        server.abort();

        let (session, _sink, server) =
            scripted_session(timing_jwt(0), Some("r0".into()), Arc::clone(&responder)).await;
        assert_eq!(
            session.revoke_other_sessions(false).await.unwrap_err(),
            MapleAccountError::Unauthorized
        );
        server.abort();

        let (session, _sink, server) =
            scripted_session(timing_jwt(0), Some("r0".into()), responder).await;
        assert_eq!(
            session.delete_api_key("my-key").await.unwrap_err(),
            MapleAccountError::Unauthorized
        );
        server.abort();
    }

    #[tokio::test]
    async fn endpoint_401_on_sessions_preserves_unauthorized_even_when_tokens_clear() {
        let responder: MockRouteResponder = Arc::new(|target| match target {
            "/v1/sessions" | "/refresh" => (401, serde_json::json!({"error": "revoked"})),
            t if t.starts_with("/v1/sessions/") && t.ends_with("/revoke") => {
                (401, serde_json::json!({"error": "revoked"}))
            }
            other => panic!("unexpected target: {other}"),
        });

        let (session, _sink, server) = scripted_session(
            timing_jwt(4_102_444_800),
            Some("r0".into()),
            Arc::clone(&responder),
        )
        .await;
        assert_eq!(
            session.list_sessions().await.unwrap_err(),
            MapleAccountError::Unauthorized
        );
        server.abort();

        let (session, _sink, server) =
            scripted_session(timing_jwt(4_102_444_800), Some("r0".into()), responder).await;
        assert_eq!(
            session
                .revoke_session(uuid::Uuid::new_v4())
                .await
                .unwrap_err(),
            MapleAccountError::Unauthorized
        );
        server.abort();
    }

    #[tokio::test]
    async fn preflight_refresh_before_transient_503_still_reconciles_rotated_tokens() {
        let responder: MockRouteResponder = Arc::new(|target| match target {
            "/refresh" => (
                200,
                serde_json::json!({
                    "access_token": "fresh_access",
                    "refresh_token": "fresh_refresh",
                }),
            ),
            "/v1/sessions" => (503, serde_json::json!({"error": "temporarily unavailable"})),
            other => panic!("unexpected target: {other}"),
        });

        let (session, sink, server) =
            scripted_session(timing_jwt(0), Some("r0".into()), responder).await;
        assert_eq!(
            session.list_sessions().await.unwrap_err(),
            MapleAccountError::Status(503)
        );
        assert_eq!(
            sink.tokens.lock().unwrap().as_slice(),
            &[(
                "fresh_access".to_string(),
                Some("fresh_refresh".to_string())
            )]
        );
        server.abort();
    }

    struct RotatingFailureValidator {
        error: String,
        entered: Option<Arc<Notify>>,
        release: Option<Arc<Notify>>,
    }

    impl MapleApiCredentialValidator for RotatingFailureValidator {
        fn validate<'a>(
            &'a self,
            client: &'a OpenSecretClient,
            expected_user_id: &'a str,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>>
        {
            Box::pin(async move {
                client
                    .set_tokens(
                        format!("{expected_user_id}|access-r1"),
                        Some(format!("{expected_user_id}|refresh-r1")),
                    )
                    .map_err(map_sdk_error)?;
                if let Some(entered) = &self.entered {
                    entered.notify_one();
                }
                if let Some(release) = &self.release {
                    release.notified().await;
                }
                Err(self.error.clone())
            })
        }
    }

    #[tokio::test]
    async fn set_auth_detailed_captures_rotated_tokens_on_transient_error_unless_cleared() {
        // Transient 503 after refresh R0 -> R1 returns rotated tokens.
        let transient_state = MapleApiAuthState::with_validator(
            Arc::new(RotatingFailureValidator {
                error: map_sdk_error(maple_sdk::Error::Api {
                    status: 503,
                    message: "unavailable".into(),
                }),
                entered: None,
                release: None,
            }),
            test_release_verifier(),
        );
        let err = transient_state
            .set_auth_detailed(
                Arc::new(RecordingEventSink::default()),
                auth_request("user-a", "access-r0"),
            )
            .await
            .unwrap_err();
        assert!(!is_auth_rejection(&err.message));
        let rotated = err
            .rotated_tokens
            .expect("transient error must return rotated tokens");
        assert_eq!(rotated.access_token, "user-a|access-r1");
        assert_eq!(rotated.refresh_token.as_deref(), Some("user-a|refresh-r1"));

        // Auth rejection must NOT return rotated tokens.
        let rejected_state = MapleApiAuthState::with_validator(
            Arc::new(RotatingFailureValidator {
                error: AUTH_REJECTED_MESSAGE.to_string(),
                entered: None,
                release: None,
            }),
            test_release_verifier(),
        );
        let err = rejected_state
            .set_auth_detailed(
                Arc::new(RecordingEventSink::default()),
                auth_request("user-a", "access-r0"),
            )
            .await
            .unwrap_err();
        assert!(is_auth_rejection(&err.message));
        assert!(err.rotated_tokens.is_none());

        // Concurrent clear_auth (clear_epoch bump) suppresses rotated tokens.
        let entered = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let cleared_state = Arc::new(MapleApiAuthState::with_validator(
            Arc::new(RotatingFailureValidator {
                error: map_sdk_error(maple_sdk::Error::Api {
                    status: 503,
                    message: "unavailable".into(),
                }),
                entered: Some(Arc::clone(&entered)),
                release: Some(Arc::clone(&release)),
            }),
            test_release_verifier(),
        ));
        let setter_state = Arc::clone(&cleared_state);
        let setter = tokio::spawn(async move {
            setter_state
                .set_auth_detailed(
                    Arc::new(RecordingEventSink::default()),
                    auth_request("user-a", "access-r0"),
                )
                .await
        });
        entered.notified().await;
        cleared_state.clear_auth("user-a").await.unwrap();
        release.notify_one();
        let err = setter.await.unwrap().unwrap_err();
        assert!(
            err.rotated_tokens.is_none(),
            "concurrent clear_auth must prevent returning rotated tokens"
        );
    }
}
