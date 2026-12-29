use crate::db::DBConnection;
use crate::models::oauth::NewOAuthProvider;
use crate::Error;
use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use oauth2::{
    basic::BasicClient as OAuthBasicClient, AuthUrl, ClientId, ClientSecret, CsrfToken,
    EndpointNotSet, EndpointSet, PkceCodeChallenge, PkceCodeVerifier, RedirectUrl, Scope, TokenUrl,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{debug, error, info};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::transport_v2::crypto::SessionId;

// OAuth redirects normally complete within seconds. Ten minutes leaves room for a user to
// authenticate without retaining abandoned CSRF state for the encrypted session lifetime.
const OAUTH_STATE_TTL: Duration = Duration::from_secs(10 * 60);
// This limit applies independently to each configured provider.
const OAUTH_STATE_CAPACITY: usize = 4_096;
// Bound pending states per transport session so one unauthenticated session
// cannot exhaust the provider-wide table while still allowing legitimate
// retries (e.g. Back navigation or Apple popup cancel/retry) on one session.
const OAUTH_STATE_MAX_PER_SESSION: usize = 8;

pub type BasicClient =
    OAuthBasicClient<EndpointSet, EndpointNotSet, EndpointNotSet, EndpointNotSet, EndpointSet>;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthState {
    pub csrf_token: String,
    pub client_id: Uuid,
    // Snapshot the selected callback, including when initiation used the default.
    // Complete-state equality protects this value before callback code uses it.
    pub redirect_url: String,
}

impl std::fmt::Debug for OAuthState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthState")
            .field("csrf_token", &"[redacted]")
            .field("client_id", &self.client_id)
            .field("redirect_url", &self.redirect_url)
            .finish()
    }
}

#[derive(Debug, Clone)]
struct OAuthStateStore {
    inner: Arc<Mutex<OAuthStateStoreInner>>,
    ttl: Duration,
    capacity: usize,
    max_per_session: usize,
}

#[derive(Debug, Default)]
struct OAuthStateStoreInner {
    entries: HashMap<String, StoredOAuthState>,
    session_counts: HashMap<SessionId, usize>,
    expiry_index: BTreeSet<(Instant, String)>,
}

impl OAuthStateStoreInner {
    fn session_count(&self, session_id: SessionId) -> usize {
        self.session_counts.get(&session_id).copied().unwrap_or(0)
    }

    fn increment_session_count(&mut self, session_id: SessionId) {
        *self.session_counts.entry(session_id).or_insert(0) += 1;
    }

    fn decrement_session_count(&mut self, session_id: SessionId) {
        if let Some(count) = self.session_counts.get_mut(&session_id) {
            if *count <= 1 {
                self.session_counts.remove(&session_id);
            } else {
                *count -= 1;
            }
        }
    }

    fn prune_expired(&mut self, now: Instant) {
        while let Some((expires_at, _)) = self.expiry_index.first() {
            if *expires_at > now {
                break;
            }
            let Some((_, csrf_token)) = self.expiry_index.pop_first() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&csrf_token) {
                self.decrement_session_count(removed.session_id);
            }
        }
    }
}

/// One pending OAuth authorization round trip.
///
/// The one-time callback state is bound to the attested transport session
/// that initiated the redirect, so copied provider callback parameters cannot
/// authenticate another session.
#[derive(Debug)]
struct StoredOAuthState {
    state: OAuthState,
    session_id: SessionId,
    code_binding: OAuthCodeBinding,
    expires_at: Instant,
}

/// Provider-verifiable binding between one authorization response and the
/// enclave session that initiated it.
///
/// GitHub and Google bind the authorization code to a one-time PKCE verifier.
/// Apple does not advertise PKCE, so its signed ID token carries a nonce
/// generated independently and stored alongside the state and session.
pub(crate) enum OAuthCodeBinding {
    Pkce(PkceCodeVerifier),
    AppleNonce(Zeroizing<String>),
}

fn new_pkce_binding() -> (PkceCodeChallenge, OAuthCodeBinding) {
    let (challenge, verifier) = PkceCodeChallenge::new_random_sha256();
    (challenge, OAuthCodeBinding::Pkce(verifier))
}

fn new_apple_nonce() -> (String, OAuthCodeBinding) {
    let raw_nonce = Zeroizing::new(URL_SAFE_NO_PAD.encode(crate::encrypt::generate_random::<32>()));
    let public_nonce = hex::encode(Sha256::digest(raw_nonce.as_bytes()));
    (public_nonce, OAuthCodeBinding::AppleNonce(raw_nonce))
}

impl fmt::Debug for OAuthCodeBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pkce(_) => formatter.write_str("Pkce([redacted])"),
            Self::AppleNonce(_) => formatter.write_str("AppleNonce([redacted])"),
        }
    }
}

#[derive(Debug)]
pub(crate) struct BoundOAuthAuthorization {
    pub(crate) auth_url: String,
    pub(crate) csrf_token: CsrfToken,
    pub(crate) code_binding: OAuthCodeBinding,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("OAuth state capacity reached")]
