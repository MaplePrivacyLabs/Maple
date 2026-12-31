use crate::error::{Error, Result};
use crate::managed_host::ManagedHostPoPSigner;
use crate::types::TokenPair;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{de::DeserializeOwned, Deserialize};
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::thread::ThreadId;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Callback invoked whenever a new [`TokenPair`] is committed to
/// [`SessionManager`] (including silent proactive refreshes).
///
/// Callbacks are delivered sequentially in exact credential-commit order and
/// always run after internal credential and refresh locks are released, so
/// callers may safely inspect or mutate the client without deadlocking.
/// Never log raw token values from this callback.
pub type TokensUpdatedCallback = Arc<dyn Fn(TokenPair) + Send + Sync>;

/// Deferred token-update notification enqueued while holding `credentials`
/// write lock and delivered sequentially in commit order after all locks are
/// dropped.
struct PendingTokenNotification {
    callback: TokensUpdatedCallback,
    tokens: TokenPair,
}

impl PendingTokenNotification {
    fn notify(self) {
        (self.callback)(self.tokens);
    }
}

struct DeliveryGuard<'a> {
    state: &'a (Mutex<Option<ThreadId>>, Condvar),
}

impl Drop for DeliveryGuard<'_> {
    fn drop(&mut self) {
        let mut active = self.state.0.lock().unwrap_or_else(|e| e.into_inner());
        *active = None;
        self.state.1.notify_all();
    }
}

#[derive(Clone)]
pub(crate) struct CredentialSnapshot {
    pub(crate) tokens: Option<TokenPair>,
    pub(crate) api_key: Option<String>,
    pub(crate) managed_host_signer: Option<Arc<dyn ManagedHostPoPSigner>>,
    pub(crate) generation: u64,
    pub(crate) token_generation: u64,
    pub(crate) authority_epoch: u64,
    pub(crate) api_key_generation: u64,
}

impl fmt::Debug for CredentialSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialSnapshot")
            .field("has_tokens", &self.tokens.is_some())
            .field("has_api_key", &self.api_key.is_some())
            .field(
                "managed_host_public_key",
                &self
                    .managed_host_signer
                    .as_ref()
                    .map(|signer| signer.host_public_key_hex()),
            )
            .field("generation", &self.generation)
            .field("token_generation", &self.token_generation)
            .field("api_key_generation", &self.api_key_generation)
            .finish()
    }
}

/// A caller-selected credential that must still be the exact credential held
/// by this manager when a Transport V2 request is admitted.
///
/// Values are borrowed so this type never creates another long-lived secret
/// copy. The comparison is made while holding the credential read lock, and
/// the admission closure runs under that same lock.
pub(crate) enum CredentialFence<'a> {
    Version(CredentialVersion),
    Registration(CredentialVersion),
    Generation {
        generation: u64,
    },
    AccessToken {
        generation: u64,
        value: &'a str,
    },
    ApiKey {
        generation: u64,
        value: &'a str,
    },
    RefreshToken {
        generation: u64,
        value: &'a str,
    },
    ManagedHostRefreshToken {
        generation: u64,
        value: &'a str,
        host_public_key: &'a str,
    },
}