pub struct OAuthStateCapacityError;

impl OAuthStateStore {
    fn new() -> Self {
        Self::with_session_limits(
            OAUTH_STATE_TTL,
            OAUTH_STATE_CAPACITY,
            OAUTH_STATE_MAX_PER_SESSION,
        )
    }

    #[cfg(test)]
    fn with_limits(ttl: Duration, capacity: usize) -> Self {
        Self::with_session_limits(ttl, capacity, capacity)
    }

    fn with_session_limits(ttl: Duration, capacity: usize, max_per_session: usize) -> Self {
        assert!(capacity > 0, "OAuth state capacity must be positive");
        assert!(
            max_per_session > 0,
            "OAuth per-session state limit must be positive"
        );
        Self {
            inner: Arc::new(Mutex::new(OAuthStateStoreInner::default())),
            ttl,
            capacity,
            max_per_session: max_per_session.min(capacity),
        }
    }

    async fn store_for_session(
        &self,
        csrf_token: &str,
        state: OAuthState,
        session_id: SessionId,
        code_binding: OAuthCodeBinding,
    ) -> Result<(), OAuthStateCapacityError> {
        self.store_bound_at(csrf_token, state, session_id, code_binding, Instant::now())
            .await
    }

    async fn store_bound_at(
        &self,
        csrf_token: &str,
        state: OAuthState,
        session_id: SessionId,
        code_binding: OAuthCodeBinding,
        now: Instant,
    ) -> Result<(), OAuthStateCapacityError> {
        let mut inner = self.inner.lock().await;
        inner.prune_expired(now);

        let existing_session = inner
            .entries
            .get(csrf_token)
            .map(|stored| stored.session_id);
        match existing_session {
            None => {
                if inner.entries.len() >= self.capacity
                    || inner.session_count(session_id) >= self.max_per_session
                {
                    return Err(OAuthStateCapacityError);
                }
            }
            Some(old_session) => {
                if old_session != session_id
                    && inner.session_count(session_id) >= self.max_per_session
                {
                    return Err(OAuthStateCapacityError);
                }
            }
        }

        let expires_at = now
            .checked_add(self.ttl)
            .expect("OAuth state TTL must fit in Instant");
        let token_key = csrf_token.to_string();
        if let Some(previous) = inner.entries.insert(
            token_key.clone(),
            StoredOAuthState {
                state,
                session_id,
                code_binding,
                expires_at,
            },
        ) {
            inner
                .expiry_index
                .remove(&(previous.expires_at, token_key.clone()));
            inner.decrement_session_count(previous.session_id);
        }
        inner.expiry_index.insert((expires_at, token_key));
        inner.increment_session_count(session_id);
        Ok(())
    }

    async fn consume_for_session(
        &self,
        state: &OAuthState,
        session_id: SessionId,
    ) -> Option<OAuthCodeBinding> {
        self.take_at(state, session_id, Instant::now())
            .await
            .map(|stored_state| stored_state.code_binding)
    }

    /// Removes the stored state only when the complete state and the
    /// initiating session both match. A mismatch leaves it for the legitimate
    /// callback.
    async fn take_at(
        &self,
        state: &OAuthState,
        session_id: SessionId,
        now: Instant,
    ) -> Option<StoredOAuthState> {
        let mut inner = self.inner.lock().await;
        inner.prune_expired(now);

        let matches = inner
            .entries
            .get(&state.csrf_token)
            .is_some_and(|stored| stored.state == *state && stored.session_id == session_id);
        if !matches {
            return None;
        }
        let removed = inner.entries.remove(&state.csrf_token)?;
        inner
            .expiry_index
            .remove(&(removed.expires_at, state.csrf_token.clone()));
        inner.decrement_session_count(removed.session_id);
        Some(removed)
    }

    #[cfg(test)]
    async fn len_at(&self, now: Instant) -> usize {
        let mut inner = self.inner.lock().await;
        inner.prune_expired(now);
        inner.entries.len()
    }

    #[cfg(test)]
    async fn session_pending_at(&self, session_id: SessionId, now: Instant) -> usize {
        let mut inner = self.inner.lock().await;
        inner.prune_expired(now);
        inner.session_count(session_id)
    }
}

#[derive(Debug, Clone)]
pub struct GithubProvider {
    pub auth_url: String,
    pub token_url: String,
    pub user_info_url: String,
    state_store: OAuthStateStore,
}

impl GithubProvider {
    pub async fn new(db: Arc<dyn DBConnection + Send + Sync>) -> Result<Self, Error> {
        let auth_url = "https://github.com/login/oauth/authorize".to_string();
        let token_url = "https://github.com/login/oauth/access_token".to_string();
        let user_info_url = "https://api.github.com/user".to_string();

        let provider = Self {
            auth_url,
            token_url,
            user_info_url,
            state_store: OAuthStateStore::new(),
        };

        // Ensure the provider exists in the database
        provider.ensure_provider_exists(db).await?;

        info!("GitHub OAuth provider initialized successfully");
        Ok(provider)
    }

    pub async fn build_client(
        &self,
        client_id: String,
        client_secret: String,
        redirect_url: String,
    ) -> Result<BasicClient, Error> {
        let auth_url = AuthUrl::new(self.auth_url.clone())
            .map_err(|_| Error::OAuthError("Invalid auth URL".into()))?;
        let token_url = TokenUrl::new(self.token_url.clone())
            .map_err(|_| Error::OAuthError("Invalid token URL".into()))?;

        Ok(OAuthBasicClient::new(ClientId::new(client_id))
            .set_client_secret(ClientSecret::new(client_secret))
            .set_auth_uri(auth_url)
            .set_token_uri(token_url)
            .set_redirect_uri(
                RedirectUrl::new(redirect_url)
                    .map_err(|_| Error::OAuthError("Invalid redirect URL".into()))?,
            ))
    }

    pub(crate) async fn generate_bound_authorize_url(
        &self,
        client: &BasicClient,
    ) -> BoundOAuthAuthorization {
        let (challenge, binding) = new_pkce_binding();
        let (auth_url, csrf_token) = client
            .authorize_url(CsrfToken::new_random)
            .add_scope(Scope::new("user:email".to_string()))
            .set_pkce_challenge(challenge)
            .url();

        BoundOAuthAuthorization {
            auth_url: auth_url.to_string(),
            csrf_token,
            code_binding: binding,
        }
    }