// These claims identify local token ownership. Only the server authenticates
// the JWT and decides whether a request is authorized.
pub(crate) fn access_token_claims<T: DeserializeOwned>(token: &str) -> Option<T> {
    let mut segments = token.split('.');
    let [Some(_), Some(payload), Some(_), None] = [
        segments.next(),
        segments.next(),
        segments.next(),
        segments.next(),
    ] else {
        return None;
    };
    let decoded = Zeroizing::new(URL_SAFE_NO_PAD.decode(payload).ok()?);
    serde_json::from_slice(&decoded).ok()
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
struct SessionIdentity {
    #[serde(rename = "sub")]
    principal_id: Uuid,
    #[serde(rename = "sid")]
    session_id: Option<Uuid>,
}

fn token_identity(pair: &TokenPair) -> Option<SessionIdentity> {
    access_token_claims(&pair.access_token)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialOwner {
    SignedOut,
    Session(SessionIdentity),
    Unidentified,
}

impl CredentialOwner {
    fn from_tokens(tokens: Option<&TokenPair>) -> Self {
        match tokens {
            None => Self::SignedOut,
            Some(pair) => token_identity(pair).map_or(Self::Unidentified, Self::Session),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CredentialVersion {
    pub(crate) token_generation: u64,
    pub(crate) authority_epoch: u64,
    owner: CredentialOwner,
}

impl CredentialSnapshot {
    pub(crate) fn version(&self) -> CredentialVersion {
        CredentialVersion {
            token_generation: self.token_generation,
            authority_epoch: self.authority_epoch,
            owner: CredentialOwner::from_tokens(self.tokens.as_ref()),
        }
    }
}

impl CredentialVersion {
    fn is_current(self, credentials: &CredentialState) -> bool {
        self.token_generation == credentials.token_generation
            && self.authority_epoch == credentials.authority_epoch
    }

    pub(crate) fn same_authority(self, other: Self) -> bool {
        self.authority_epoch == other.authority_epoch && self.owner == other.owner
    }

    fn can_replace(self, current: &CredentialState, target: Uuid) -> bool {
        if current.authority_epoch != self.authority_epoch {
            return false;
        }
        let expected = match self.owner {
            CredentialOwner::SignedOut => {
                return current.tokens.is_none() && current.last_auto_cleared_session_id.is_none()
            }
            CredentialOwner::Session(identity) => identity,
            CredentialOwner::Unidentified => return false,
        };
        if expected.principal_id != target {
            return false;
        }
        if let Some(pair) = &current.tokens {
            // An older token without a durable session ID cannot prove
            // continuity across a refresh.
            return token_identity(pair) == Some(expected)
                && (expected.session_id.is_some()
                    || self.token_generation == current.token_generation);
        }
        expected.session_id.is_some() && current.last_auto_cleared_session_id == expected.session_id
    }
}

pub(crate) enum UserTokenCondition {
    Generation(u64),
    Login(CredentialVersion),
    Replacement {
        expected: CredentialVersion,
        user_id: Option<Uuid>,
    },
}

#[derive(Default)]
struct CredentialState {
    tokens: Option<TokenPair>,
    api_key: Option<String>,
    managed_host_signer: Option<Arc<dyn ManagedHostPoPSigner>>,
    on_tokens_updated: Option<TokensUpdatedCallback>,
    generation: u64,
    token_generation: u64,
    authority_epoch: u64,
    last_auto_cleared_session_id: Option<Uuid>,
    api_key_generation: u64,
}

impl CredentialState {
    // An account change or explicit sign-out permanently retires outstanding
    // replacements, even if the same account signs back in.
    fn advance_authority(&mut self) {
        self.authority_epoch = self.authority_epoch.wrapping_add(1);
        self.last_auto_cleared_session_id = None;
    }

    fn remove_session(&mut self) {
        self.tokens = None;
        self.managed_host_signer = None;
        self.generation = self.generation.wrapping_add(1);
        self.token_generation = self.token_generation.wrapping_add(1);
    }
}

impl fmt::Debug for CredentialState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CredentialState")
            .field("has_tokens", &self.tokens.is_some())
            .field("has_api_key", &self.api_key.is_some())
            .field(
                "managed_host_public_key",
                &self
                    .managed_host_signer
                    .as_ref()
                    .map(|signer| signer.host_public_key_hex()),
            )
            .field("has_on_tokens_updated", &self.on_tokens_updated.is_some())
            .field("generation", &self.generation)
            .field("token_generation", &self.token_generation)
            .field("api_key_generation", &self.api_key_generation)
            .finish()
    }
}

pub struct SessionManager {
    credentials: Arc<RwLock<CredentialState>>,
    pending_notifications: Arc<Mutex<VecDeque<PendingTokenNotification>>>,
    callback_delivery: Arc<(Mutex<Option<ThreadId>>, Condvar)>,
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            credentials: Arc::new(RwLock::new(CredentialState::default())),
            pending_notifications: Arc::new(Mutex::new(VecDeque::new())),
            callback_delivery: Arc::new((Mutex::new(None), Condvar::new())),
        }
    }

    pub fn new_with_api_key(api_key: String) -> Self {
        Self {
            credentials: Arc::new(RwLock::new(CredentialState {
                api_key: Some(api_key),
                generation: 1,
                api_key_generation: 1,
                ..CredentialState::default()
            })),
            pending_notifications: Arc::new(Mutex::new(VecDeque::new())),
            callback_delivery: Arc::new((Mutex::new(None), Condvar::new())),
        }
    }

    /// Enqueue a token-update notification in exact credential-commit order.
    ///
    /// Must only be called while holding `self.credentials.write()`. Never
    /// acquires `callback_delivery` and never invokes user code.
    fn enqueue_token_notification_locked(
        &self,
        credentials: &CredentialState,
        tokens: &TokenPair,
    ) -> bool {
        let Some(callback) = credentials.on_tokens_updated.as_ref() else {
            return false;
        };
        let mut queue = self
            .pending_notifications
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        queue.push_back(PendingTokenNotification {
            callback: Arc::clone(callback),
            tokens: tokens.clone(),
        });
        true
    }

    /// Drain all queued token-update notifications sequentially in exact
    /// commit order outside `credentials` and any caller locks (such as
    /// `refresh_lock` or `transport_session`).
    ///
    /// Re-entrant calls from inside a callback on the same thread return
    /// immediately; the active outer drain loop delivers newly queued items
    /// before releasing delivery ownership.
    pub(crate) fn drain_token_notifications(&self) {
        let current_thread = std::thread::current().id();
        {
            let (lock, cvar) = &*self.callback_delivery;
            let mut active = lock.lock().unwrap_or_else(|e| e.into_inner());
            if *active == Some(current_thread) {
                return;
            }
            while active.is_some() {
                active = cvar.wait(active).unwrap_or_else(|e| e.into_inner());
            }
            *active = Some(current_thread);
        }
        let _delivery_guard = DeliveryGuard {
            state: &self.callback_delivery,
        };

        loop {
            let next = {
                let mut queue = self
                    .pending_notifications
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                queue.pop_front()
            };
            let Some(notification) = next else {
                break;
            };
            notification.notify();
        }
    }

    pub fn set_api_key(&self, api_key: String) -> Result<()> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;

        credentials.api_key = Some(api_key);
        credentials.generation = credentials.generation.wrapping_add(1);
        credentials.api_key_generation = credentials.api_key_generation.wrapping_add(1);
        Ok(())
    }

    pub fn get_api_key(&self) -> Result<Option<String>> {
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;

        Ok(credentials.api_key.clone())
    }

    pub fn clear_api_key(&self) -> Result<()> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;

        credentials.api_key = None;
        credentials.generation = credentials.generation.wrapping_add(1);
        credentials.api_key_generation = credentials.api_key_generation.wrapping_add(1);
        Ok(())
    }

    /// Register a callback invoked whenever a new [`TokenPair`] is committed.
    ///
    /// Replaces any previously registered callback. The callback runs outside
    /// internal credential locks so callers may inspect the client safely.
    pub fn set_on_tokens_updated(&self, callback: TokensUpdatedCallback) -> Result<()> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;
        credentials.on_tokens_updated = Some(callback);
        Ok(())
    }

    /// Remove any previously registered token-update callback.
    pub fn clear_on_tokens_updated(&self) -> Result<()> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;
        credentials.on_tokens_updated = None;
        Ok(())
    }

    pub fn set_tokens(&self, access_token: String, refresh_token: Option<String>) -> Result<()> {
        let enqueued = {
            let mut credentials = self.credentials.write().map_err(|e| {
                Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
            })?;

            let tokens = TokenPair {
                access_token,
                refresh_token,
            };
            let enqueued = self.enqueue_token_notification_locked(&credentials, &tokens);
            credentials.advance_authority();
            credentials.tokens = Some(tokens);
            credentials.managed_host_signer = None;
            credentials.generation = credentials.generation.wrapping_add(1);
            credentials.token_generation = credentials.token_generation.wrapping_add(1);
            enqueued
        };

        if enqueued {
            self.drain_token_notifications();
        }
        Ok(())
    }

    pub fn set_managed_host_tokens(
        &self,
        access_token: String,
        refresh_token: Option<String>,
        signer: Arc<dyn ManagedHostPoPSigner>,
    ) -> Result<()> {
        let enqueued = {
            let mut credentials = self.credentials.write().map_err(|e| {
                Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
            })?;

            let tokens = TokenPair {
                access_token,
                refresh_token,
            };
            let enqueued = self.enqueue_token_notification_locked(&credentials, &tokens);
            credentials.advance_authority();
            credentials.tokens = Some(tokens);
            credentials.managed_host_signer = Some(signer);
            credentials.generation = credentials.generation.wrapping_add(1);
            credentials.token_generation = credentials.token_generation.wrapping_add(1);
            enqueued
        };

        if enqueued {
            self.drain_token_notifications();
        }
        Ok(())
    }

    pub fn is_managed_host_session(&self) -> Result<bool> {
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;
        Ok(credentials.managed_host_signer.is_some() && credentials.tokens.is_some())
    }

    pub fn managed_host_public_key(&self) -> Result<Option<String>> {
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;
        Ok(credentials
            .managed_host_signer
            .as_ref()
            .map(|signer| signer.host_public_key_hex()))
    }

    #[cfg(test)]
    pub(crate) fn set_tokens_if_generation(
        &self,
        expected_token_generation: u64,
        access_token: String,
        refresh_token: Option<String>,
    ) -> Result<bool> {
        let installed = self.set_tokens_if_generation_deferred(
            expected_token_generation,
            access_token,
            refresh_token,
        )?;
        if installed {
            self.drain_token_notifications();
        }
        Ok(installed)
    }

    /// Install refreshed tokens only if `token_generation` still matches,
    /// preserving any active managed-host signer and enqueuing any
    /// `on_tokens_updated` notification without draining yet.
    ///
    /// Callers holding outer locks (such as `refresh_lock`) must call
    /// [`Self::drain_token_notifications`] after dropping those locks.
    pub(crate) fn set_tokens_if_generation_deferred(
        &self,
        expected_token_generation: u64,
        access_token: String,
        refresh_token: Option<String>,
    ) -> Result<bool> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;

        if credentials.token_generation != expected_token_generation {
            return Ok(false);
        }

        let tokens = TokenPair {
            access_token,
            refresh_token,
        };
        self.enqueue_token_notification_locked(&credentials, &tokens);
        credentials.tokens = Some(tokens);
        credentials.generation = credentials.generation.wrapping_add(1);
        credentials.token_generation = credentials.token_generation.wrapping_add(1);
        Ok(true)
    }

    /// Install ordinary-user tokens only if `token_generation` still matches,
    /// clearing any stale managed-host signer and draining token notifications
    /// outside internal locks.
    pub(crate) fn set_user_tokens_if_generation(
        &self,
        expected_token_generation: u64,
        access_token: String,
        refresh_token: Option<String>,
    ) -> Result<bool> {
        let installed = self.set_user_tokens_if_current_deferred(
            UserTokenCondition::Generation(expected_token_generation),
            access_token,
            refresh_token,
        )?;
        if installed {
            self.drain_token_notifications();
        }
        Ok(installed)
    }

    pub(crate) fn begin_login(&self) -> Result<CredentialVersion> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;
        credentials.advance_authority();
        Ok(CredentialVersion {
            token_generation: credentials.token_generation,
            authority_epoch: credentials.authority_epoch,
            owner: CredentialOwner::from_tokens(credentials.tokens.as_ref()),
        })
    }

    /// Commit the pair and enqueue its notification under one write guard.
    /// Callers drain notifications after releasing any outer transport lock.
    pub(crate) fn set_user_tokens_if_current_deferred(
        &self,
        condition: UserTokenCondition,
        access_token: String,
        refresh_token: Option<String>,
    ) -> Result<bool> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;
        let current = match condition {
            UserTokenCondition::Generation(generation) => {
                credentials.token_generation == generation
            }
            UserTokenCondition::Login(version) => version.is_current(&credentials),
            UserTokenCondition::Replacement { expected, user_id } => {
                let target =
                    access_token_claims::<SessionIdentity>(&access_token).ok_or_else(|| {
                        Error::InvalidResponse("Missing replacement token identity".into())
                    })?;
                if target.principal_id.is_nil()
                    || user_id.is_some_and(|id| id != target.principal_id)
                {
                    return Err(Error::InvalidResponse(
                        "Replacement account mismatch".into(),
                    ));
                }
                expected.can_replace(&credentials, target.principal_id)
            }
        };
        if !current {
            return Ok(false);
        }

        let tokens = TokenPair {
            access_token,
            refresh_token,
        };
        self.enqueue_token_notification_locked(&credentials, &tokens);
        if matches!(condition, UserTokenCondition::Replacement { .. }) {
            credentials.last_auto_cleared_session_id = None;
        } else {
            credentials.advance_authority();
        }
        credentials.tokens = Some(tokens);
        credentials.managed_host_signer = None;
        credentials.generation = credentials.generation.wrapping_add(1);
        credentials.token_generation = credentials.token_generation.wrapping_add(1);
        Ok(true)
    }

    pub(crate) fn clear_rejected_refresh_if_generation(
        &self,
        expected_token_generation: u64,
    ) -> Result<bool> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;
        if credentials.token_generation != expected_token_generation {
            return Ok(false);
        }

        // A replacement for this exact session may still be in flight.
        credentials.last_auto_cleared_session_id = credentials
            .tokens
            .as_ref()
            .and_then(token_identity)
            .and_then(|identity| identity.session_id);
        credentials.remove_session();
        Ok(true)
    }

    pub(crate) fn clear_tokens_if_generation(
        &self,
        expected_token_generation: u64,
    ) -> Result<bool> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;

        if credentials.token_generation != expected_token_generation {
            return Ok(false);
        }

        credentials.advance_authority();
        credentials.remove_session();
        Ok(true)
    }

    pub(crate) fn get_credential_snapshot(&self) -> Result<CredentialSnapshot> {
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;

        Ok(CredentialSnapshot {
            tokens: credentials.tokens.clone(),
            api_key: credentials.api_key.clone(),
            managed_host_signer: credentials.managed_host_signer.clone(),
            generation: credentials.generation,
            token_generation: credentials.token_generation,
            authority_epoch: credentials.authority_epoch,
            api_key_generation: credentials.api_key_generation,
        })
    }

    pub(crate) fn credential_generation(&self) -> Result<u64> {
        self.credentials
            .read()
            .map(|credentials| credentials.generation)
            .map_err(|_| Error::Authentication("Credential state is unavailable".to_string()))
    }

    pub(crate) fn anonymous_generation(&self) -> Result<u64> {
        self.anonymous_generation_with_error("Native OAuth handoff requires an anonymous client")
    }

    pub(crate) fn anonymous_generation_with_error(&self, message: &str) -> Result<u64> {
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;
        if credentials.tokens.is_some()
            || credentials.api_key.is_some()
            || credentials.managed_host_signer.is_some()
        {
            return Err(Error::Authentication(message.to_string()));
        }
        Ok(credentials.generation)
    }

    /// Linearize one request admission against synchronous credential changes.
    ///
    /// The closure must be synchronous and must not call back into this
    /// manager. Transport V2 uses it only to allocate a one-time request ID and
    /// seal the request. Once the closure returns successfully, the request is
    /// considered admitted: a later credential change does not cancel work
    /// already sealed for transmission.
    pub(crate) fn admit_if_credential_is_current<T>(
        &self,
        fence: Option<CredentialFence<'_>>,
        admit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let Some(fence) = fence else {
            return admit();
        };
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;
        let is_current = match fence {
            CredentialFence::Version(version) => version.is_current(&credentials),
            CredentialFence::Registration(started) => {
                started.authority_epoch == credentials.authority_epoch
                    && started.owner == CredentialOwner::from_tokens(credentials.tokens.as_ref())
            }
            CredentialFence::Generation { generation } => credentials.generation == generation,
            CredentialFence::AccessToken { generation, value } => {
                credentials.token_generation == generation
                    && credentials
                        .tokens
                        .as_ref()
                        .is_some_and(|tokens| tokens.access_token == value)
            }
            CredentialFence::ApiKey { generation, value } => {
                credentials.api_key_generation == generation
                    && credentials.api_key.as_deref() == Some(value)
            }
            CredentialFence::RefreshToken { generation, value } => {
                credentials.token_generation == generation
                    && credentials
                        .tokens
                        .as_ref()
                        .and_then(|tokens| tokens.refresh_token.as_deref())
                        == Some(value)
            }
            CredentialFence::ManagedHostRefreshToken {
                generation,
                value,
                host_public_key,
            } => {
                credentials.token_generation == generation
                    && credentials
                        .tokens
                        .as_ref()
                        .and_then(|tokens| tokens.refresh_token.as_deref())
                        == Some(value)
                    && credentials
                        .managed_host_signer
                        .as_ref()
                        .is_some_and(|signer| signer.host_public_key_hex() == host_public_key)
            }
        };
        if !is_current {
            return Err(Error::Authentication(
                "Credential changed before Transport V2 request admission".to_string(),
            ));
        }
        admit()
    }

    /// Linearize an anonymous-only operation against every credential change.
    ///
    /// Native OAuth handoff prepares a request identifier before the hosted
    /// browser flow begins. The exact same anonymous authority must still be
    /// current when that identifier is later sealed for redemption.
    pub(crate) fn admit_if_anonymous_generation_is_current<T>(
        &self,
        expected_generation: u64,
        admit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        self.admit_if_anonymous_generation_is_current_with_error(
            expected_generation,
            "Authentication changed during native OAuth handoff",
            admit,
        )
    }

    pub(crate) fn admit_if_anonymous_generation_is_current_with_error<T>(
        &self,
        expected_generation: u64,
        message: &str,
        admit: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;
        if credentials.generation != expected_generation
            || credentials.tokens.is_some()
            || credentials.api_key.is_some()
            || credentials.managed_host_signer.is_some()
        {
            return Err(Error::Authentication(message.to_string()));
        }
        admit()
    }

    #[cfg(test)]
    pub(crate) fn set_tokens_if_anonymous_generation(
        &self,
        expected_generation: u64,
        access_token: String,
        refresh_token: String,
    ) -> Result<bool> {
        let installed = self.set_tokens_if_anonymous_generation_deferred(
            expected_generation,
            access_token,
            refresh_token,
        )?;
        if installed {
            self.drain_token_notifications();
        }
        Ok(installed)
    }

    pub(crate) fn set_tokens_if_anonymous_generation_deferred(
        &self,
        expected_generation: u64,
        access_token: String,
        refresh_token: String,
    ) -> Result<bool> {
        let mut access_token = Zeroizing::new(access_token);
        let mut refresh_token = Zeroizing::new(refresh_token);
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;
        if credentials.generation != expected_generation
            || credentials.tokens.is_some()
            || credentials.api_key.is_some()
            || credentials.managed_host_signer.is_some()
        {
            return Ok(false);
        }
        let tokens = TokenPair {
            access_token: std::mem::take(&mut *access_token),
            refresh_token: Some(std::mem::take(&mut *refresh_token)),
        };
        self.enqueue_token_notification_locked(&credentials, &tokens);
        credentials.advance_authority();
        credentials.tokens = Some(tokens);
        credentials.managed_host_signer = None;
        credentials.generation = credentials.generation.wrapping_add(1);
        credentials.token_generation = credentials.token_generation.wrapping_add(1);
        Ok(true)
    }

    #[cfg(test)]
    pub(crate) fn set_managed_host_tokens_if_anonymous_generation(
        &self,
        expected_generation: u64,
        access_token: String,
        refresh_token: String,
        signer: Arc<dyn ManagedHostPoPSigner>,
    ) -> Result<bool> {
        let installed = self.set_managed_host_tokens_if_anonymous_generation_deferred(
            expected_generation,
            access_token,
            refresh_token,
            signer,
        )?;
        if installed {
            self.drain_token_notifications();
        }
        Ok(installed)
    }

    pub(crate) fn set_managed_host_tokens_if_anonymous_generation_deferred(
        &self,
        expected_generation: u64,
        access_token: String,
        refresh_token: String,
        signer: Arc<dyn ManagedHostPoPSigner>,
    ) -> Result<bool> {
        let mut access_token = Zeroizing::new(access_token);
        let mut refresh_token = Zeroizing::new(refresh_token);
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;
        if credentials.generation != expected_generation
            || credentials.tokens.is_some()
            || credentials.api_key.is_some()
            || credentials.managed_host_signer.is_some()
        {
            return Ok(false);
        }
        let tokens = TokenPair {
            access_token: std::mem::take(&mut *access_token),
            refresh_token: Some(std::mem::take(&mut *refresh_token)),
        };
        self.enqueue_token_notification_locked(&credentials, &tokens);
        credentials.advance_authority();
        credentials.tokens = Some(tokens);
        credentials.managed_host_signer = Some(signer);
        credentials.generation = credentials.generation.wrapping_add(1);
        credentials.token_generation = credentials.token_generation.wrapping_add(1);
        Ok(true)
    }

    pub fn get_tokens(&self) -> Result<Option<TokenPair>> {
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;

        Ok(credentials.tokens.clone())
    }

    pub fn get_access_token(&self) -> Result<Option<String>> {
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;

        Ok(credentials
            .tokens
            .as_ref()
            .map(|tokens| tokens.access_token.clone()))
    }

    pub fn get_refresh_token(&self) -> Result<Option<String>> {
        let credentials = self.credentials.read().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials read lock: {}", e))
        })?;

        Ok(credentials
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.refresh_token.clone()))
    }

    pub fn update_access_token(&self, access_token: String) -> Result<()> {
        let enqueued = {
            let mut credentials = self.credentials.write().map_err(|e| {
                Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
            })?;

            let updated_tokens = if let Some(tokens) = credentials.tokens.as_mut() {
                tokens.access_token = access_token;
                tokens.clone()
            } else {
                return Err(Error::Authentication("No tokens to update".to_string()));
            };

            let enqueued = self.enqueue_token_notification_locked(&credentials, &updated_tokens);
            credentials.generation = credentials.generation.wrapping_add(1);
            credentials.token_generation = credentials.token_generation.wrapping_add(1);
            enqueued
        };

        if enqueued {
            self.drain_token_notifications();
        }
        Ok(())
    }

    pub fn clear_tokens(&self) -> Result<()> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;

        credentials.advance_authority();
        credentials.remove_session();
        Ok(())
    }

    pub fn clear_all(&self) -> Result<()> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;
        credentials.advance_authority();
        credentials.remove_session();
        credentials.api_key = None;
        credentials.api_key_generation = credentials.api_key_generation.wrapping_add(1);
        Ok(())
    }

    pub(crate) fn clear_all_if_generation(&self, expected_generation: u64) -> Result<bool> {
        let mut credentials = self.credentials.write().map_err(|e| {
            Error::Authentication(format!("Failed to acquire credentials write lock: {}", e))
        })?;

        if credentials.generation != expected_generation {
            return Ok(false);
        }

        credentials.advance_authority();
        credentials.remove_session();
        credentials.api_key = None;
        credentials.api_key_generation = credentials.api_key_generation.wrapping_add(1);
        Ok(true)
    }
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_token_management() {
        let manager = SessionManager::new();

        // Initially empty
        assert!(manager.get_tokens().unwrap().is_none());

        // Set tokens
        manager
            .set_tokens("access".to_string(), Some("refresh".to_string()))
            .unwrap();

        // Retrieve tokens
        let tokens = manager.get_tokens().unwrap().unwrap();
        assert_eq!(tokens.access_token, "access");
        assert_eq!(tokens.refresh_token, Some("refresh".to_string()));

        // Update access token
        manager
            .update_access_token("new_access".to_string())
            .unwrap();
        assert_eq!(
            manager.get_access_token().unwrap(),
            Some("new_access".to_string())
        );

        // Clear tokens
        manager.clear_tokens().unwrap();
        assert!(manager.get_tokens().unwrap().is_none());
    }

    #[test]
    fn conditional_token_clear_never_removes_newer_credentials() {
        let manager = SessionManager::new();
        manager
            .set_tokens("old-access".to_string(), Some("old-refresh".to_string()))
            .unwrap();
        let old_generation = manager.get_credential_snapshot().unwrap().token_generation;

        manager
            .set_tokens("new-access".to_string(), Some("new-refresh".to_string()))
            .unwrap();

        assert!(!manager.clear_tokens_if_generation(old_generation).unwrap());
        assert_eq!(
            manager.get_access_token().unwrap().as_deref(),
            Some("new-access")
        );
        let current_generation = manager.get_credential_snapshot().unwrap().token_generation;
        assert!(manager
            .clear_tokens_if_generation(current_generation)
            .unwrap());
        assert!(manager.get_tokens().unwrap().is_none());
    }

    #[test]
    fn conditional_full_clear_never_removes_newer_credentials() {
        let manager = SessionManager::new_with_api_key("old-key".to_string());
        manager
            .set_tokens("old-access".to_string(), Some("old-refresh".to_string()))
            .unwrap();
        let old_generation = manager.get_credential_snapshot().unwrap().generation;

        manager.set_api_key("new-key".to_string()).unwrap();
        manager
            .set_tokens("new-access".to_string(), Some("new-refresh".to_string()))
            .unwrap();

        assert!(!manager.clear_all_if_generation(old_generation).unwrap());
        assert_eq!(
            manager.get_access_token().unwrap().as_deref(),
            Some("new-access")
        );
        assert_eq!(manager.get_api_key().unwrap().as_deref(), Some("new-key"));
    }

    #[test]
    fn native_handoff_tokens_install_only_into_the_same_anonymous_generation() {
        let manager = SessionManager::new();
        let anonymous_generation = manager.get_credential_snapshot().unwrap().generation;

        assert!(manager
            .set_tokens_if_anonymous_generation(
                anonymous_generation,
                "handoff-access".to_string(),
                "handoff-refresh".to_string(),
            )
            .unwrap());
        let tokens = manager.get_tokens().unwrap().unwrap();
        assert_eq!(tokens.access_token, "handoff-access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("handoff-refresh"));

        assert!(!manager
            .set_tokens_if_anonymous_generation(
                anonymous_generation,
                "stale-access".to_string(),
                "stale-refresh".to_string(),
            )
            .unwrap());
        assert_eq!(
            manager.get_access_token().unwrap().as_deref(),
            Some("handoff-access")
        );
    }

    #[test]
    fn native_handoff_tokens_do_not_replace_newer_api_key_state() {
        let manager = SessionManager::new();
        let anonymous_generation = manager.get_credential_snapshot().unwrap().generation;
        manager.set_api_key("new-api-key".to_string()).unwrap();

        assert!(!manager
            .set_tokens_if_anonymous_generation(
                anonymous_generation,
                "stale-access".to_string(),
                "stale-refresh".to_string(),
            )
            .unwrap());
        assert!(manager.get_tokens().unwrap().is_none());
        assert_eq!(
            manager.get_api_key().unwrap().as_deref(),
            Some("new-api-key")
        );
    }

    #[test]
    fn managed_host_session_transitions_preserve_and_clear_signer_correctly() {
        use crate::managed_host::Ed25519ManagedHostKey;

        let manager = SessionManager::new();
        let signer: Arc<dyn ManagedHostPoPSigner> =
            Arc::new(Ed25519ManagedHostKey::from_seed([0x42; 32]).unwrap());
        let expected_pubkey = signer.host_public_key_hex();

        assert!(!manager.is_managed_host_session().unwrap());
        assert_eq!(manager.managed_host_public_key().unwrap(), None);

        // Install via anonymous handoff generation fence.
        let anon_gen = manager.anonymous_generation().unwrap();
        assert!(manager
            .set_managed_host_tokens_if_anonymous_generation(
                anon_gen,
                "mh-access-1".to_string(),
                "mh-refresh-1".to_string(),
                Arc::clone(&signer),
            )
            .unwrap());
        assert!(manager.is_managed_host_session().unwrap());
        assert_eq!(
            manager.managed_host_public_key().unwrap().as_deref(),
            Some(expected_pubkey.as_str())
        );

        // Rotating tokens via set_tokens_if_generation keeps managed-host signer intact.
        let token_gen = manager.get_credential_snapshot().unwrap().token_generation;
        assert!(manager
            .set_tokens_if_generation(
                token_gen,
                "mh-access-2".to_string(),
                Some("mh-refresh-2".to_string()),
            )
            .unwrap());
        assert!(manager.is_managed_host_session().unwrap());
        assert_eq!(
            manager.managed_host_public_key().unwrap().as_deref(),
            Some(expected_pubkey.as_str())
        );

        // ManagedHostRefreshToken fence enforces exact token generation, value, and host pubkey.
        let next_gen = manager.get_credential_snapshot().unwrap().token_generation;
        assert!(manager
            .admit_if_credential_is_current(
                Some(CredentialFence::ManagedHostRefreshToken {
                    generation: next_gen,
                    value: "mh-refresh-2",
                    host_public_key: &expected_pubkey,
                }),
                || Ok(()),
            )
            .is_ok());
        assert!(manager
            .admit_if_credential_is_current(
                Some(CredentialFence::ManagedHostRefreshToken {
                    generation: next_gen,
                    value: "mh-refresh-2",
                    host_public_key: &"00".repeat(32),
                }),
                || Ok(()),
            )
            .is_err());

        // Switching to ordinary user tokens clears managed-host mode.
        manager
            .set_tokens("user-access".to_string(), Some("user-refresh".to_string()))
            .unwrap();
        assert!(!manager.is_managed_host_session().unwrap());
        assert_eq!(manager.managed_host_public_key().unwrap(), None);

        // Re-installing managed-host tokens directly works and clear_tokens clears signer.
        manager
            .set_managed_host_tokens(
                "mh-access-3".to_string(),
                Some("mh-refresh-3".to_string()),
                Arc::clone(&signer),
            )
            .unwrap();
        assert!(manager.is_managed_host_session().unwrap());
        manager.clear_tokens().unwrap();
        assert!(!manager.is_managed_host_session().unwrap());
        assert_eq!(manager.managed_host_public_key().unwrap(), None);
    }

    #[test]
    fn on_tokens_updated_fires_outside_lock_on_every_commit_and_clears() {
        use crate::managed_host::Ed25519ManagedHostKey;
        use std::sync::Mutex;

        type ObservedTokens = Vec<(String, Option<String>, bool)>;

        let manager = Arc::new(SessionManager::new());
        let observed: Arc<Mutex<ObservedTokens>> = Arc::new(Mutex::new(Vec::new()));

        let manager_for_cb = Arc::clone(&manager);
        let observed_for_cb = Arc::clone(&observed);
        manager
            .set_on_tokens_updated(Arc::new(move |tokens| {
                // Inspecting the manager inside the callback must not deadlock.
                let is_mh = manager_for_cb.is_managed_host_session().unwrap();
                let current = manager_for_cb.get_tokens().unwrap().unwrap();
                assert_eq!(current.access_token, tokens.access_token);
                assert_eq!(current.refresh_token, tokens.refresh_token);
                observed_for_cb.lock().unwrap().push((
                    tokens.access_token,
                    tokens.refresh_token,
                    is_mh,
                ));
            }))
            .unwrap();

        let signer: Arc<dyn ManagedHostPoPSigner> =
            Arc::new(Ed25519ManagedHostKey::from_seed([0x42; 32]).unwrap());

        // 1. Anonymous managed-host handoff install.
        let anon_gen = manager.anonymous_generation().unwrap();
        assert!(manager
            .set_managed_host_tokens_if_anonymous_generation(
                anon_gen,
                "mh-a1".to_string(),
                "mh-r1".to_string(),
                Arc::clone(&signer),
            )
            .unwrap());

        // Stale anonymous generation must not fire.
        assert!(!manager
            .set_managed_host_tokens_if_anonymous_generation(
                anon_gen,
                "stale".to_string(),
                "stale".to_string(),
                Arc::clone(&signer),
            )
            .unwrap());

        // 2. Conditional refresh commit (set_tokens_if_generation).
        let token_gen = manager.get_credential_snapshot().unwrap().token_generation;
        assert!(manager
            .set_tokens_if_generation(token_gen, "mh-a2".to_string(), Some("mh-r2".to_string()))
            .unwrap());
        // Stale token generation must not fire.
        assert!(!manager
            .set_tokens_if_generation(token_gen, "stale".to_string(), Some("stale".to_string()))
            .unwrap());

        // 3. Direct set_tokens (ordinary user mode).
        manager
            .set_tokens("u-a1".to_string(), Some("u-r1".to_string()))
            .unwrap();

        // 4. Direct set_managed_host_tokens.
        manager
            .set_managed_host_tokens("mh-a3".to_string(), Some("mh-r3".to_string()), signer)
            .unwrap();

        // 5. update_access_token.
        manager.update_access_token("mh-a4".to_string()).unwrap();

        // 6. clear_tokens must not invoke callback.
        manager.clear_tokens().unwrap();

        // 7. Re-install via anonymous user handoff.
        let anon_gen2 = manager.anonymous_generation().unwrap();
        assert!(manager
            .set_tokens_if_anonymous_generation(
                anon_gen2,
                "u-handoff-a".to_string(),
                "u-handoff-r".to_string(),
            )
            .unwrap());

        // 8. After clearing callback, further commits do not fire.
        manager.clear_on_tokens_updated().unwrap();
        manager
            .set_tokens("u-a2".to_string(), Some("u-r2".to_string()))
            .unwrap();

        let entries = observed.lock().unwrap().clone();
        assert_eq!(
            entries,
            vec![
                ("mh-a1".to_string(), Some("mh-r1".to_string()), true),
                ("mh-a2".to_string(), Some("mh-r2".to_string()), true),
                ("u-a1".to_string(), Some("u-r1".to_string()), false),
                ("mh-a3".to_string(), Some("mh-r3".to_string()), true),
                ("mh-a4".to_string(), Some("mh-r3".to_string()), true),
                (
                    "u-handoff-a".to_string(),
                    Some("u-handoff-r".to_string()),
                    false
                ),
            ]
        );
    }

    #[test]
    fn on_tokens_updated_delivers_in_commit_order_when_first_callback_is_slow() {
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        let manager = Arc::new(SessionManager::new());
        let observed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let (cb1_started_tx, cb1_started_rx) = mpsc::channel::<()>();

        let manager_for_cb = Arc::clone(&manager);
        let observed_for_cb = Arc::clone(&observed);
        manager
            .set_on_tokens_updated(Arc::new(move |tokens| {
                if tokens.access_token == "token-1" {
                    // Signal thread 2 to commit token-2 while callback 1 is still running.
                    let _ = cb1_started_tx.send(());
                    // Wait until token-2 has actually been committed in SessionManager,
                    // proving thread 2 completed its credentials.write() before callback 1 finishes.
                    let deadline = Instant::now() + Duration::from_secs(2);
                    while manager_for_cb.get_access_token().unwrap().as_deref() != Some("token-2") {
                        assert!(
                            Instant::now() < deadline,
                            "timed out waiting for thread 2 to commit token-2"
                        );
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    // Remain slow after token-2 is committed; without ordered delivery,
                    // thread 2 would overtake and push token-2 first.
                    std::thread::sleep(Duration::from_millis(25));
                }
                observed_for_cb.lock().unwrap().push(tokens.access_token);
            }))
            .unwrap();

        let manager_t1 = Arc::clone(&manager);
        let t1 = std::thread::spawn(move || {
            manager_t1
                .set_tokens("token-1".to_string(), Some("refresh-1".to_string()))
                .unwrap();
        });

        cb1_started_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("callback 1 did not start");

        let manager_t2 = Arc::clone(&manager);
        let t2 = std::thread::spawn(move || {
            manager_t2
                .set_tokens("token-2".to_string(), Some("refresh-2".to_string()))
                .unwrap();
        });

        t1.join().unwrap();
        t2.join().unwrap();

        assert_eq!(
            *observed.lock().unwrap(),
            vec!["token-1".to_string(), "token-2".to_string()]
        );

        // Also verify deferred commit + concurrent immediate commit still deliver in commit order.
        observed.lock().unwrap().clear();
        let gen = manager.get_credential_snapshot().unwrap().token_generation;
        assert!(manager
            .set_tokens_if_generation_deferred(
                gen,
                "deferred-1".to_string(),
                Some("deferred-r1".to_string()),
            )
            .unwrap());
        // Another caller commits and drains before the first caller drains.
        manager
            .set_tokens("immediate-2".to_string(), Some("immediate-r2".to_string()))
            .unwrap();
        manager.drain_token_notifications();

        assert_eq!(
            *observed.lock().unwrap(),
            vec!["deferred-1".to_string(), "immediate-2".to_string()]
        );
    }

    #[test]
    fn on_tokens_updated_handles_same_thread_reentrant_commit_in_order() {
        let manager = Arc::new(SessionManager::new());
        let observed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let manager_for_cb = Arc::clone(&manager);
        let observed_for_cb = Arc::clone(&observed);
        manager
            .set_on_tokens_updated(Arc::new(move |tokens| {
                observed_for_cb
                    .lock()
                    .unwrap()
                    .push(tokens.access_token.clone());
                if tokens.access_token == "first" {
                    manager_for_cb
                        .update_access_token("reentrant-second".to_string())
                        .unwrap();
                }
            }))
            .unwrap();

        manager
            .set_tokens("first".to_string(), Some("r1".to_string()))
            .unwrap();

        assert_eq!(
            *observed.lock().unwrap(),
            vec!["first".to_string(), "reentrant-second".to_string()]
        );
    }

    #[test]
    fn set_user_tokens_if_generation_clears_managed_host_signer_and_checks_generation() {
        use crate::managed_host::Ed25519ManagedHostKey;

        let manager = SessionManager::new();
        let signer: Arc<dyn ManagedHostPoPSigner> =
            Arc::new(Ed25519ManagedHostKey::from_seed([0x55; 32]).unwrap());
        manager
            .set_managed_host_tokens(
                "mh-access".to_string(),
                Some("mh-refresh".to_string()),
                signer,
            )
            .unwrap();
        assert!(manager.is_managed_host_session().unwrap());

        let token_gen = manager.get_credential_snapshot().unwrap().token_generation;
        // Stale generation is rejected without clearing signer.
        assert!(!manager
            .set_user_tokens_if_generation(
                token_gen.wrapping_sub(1),
                "stale-user-access".to_string(),
                Some("stale-user-refresh".to_string()),
            )
            .unwrap());
        assert!(manager.is_managed_host_session().unwrap());

        // Matching generation installs ordinary user tokens and clears managed_host_signer.
        let observed: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let observed_for_cb = Arc::clone(&observed);
        manager
            .set_on_tokens_updated(Arc::new(move |tokens| {
                observed_for_cb.lock().unwrap().push(tokens.access_token);
            }))
            .unwrap();

        assert!(manager
            .set_user_tokens_if_generation(
                token_gen,
                "user-reset-access".to_string(),
                Some("user-reset-refresh".to_string()),
            )
            .unwrap());
        assert!(!manager.is_managed_host_session().unwrap());
        assert_eq!(manager.managed_host_public_key().unwrap(), None);
        assert_eq!(
            manager.get_access_token().unwrap().as_deref(),
            Some("user-reset-access")
        );
        assert_eq!(
            *observed.lock().unwrap(),
            vec!["user-reset-access".to_string()]
        );
    }
}