    async fn ensure_provider_exists(
        &self,
        db: Arc<dyn DBConnection + Send + Sync>,
    ) -> Result<(), Error> {
        debug!("Checking if GitHub OAuth provider exists in the database");
        let existing_provider = db.get_oauth_provider_by_name("github")?;

        if existing_provider.is_none() {
            info!("GitHub OAuth provider not found in database, creating new entry");
            let new_provider = NewOAuthProvider {
                name: "github".to_string(),
                auth_url: self.auth_url.clone(),
                token_url: self.token_url.clone(),
                user_info_url: self.user_info_url.clone(),
            };

            match db.create_oauth_provider(new_provider) {
                Ok(_) => info!("GitHub OAuth provider successfully added to database"),
                Err(e) => {
                    error!("Failed to create GitHub OAuth provider in database");
                    return Err(e.into());
                }
            }
        } else {
            debug!("GitHub OAuth provider already exists in database");
        }

        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct GoogleProvider {
    pub auth_url: String,
    pub token_url: String,
    pub user_info_url: String,
    state_store: OAuthStateStore,
}

impl GoogleProvider {
    pub async fn new(db: Arc<dyn DBConnection + Send + Sync>) -> Result<Self, Error> {
        let auth_url = "https://accounts.google.com/o/oauth2/v2/auth".to_string();
        let token_url = "https://oauth2.googleapis.com/token".to_string();
        let user_info_url = "https://www.googleapis.com/oauth2/v3/userinfo".to_string();

        let provider = Self {
            auth_url,
            token_url,
            user_info_url,
            state_store: OAuthStateStore::new(),
        };

        // Ensure the provider exists in the database
        provider.ensure_provider_exists(db).await?;

        info!("Google OAuth provider initialized successfully");
        Ok(provider)
    }

    pub async fn build_client(
        &self,
        client_id: String,
        client_secret: String,
        redirect_url: String,
    ) -> Result<BasicClient, Error> {
        let auth_url = AuthUrl::new(self.auth_url.clone())
            .map_err(|_| Error::OAuthError("Invalid auth URL".into()))?;
        let token_url = TokenUrl::new(self.token_url.clone())
            .map_err(|_| Error::OAuthError("Invalid token URL".into()))?;

        Ok(OAuthBasicClient::new(ClientId::new(client_id))
            .set_client_secret(ClientSecret::new(client_secret))
            .set_auth_uri(auth_url)
            .set_token_uri(token_url)
            .set_redirect_uri(
                RedirectUrl::new(redirect_url)
                    .map_err(|_| Error::OAuthError("Invalid redirect URL".into()))?,
            ))
    }

    pub(crate) async fn generate_bound_authorize_url(
        &self,
        client: &BasicClient,
    ) -> BoundOAuthAuthorization {
        let (challenge, binding) = new_pkce_binding();
        let (auth_url, csrf_token) = client
            .authorize_url(CsrfToken::new_random)
            .add_scope(Scope::new("email".to_string()))
            .add_scope(Scope::new("profile".to_string()))
            .set_pkce_challenge(challenge)
            .url();

        BoundOAuthAuthorization {
            auth_url: auth_url.to_string(),
            csrf_token,
            code_binding: binding,
        }
    }

    async fn ensure_provider_exists(
        &self,
        db: Arc<dyn DBConnection + Send + Sync>,
    ) -> Result<(), Error> {
        debug!("Checking if Google OAuth provider exists in the database");
        let existing_provider = db.get_oauth_provider_by_name("google")?;

        if existing_provider.is_none() {
            info!("Google OAuth provider not found in database, creating new entry");
            let new_provider = NewOAuthProvider {
                name: "google".to_string(),
                auth_url: self.auth_url.clone(),
                token_url: self.token_url.clone(),
                user_info_url: self.user_info_url.clone(),
            };

            match db.create_oauth_provider(new_provider) {
                Ok(_) => info!("Google OAuth provider successfully added to database"),
                Err(e) => {
                    error!("Failed to create Google OAuth provider in database");
                    return Err(e.into());
                }
            }
        } else {
            debug!("Google OAuth provider already exists in database");
        }

        Ok(())
    }
}

#[derive(Debug, Clone)]
pub struct AppleProvider {
    pub auth_url: String,
    pub token_url: String,
    pub jwks_url: String,
    state_store: OAuthStateStore,
    // No need for user_info_url as Apple doesn't have a separate endpoint - all info is in the ID token
}

impl AppleProvider {
    pub async fn new(db: Arc<dyn DBConnection + Send + Sync>) -> Result<Self, Error> {
        let auth_url = "https://appleid.apple.com/auth/authorize".to_string();
        let token_url = "https://appleid.apple.com/auth/token".to_string();
        let jwks_url = "https://appleid.apple.com/auth/keys".to_string();

        let provider = Self {
            auth_url,
            token_url,
            jwks_url,
            state_store: OAuthStateStore::new(),
        };

        // Ensure the provider exists in the database
        provider.ensure_provider_exists(db).await?;

        info!("Apple OAuth provider initialized successfully");
        Ok(provider)
    }

    pub async fn build_client(
        &self,
        client_id: String,
        client_secret: String,
        redirect_url: String,
    ) -> Result<BasicClient, Error> {
        let auth_url = AuthUrl::new(self.auth_url.clone())
            .map_err(|_| Error::OAuthError("Invalid auth URL".into()))?;
        let token_url = TokenUrl::new(self.token_url.clone())
            .map_err(|_| Error::OAuthError("Invalid token URL".into()))?;

        Ok(OAuthBasicClient::new(ClientId::new(client_id))
            .set_client_secret(ClientSecret::new(client_secret))
            .set_auth_uri(auth_url)
            .set_token_uri(token_url)
            .set_redirect_uri(
                RedirectUrl::new(redirect_url)
                    .map_err(|_| Error::OAuthError("Invalid redirect URL".into()))?,
            ))
    }

    pub(crate) async fn generate_bound_authorize_url(
        &self,
        client: &BasicClient,
    ) -> BoundOAuthAuthorization {
        let (nonce, binding) = new_apple_nonce();
        let (auth_url, csrf_token) = client
            .authorize_url(CsrfToken::new_random)
            .add_scope(Scope::new("name".to_string()))
            .add_scope(Scope::new("email".to_string()))
            .add_extra_param("response_type", "code id_token") // Apple best practice
            .add_extra_param("response_mode", "form_post") // Required by Apple
            .add_extra_param("nonce", nonce)
            .url();

        BoundOAuthAuthorization {
            auth_url: auth_url.to_string(),
            csrf_token,
            code_binding: binding,
        }
    }

    async fn ensure_provider_exists(
        &self,
        db: Arc<dyn DBConnection + Send + Sync>,
    ) -> Result<(), Error> {
        debug!("Checking if Apple OAuth provider exists in the database");
        let existing_provider = db.get_oauth_provider_by_name("apple")?;

        if existing_provider.is_none() {
            info!("Apple OAuth provider not found in database, creating new entry");
            // Set a dummy user_info_url as Apple doesn't have one, everything comes from the JWT
            let new_provider = NewOAuthProvider {
                name: "apple".to_string(),
                auth_url: self.auth_url.clone(),
                token_url: self.token_url.clone(),
                user_info_url: self.jwks_url.clone(), // Use JWKS URL in place of user_info_url
            };

            match db.create_oauth_provider(new_provider) {
                Ok(_) => info!("Apple OAuth provider successfully added to database"),
                Err(e) => {
                    error!("Failed to create Apple OAuth provider in database");
                    return Err(e.into());
                }
            }
        } else {
            debug!("Apple OAuth provider already exists in database");
        }

        Ok(())
    }
}

#[async_trait]
pub trait OAuthProvider: Send + Sync + 'static {
    fn as_github(&self) -> Option<&GithubProvider> {
        None
    }

    fn as_google(&self) -> Option<&GoogleProvider> {
        None
    }

    fn as_apple(&self) -> Option<&AppleProvider> {
        None
    }

    async fn store_state_for_session(
        &self,
        csrf_token: &str,
        state: OAuthState,
        session_id: SessionId,
        code_binding: OAuthCodeBinding,
    ) -> Result<(), OAuthStateCapacityError>;
    async fn consume_state_for_session(
        &self,
        state: &OAuthState,
        session_id: SessionId,
    ) -> Option<OAuthCodeBinding>;
    async fn build_client(
        &self,
        client_id: String,
        client_secret: String,
        redirect_url: String,
    ) -> Result<BasicClient, Error>;
}

pub struct OAuthManager {
    providers: HashMap<String, Box<dyn OAuthProvider>>,
}

impl OAuthManager {
    pub fn new() -> Self {
        Self {
            providers: HashMap::new(),
        }
    }

    pub fn add_provider(&mut self, name: String, provider: Box<dyn OAuthProvider>) {
        self.providers.insert(name, provider);
    }

    pub fn get_provider(&self, name: &str) -> Option<&dyn OAuthProvider> {
        self.providers.get(name).map(|p| p.as_ref())
    }
}

#[async_trait]
impl OAuthProvider for GithubProvider {
    fn as_github(&self) -> Option<&GithubProvider> {
        Some(self)
    }

    async fn store_state_for_session(
        &self,
        csrf_token: &str,
        state: OAuthState,
        session_id: SessionId,
        code_binding: OAuthCodeBinding,
    ) -> Result<(), OAuthStateCapacityError> {
        self.state_store
            .store_for_session(csrf_token, state, session_id, code_binding)
            .await
    }

    async fn consume_state_for_session(
        &self,
        state: &OAuthState,
        session_id: SessionId,
    ) -> Option<OAuthCodeBinding> {
        self.state_store
            .consume_for_session(state, session_id)
            .await
    }

    async fn build_client(
        &self,
        client_id: String,
        client_secret: String,
        redirect_url: String,
    ) -> Result<BasicClient, Error> {
        self.build_client(client_id, client_secret, redirect_url)
            .await
    }
}

#[async_trait]
impl OAuthProvider for GoogleProvider {
    fn as_google(&self) -> Option<&GoogleProvider> {
        Some(self)
    }

    async fn store_state_for_session(
        &self,
        csrf_token: &str,
        state: OAuthState,
        session_id: SessionId,
        code_binding: OAuthCodeBinding,
    ) -> Result<(), OAuthStateCapacityError> {
        self.state_store
            .store_for_session(csrf_token, state, session_id, code_binding)
            .await
    }

    async fn consume_state_for_session(
        &self,
        state: &OAuthState,
        session_id: SessionId,
    ) -> Option<OAuthCodeBinding> {
        self.state_store
            .consume_for_session(state, session_id)
            .await
    }

    async fn build_client(
        &self,
        client_id: String,
        client_secret: String,
        redirect_url: String,
    ) -> Result<BasicClient, Error> {
        self.build_client(client_id, client_secret, redirect_url)
            .await
    }
}

#[async_trait]
impl OAuthProvider for AppleProvider {
    fn as_apple(&self) -> Option<&AppleProvider> {
        Some(self)
    }

    async fn store_state_for_session(
        &self,
        csrf_token: &str,
        state: OAuthState,
        session_id: SessionId,
        code_binding: OAuthCodeBinding,
    ) -> Result<(), OAuthStateCapacityError> {
        self.state_store
            .store_for_session(csrf_token, state, session_id, code_binding)
            .await
    }

    async fn consume_state_for_session(
        &self,
        state: &OAuthState,
        session_id: SessionId,
    ) -> Option<OAuthCodeBinding> {
        self.state_store
            .consume_for_session(state, session_id)
            .await
    }

    async fn build_client(
        &self,
        client_id: String,
        client_secret: String,
        redirect_url: String,
    ) -> Result<BasicClient, Error> {
        self.build_client(client_id, client_secret, redirect_url)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::Barrier;

    fn state(csrf_token: &str, client_id: u128) -> OAuthState {
        OAuthState {
            csrf_token: csrf_token.to_string(),
            client_id: Uuid::from_u128(client_id),
            redirect_url: "https://app.example/auth/callback".to_string(),
        }
    }

    fn initiating_session() -> SessionId {
        SessionId::from_bytes([10; 16])
    }

    impl OAuthStateStore {
        async fn store_at(
            &self,
            csrf_token: &str,
            state: OAuthState,
            now: Instant,
        ) -> Result<(), OAuthStateCapacityError> {
            self.store_bound_at(
                csrf_token,
                state,
                initiating_session(),
                new_pkce_binding().1,
                now,
            )
            .await
        }

        async fn consume_at(&self, state: &OAuthState, now: Instant) -> bool {
            self.take_at(state, initiating_session(), now)
                .await
                .is_some()
        }
    }

    fn assert_pkce_authorization(authorization: &BoundOAuthAuthorization) {
        let parameters: HashMap<_, _> = url::Url::parse(&authorization.auth_url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        assert_eq!(
            parameters.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        let OAuthCodeBinding::Pkce(verifier) = &authorization.code_binding else {
            panic!("authorization must retain a PKCE verifier");
        };
        assert_eq!(
            parameters.get("code_challenge").map(String::as_str),
            Some(PkceCodeChallenge::from_code_verifier_sha256(verifier).as_str())
        );
    }

    #[tokio::test]
    async fn oauth_state_expires_at_ttl() {
        let ttl = Duration::from_secs(10);
        let store = OAuthStateStore::with_limits(ttl, 2);
        let now = Instant::now();
        let oauth_state = state("expired", 1);

        store
            .store_at(&oauth_state.csrf_token, oauth_state.clone(), now)
            .await
            .unwrap();

        assert!(!store.consume_at(&oauth_state, now + ttl).await);
        assert_eq!(store.len_at(now + ttl).await, 0);
    }

    #[tokio::test]
    async fn oauth_state_store_rejects_new_entry_at_capacity() {
        let store = OAuthStateStore::with_limits(Duration::from_secs(60), 2);
        let now = Instant::now();
        let first = state("first", 1);
        let second = state("second", 2);
        let third = state("third", 3);

        store
            .store_at(&first.csrf_token, first.clone(), now)
            .await
            .unwrap();
        store
            .store_at(&second.csrf_token, second.clone(), now)
            .await
            .unwrap();

        assert_eq!(
            store.store_at(&third.csrf_token, third.clone(), now).await,
            Err(OAuthStateCapacityError)
        );

        assert_eq!(store.len_at(now).await, 2);
        assert!(store.consume_at(&first, now).await);
        assert!(store.consume_at(&second, now).await);
        assert!(!store.consume_at(&third, now).await);
    }

    #[tokio::test]
    async fn oauth_state_store_replaces_existing_entry_at_capacity() {
        let store = OAuthStateStore::with_limits(Duration::from_secs(60), 1);
        let now = Instant::now();
        let original = state("shared", 1);
        let replacement = state("shared", 2);

        store
            .store_at(&original.csrf_token, original.clone(), now)
            .await
            .unwrap();
        store
            .store_at(&replacement.csrf_token, replacement.clone(), now)
            .await
            .unwrap();

        assert_eq!(store.len_at(now).await, 1);
        assert!(!store.consume_at(&original, now).await);
        assert!(store.consume_at(&replacement, now).await);
    }

    #[tokio::test]
    async fn oauth_state_store_prunes_expired_entries_before_capacity_check() {
        let ttl = Duration::from_secs(10);
        let store = OAuthStateStore::with_limits(ttl, 2);
        let now = Instant::now();
        let expired = state("expired", 1);
        let live = state("live", 2);
        let newest = state("newest", 3);

        store
            .store_at(&expired.csrf_token, expired.clone(), now)
            .await
            .unwrap();
        store
            .store_at(&live.csrf_token, live.clone(), now + Duration::from_secs(5))
            .await
            .unwrap();
        store
            .store_at(&newest.csrf_token, newest.clone(), now + ttl)
            .await
            .unwrap();

        assert_eq!(store.len_at(now + ttl).await, 2);
        assert!(!store.consume_at(&expired, now + ttl).await);
        assert!(store.consume_at(&live, now + ttl).await);
        assert!(store.consume_at(&newest, now + ttl).await);
    }

    #[tokio::test]
    async fn mismatched_oauth_callback_does_not_consume_valid_state() {
        let store = OAuthStateStore::with_limits(Duration::from_secs(60), 2);
        let now = Instant::now();
        let valid = state("csrf-token", 1);
        let mismatched = state("csrf-token", 2);

        store
            .store_at(&valid.csrf_token, valid.clone(), now)
            .await
            .unwrap();

        assert!(!store.consume_at(&mismatched, now).await);
        assert!(store.consume_at(&valid, now).await);
    }

    #[test]
    fn oauth_state_round_trip_requires_the_selected_redirect() {
        let original = state("state-round-trip", 1);
        let encoded = serde_json::to_value(&original).unwrap();
        assert_eq!(
            serde_json::from_value::<OAuthState>(encoded.clone()).unwrap(),
            original
        );
        let mut missing_redirect = encoded;
        missing_redirect
            .as_object_mut()
            .unwrap()
            .remove("redirect_url");
        assert!(serde_json::from_value::<OAuthState>(missing_redirect).is_err());
    }

    #[tokio::test]
    async fn changed_redirect_is_rejected_without_consuming_state() {
        let store = OAuthStateStore::with_limits(Duration::from_secs(60), 2);
        let now = Instant::now();
        let valid = state("redirect-bound-state", 1);
        store
            .store_at(&valid.csrf_token, valid.clone(), now)
            .await
            .unwrap();

        for changed_redirect in ["https://auth.example/auth/callback", ""] {
            let mut changed = valid.clone();
            changed.redirect_url = changed_redirect.to_string();
            assert!(!store.consume_at(&changed, now).await);
        }
        let consumed = store
            .take_at(&valid, initiating_session(), now)
            .await
            .unwrap();
        assert_eq!(consumed.state.redirect_url, valid.redirect_url);
        assert!(!store.consume_at(&valid, now).await);
    }

    #[tokio::test]
    async fn session_binding_is_non_consuming_on_mismatch() {
        let store = OAuthStateStore::with_limits(Duration::from_secs(60), 2);
        let now = Instant::now();
        let oauth_state = state("session-bound-state", 1);
        let other_session = SessionId::from_bytes([11; 16]);

        store
            .store_bound_at(
                &oauth_state.csrf_token,
                oauth_state.clone(),
                initiating_session(),
                OAuthCodeBinding::AppleNonce(Zeroizing::new("raw-nonce".to_string())),
                now,
            )
            .await
            .unwrap();

        assert!(store
            .take_at(&oauth_state, other_session, now)
            .await
            .is_none());
        let consumed = store
            .take_at(&oauth_state, initiating_session(), now)
            .await
            .unwrap();
        let OAuthCodeBinding::AppleNonce(raw_nonce) = consumed.code_binding else {
            panic!("expected an Apple nonce binding");
        };
        assert_eq!(raw_nonce.as_str(), "raw-nonce");
        assert!(store
            .take_at(&oauth_state, initiating_session(), now)
            .await
            .is_none());
    }

    #[tokio::test]
    async fn authorization_urls_bind_codes_to_the_selected_redirect() {
        let github = GithubProvider {
            auth_url: "https://github.example/authorize".to_string(),
            token_url: "https://github.example/token".to_string(),
            user_info_url: "https://github.example/user".to_string(),
            state_store: OAuthStateStore::new(),
        };
        let github_client = github
            .build_client(
                "github-client".to_string(),
                "github-secret".to_string(),
                "https://maple.example/callback".to_string(),
            )
            .await
            .unwrap();

        let bound = github.generate_bound_authorize_url(&github_client).await;
        assert_pkce_authorization(&bound);
        assert!(
            url::Url::parse(&bound.auth_url)
                .unwrap()
                .query_pairs()
                .any(|(key, value)| key == "redirect_uri"
                    && value == "https://maple.example/callback")
        );

        let google = GoogleProvider {
            auth_url: "https://google.example/authorize".to_string(),
            token_url: "https://google.example/token".to_string(),
            user_info_url: "https://google.example/user".to_string(),
            state_store: OAuthStateStore::new(),
        };
        let google_client = google
            .build_client(
                "google-client".to_string(),
                "google-secret".to_string(),
                "https://maple.example/callback".to_string(),
            )
            .await
            .unwrap();
        let bound = google.generate_bound_authorize_url(&google_client).await;
        assert_pkce_authorization(&bound);
        assert!(
            url::Url::parse(&bound.auth_url)
                .unwrap()
                .query_pairs()
                .any(|(key, value)| key == "redirect_uri"
                    && value == "https://maple.example/callback")
        );

        let apple = AppleProvider {
            auth_url: "https://apple.example/authorize".to_string(),
            token_url: "https://apple.example/token".to_string(),
            jwks_url: "https://apple.example/keys".to_string(),
            state_store: OAuthStateStore::new(),
        };
        let apple_client = apple
            .build_client(
                "apple-client".to_string(),
                "apple-secret".to_string(),
                "https://maple.example/callback".to_string(),
            )
            .await
            .unwrap();
        let bound = apple.generate_bound_authorize_url(&apple_client).await;
        let parameters: HashMap<_, _> = url::Url::parse(&bound.auth_url)
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect();
        let OAuthCodeBinding::AppleNonce(raw_nonce) = &bound.code_binding else {
            panic!("Apple authorization must retain the raw nonce");
        };
        let expected_nonce = hex::encode(Sha256::digest(raw_nonce.as_bytes()));
        assert_eq!(
            parameters.get("nonce").map(String::as_str),
            Some(expected_nonce.as_str())
        );
        assert_eq!(
            parameters.get("redirect_uri").map(String::as_str),
            Some("https://maple.example/callback")
        );
    }

    #[tokio::test]
    async fn oauth_token_exchange_sends_the_recorded_redirect_uri() {
        let recorded_redirect = "https://auth.example/auth/google/callback";
        let client = OAuthBasicClient::new(ClientId::new("test-client".to_string()))
            .set_client_secret(ClientSecret::new("test-secret".to_string()))
            .set_auth_uri(AuthUrl::new("https://provider.example/authorize".to_string()).unwrap())
            .set_token_uri(TokenUrl::new("https://provider.example/token".to_string()).unwrap())
            .set_redirect_uri(RedirectUrl::new(recorded_redirect.to_string()).unwrap());
        let token = client
            .exchange_code(oauth2::AuthorizationCode::new("test-code".to_string()))
            .request_async(&|request: oauth2::HttpRequest| async move {
                let parameters: HashMap<_, _> = url::form_urlencoded::parse(request.body())
                    .into_owned()
                    .collect();
                assert_eq!(
                    parameters.get("redirect_uri").map(String::as_str),
                    Some(recorded_redirect)
                );
                Ok::<_, std::convert::Infallible>(
                    oauth2::http::Response::builder()
                        .status(200)
                        .header("Content-Type", "application/json")
                        .body(br#"{"access_token":"test-token","token_type":"bearer"}"#.to_vec())
                        .unwrap(),
                )
            })
            .await
            .unwrap();
        assert_eq!(
            oauth2::TokenResponse::access_token(&token).secret(),
            "test-token"
        );
    }

    #[tokio::test]
    async fn valid_oauth_state_can_only_be_consumed_once() {
        let store = OAuthStateStore::with_limits(Duration::from_secs(60), 2);
        let now = Instant::now();
        let oauth_state = state("one-time", 1);

        store
            .store_at(&oauth_state.csrf_token, oauth_state.clone(), now)
            .await
            .unwrap();

        assert!(store.consume_at(&oauth_state, now).await);
        assert!(!store.consume_at(&oauth_state, now).await);
    }

    #[tokio::test]
    async fn concurrent_oauth_callbacks_have_one_winner() {
        let store = OAuthStateStore::with_limits(Duration::from_secs(60), 2);
        let now = Instant::now();
        let oauth_state = state("raced", 1);
        store
            .store_at(&oauth_state.csrf_token, oauth_state.clone(), now)
            .await
            .unwrap();

        let barrier = Arc::new(Barrier::new(3));
        let first = {
            let store = store.clone();
            let barrier = barrier.clone();
            let oauth_state = oauth_state.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                store.consume_at(&oauth_state, now).await
            })
        };
        let second = {
            let store = store.clone();
            let barrier = barrier.clone();
            let oauth_state = oauth_state.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                store.consume_at(&oauth_state, now).await
            })
        };

        barrier.wait().await;
        let consumed = [first.await.unwrap(), second.await.unwrap()]
            .into_iter()
            .filter(|was_consumed| *was_consumed)
            .count();

        assert_eq!(consumed, 1);
    }

    #[tokio::test]
    async fn per_session_cap_prevents_single_session_from_exhausting_provider_store() {
        let ttl = Duration::from_secs(60);
        let store = OAuthStateStore::with_session_limits(ttl, 16, 2);
        let now = Instant::now();
        let session_a = SessionId::from_bytes([1; 16]);
        let session_b = SessionId::from_bytes([2; 16]);

        let a1 = state("a-1", 1);
        let a2 = state("a-2", 2);
        let a3 = state("a-3", 3);
        let b1 = state("b-1", 4);

        store
            .store_bound_at(
                &a1.csrf_token,
                a1.clone(),
                session_a,
                new_pkce_binding().1,
                now,
            )
            .await
            .unwrap();
        store
            .store_bound_at(
                &a2.csrf_token,
                a2.clone(),
                session_a,
                new_pkce_binding().1,
                now + Duration::from_secs(10),
            )
            .await
            .unwrap();

        // Session A hits its per-session cap without evicting live states or blocking Session B.
        assert_eq!(
            store
                .store_bound_at(
                    &a3.csrf_token,
                    a3.clone(),
                    session_a,
                    new_pkce_binding().1,
                    now + Duration::from_secs(10),
                )
                .await,
            Err(OAuthStateCapacityError)
        );
        assert_eq!(
            store
                .session_pending_at(session_a, now + Duration::from_secs(10))
                .await,
            2
        );

        // Session B is unaffected and admitted cleanly.
        store
            .store_bound_at(
                &b1.csrf_token,
                b1.clone(),
                session_b,
                new_pkce_binding().1,
                now + Duration::from_secs(10),
            )
            .await
            .unwrap();
        assert_eq!(store.len_at(now + Duration::from_secs(10)).await, 3);
        assert_eq!(
            store
                .session_pending_at(session_b, now + Duration::from_secs(10))
                .await,
            1
        );

        // Consuming one of Session A's live states frees one slot immediately.
        assert!(store
            .take_at(&a1, session_a, now + Duration::from_secs(10))
            .await
            .is_some());
        assert_eq!(
            store
                .session_pending_at(session_a, now + Duration::from_secs(10))
                .await,
            1
        );
        store
            .store_bound_at(
                &a3.csrf_token,
                a3.clone(),
                session_a,
                new_pkce_binding().1,
                now + Duration::from_secs(10),
            )
            .await
            .unwrap();

        // Once entries expire, both the entry map and per-session counts clean up completely.
        let after_ttl = now + ttl + Duration::from_secs(15);
        assert_eq!(store.len_at(after_ttl).await, 0);
        assert_eq!(store.session_pending_at(session_a, after_ttl).await, 0);
        assert_eq!(store.session_pending_at(session_b, after_ttl).await, 0);
        let inner = store.inner.lock().await;
        assert!(inner.entries.is_empty());
        assert!(inner.expiry_index.is_empty());
        assert!(inner.session_counts.is_empty());
    }
}
