use crate::bounded_ttl_cache::BoundedTtlCache;
use crate::http_client::{read_body_limited, BodyReadError};
use reqwest::StatusCode;
use serde::Deserialize;
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use url::Url;
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const USER_FLAGS_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const SHORT_TTL_CACHE_TTL: Duration = Duration::from_secs(30);
const SHORT_TTL_REQUEST_TIMEOUT: Duration = Duration::from_secs(1);
const UNCACHED_REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const USER_FLAGS_CACHE_MAX_ENTRIES: usize = 10_000;
const MAX_FLAGS_RESPONSE_BYTES: usize = 64 * 1024;

pub const WEB_SEARCH_V2_RESPONSES_FEATURE_FLAG_KEY: &str = "web_search_v2_responses";
pub const PASSKEY_FIRST_ENROLLMENT_FLAG_KEY: &str = "passkey_first_enrollment";

#[derive(Debug, thiserror::Error)]
pub enum OsFlagsError {
    #[error("Invalid base URL: {0}")]
    InvalidBaseUrl(#[from] url::ParseError),

    #[error("HTTP request failed: {0}")]
    Request(#[from] reqwest::Error),

    #[error("Invalid response: {0}")]
    InvalidResponse(String),

    #[error("Service error: {status} - {message}")]
    Service { status: StatusCode, message: String },
}

#[derive(Debug, Clone, Deserialize)]
pub struct UserFlagsResponse {
    pub user_uuid: Uuid,
    pub flags: HashMap<String, bool>,
}

#[derive(Clone)]
pub struct OsFlagsClient {
    client: reqwest::Client,
    base_url: Url,
    api_key: Option<Arc<String>>,
    cache: UserFlagsCache,
    short_ttl_cache: UserFlagsCache,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct UserFlagsCacheKey {
    user_uuid: Uuid,
    keys: Option<Vec<String>>,
}

#[derive(Clone)]
struct UserFlagsCache {
    inner: Arc<Mutex<BoundedTtlCache<UserFlagsCacheKey, UserFlagsResponse>>>,
    ttl: Duration,
}

impl UserFlagsCacheKey {
    fn new(user_uuid: Uuid, keys: Option<&[&str]>) -> Self {
        Self {
            user_uuid,
            keys: normalize_keys(keys),
        }
    }
}

impl Default for UserFlagsCache {
    fn default() -> Self {
        Self::with_capacity(
            NonZeroUsize::new(USER_FLAGS_CACHE_MAX_ENTRIES).expect("cache capacity is non-zero"),
            USER_FLAGS_CACHE_TTL,
        )
    }
}

impl UserFlagsCache {
    fn with_capacity(capacity: NonZeroUsize, ttl: Duration) -> Self {
        Self {
            inner: Arc::new(Mutex::new(BoundedTtlCache::new(capacity, ttl))),
            ttl,
        }
    }

    #[cfg(test)]
    fn new(ttl: Duration) -> Self {
        Self::with_capacity(
            NonZeroUsize::new(USER_FLAGS_CACHE_MAX_ENTRIES).expect("cache capacity is non-zero"),
            ttl,
        )
    }

    fn get(&self, key: &UserFlagsCacheKey) -> Option<UserFlagsResponse> {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.get_live_at(key, Instant::now()).cloned()
    }

    fn insert(&self, key: UserFlagsCacheKey, response: UserFlagsResponse) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        inner.insert_evicting_at(key, response, Instant::now());
    }
}

impl OsFlagsClient {
    pub fn new(base_url: String, api_key: Option<String>) -> Result<Self, OsFlagsError> {
        let base_url = format!("{}/", base_url.trim_end_matches('/'));
        let base_url = Url::parse(&base_url)?;

        let client = crate::http_client::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(REQUEST_TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_max_idle_per_host(100)
            .user_agent("opensecret/os-flags-client")
            .build()?;

        Ok(Self {
            client,
            base_url,
            api_key: api_key.map(Arc::new),
            cache: UserFlagsCache::default(),
            short_ttl_cache: UserFlagsCache::with_capacity(
                NonZeroUsize::new(USER_FLAGS_CACHE_MAX_ENTRIES)
                    .expect("cache capacity is non-zero"),
                SHORT_TTL_CACHE_TTL,
            ),
        })
    }

    pub async fn get_user_flags(
        &self,
        user_uuid: Uuid,
        keys: Option<&[&str]>,
    ) -> Result<UserFlagsResponse, OsFlagsError> {
        self.get_user_flags_with_cache(user_uuid, keys, &self.cache, REQUEST_TIMEOUT)
            .await
    }

    /// Bounded admission-time lookup for Responses Web Search V2 (Exa).
    pub(crate) async fn get_web_search_v2_responses_flag(
        &self,
        user_uuid: Uuid,
    ) -> Result<Option<bool>, OsFlagsError> {
        self.get_bool_flag_short_ttl(user_uuid, WEB_SEARCH_V2_RESPONSES_FEATURE_FLAG_KEY)
            .await
    }

    /// Bounded boolean flag lookup backed by the shared 30-second cache keyed
    /// by `(user_uuid, keys)`.
    pub async fn get_bool_flag_short_ttl(
        &self,
        user_uuid: Uuid,
        key: &str,
    ) -> Result<Option<bool>, OsFlagsError> {
        let keys = [key];
        let response = self
            .get_user_flags_with_cache(
                user_uuid,
                Some(&keys),
                &self.short_ttl_cache,
                SHORT_TTL_REQUEST_TIMEOUT,
            )
            .await?;
        Ok(response.flags.get(key).copied())
    }

    /// Direct, cache-free boolean flag lookup with a bounded request timeout.
    pub async fn get_bool_flag_uncached(
        &self,
        user_uuid: Uuid,
        key: &str,
    ) -> Result<Option<bool>, OsFlagsError> {
        self.get_bool_flag_uncached_with_timeout(user_uuid, key, UNCACHED_REQUEST_TIMEOUT)
            .await
    }

    /// Direct, cache-free boolean flag lookup capped at the smaller of
    /// `max_timeout` and the default uncached request timeout.
    pub(crate) async fn get_bool_flag_uncached_with_timeout(
        &self,
        user_uuid: Uuid,
        key: &str,
        max_timeout: Duration,
    ) -> Result<Option<bool>, OsFlagsError> {
        let keys = [key];
        let timeout = max_timeout.min(UNCACHED_REQUEST_TIMEOUT);
        let response = self
            .fetch_user_flags(user_uuid, Some(&keys), timeout)
            .await?;
        Ok(response.flags.get(key).copied())
    }

    async fn fetch_user_flags(
        &self,
        user_uuid: Uuid,
        keys: Option<&[&str]>,
        request_timeout: Duration,
    ) -> Result<UserFlagsResponse, OsFlagsError> {
        if request_timeout.is_zero() {
            return Err(OsFlagsError::InvalidResponse(
                "os-flags request budget exhausted".to_owned(),
            ));
        }

        let normalized_keys = normalize_keys(keys);
        let mut url = self
            .base_url
            .join(&format!("v1/users/{}/flags", user_uuid))?;

        {
            let mut qp = url.query_pairs_mut();
            if let Some(keys) = normalized_keys.as_ref() {
                if !keys.is_empty() {
                    qp.append_pair("keys", &keys.join(","));
                }
            }
        }

        let mut req = self.client.get(url).timeout(request_timeout);
        if let Some(api_key) = &self.api_key {
            req = req.bearer_auth(api_key.as_str());
        }

        let resp = req.send().await?;
        let status = resp.status();

        if status.is_success() {
            let body = read_body_limited(resp, MAX_FLAGS_RESPONSE_BYTES)
                .await
                .map_err(|err| match err {
                    BodyReadError::Transport(e) => OsFlagsError::Request(e),
                    BodyReadError::TooLarge { max_bytes } => OsFlagsError::InvalidResponse(
                        format!("os-flags response exceeds {max_bytes} bytes"),
                    ),
                })?;
            let response = serde_json::from_slice::<UserFlagsResponse>(&body)
                .map_err(|_| OsFlagsError::InvalidResponse("invalid os-flags JSON".to_owned()))?;
            if response.user_uuid != user_uuid {
                return Err(OsFlagsError::InvalidResponse(
                    "os-flags response user_uuid did not match request".to_owned(),
                ));
            }
            Ok(response)
        } else {
            Err(OsFlagsError::Service {
                status,
                message: format!("os-flags returned HTTP {}", status.as_u16()),
            })
        }
    }

    async fn get_user_flags_with_cache(
        &self,
        user_uuid: Uuid,
        keys: Option<&[&str]>,
        cache: &UserFlagsCache,
        request_timeout: Duration,
    ) -> Result<UserFlagsResponse, OsFlagsError> {
        let cache_key = UserFlagsCacheKey::new(user_uuid, keys);
        if let Some(response) = cache.get(&cache_key) {
            return Ok(response);
        }

        let response = self
            .fetch_user_flags(user_uuid, keys, request_timeout)
            .await?;
        cache.insert(cache_key, response.clone());
        Ok(response)
    }

    pub async fn is_enabled(&self, user_uuid: Uuid, key: &str) -> Result<bool, OsFlagsError> {
        Ok(self.get_bool_flag(user_uuid, key).await?.unwrap_or(false))
    }

    pub async fn get_bool_flag(
        &self,
        user_uuid: Uuid,
        key: &str,
    ) -> Result<Option<bool>, OsFlagsError> {
        let keys = [key];
        let resp = self.get_user_flags(user_uuid, Some(&keys)).await?;
        let value = resp.flags.get(key).copied();
        tracing::debug!(enabled = ?value, "os-flags bool flag evaluated");
        Ok(value)
    }
}

impl std::fmt::Debug for OsFlagsClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OsFlagsClient")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "[REDACTED]"))
            .field("cache_ttl", &self.cache.ttl)
            .finish()
    }
}

fn normalize_keys(keys: Option<&[&str]>) -> Option<Vec<String>> {
    let mut keys = keys?
        .iter()
        .map(|key| key.trim())
        .filter(|key| !key.is_empty())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    if keys.is_empty() {
        return None;
    }

    keys.sort_unstable();
    keys.dedup();
    Some(keys)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::{Path, Query, State},
        http::StatusCode,
        response::{IntoResponse, Response},
        routing::get,
        Json, Router,
    };
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    const TEST_FLAG_KEY: &str = "test-feature";

    #[derive(Clone, Default)]
    struct FlagServerState {
        calls: Arc<AtomicUsize>,
    }

    async fn cached_flag(
        Path(user_uuid): Path<Uuid>,
        Query(query): Query<HashMap<String, String>>,
        State(state): State<FlagServerState>,
    ) -> Json<serde_json::Value> {
        assert_eq!(query.get("keys").map(String::as_str), Some(TEST_FLAG_KEY));
        let call = state.calls.fetch_add(1, Ordering::SeqCst);
        Json(json!({
            "user_uuid": user_uuid,
            "flags": { (TEST_FLAG_KEY): call > 0 }
        }))
    }

    async fn transient_flag_error(
        Path(user_uuid): Path<Uuid>,
        Query(query): Query<HashMap<String, String>>,
        State(state): State<FlagServerState>,
    ) -> Response {
        assert_eq!(query.get("keys").map(String::as_str), Some(TEST_FLAG_KEY));
        if state.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }

        Json(json!({
            "user_uuid": user_uuid,
            "flags": { (TEST_FLAG_KEY): true }
        }))
        .into_response()
    }

    async fn spawn_flag_server(
        state: FlagServerState,
        handler: axum::routing::MethodRouter<FlagServerState>,
    ) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new()
                    .route("/v1/users/:user_uuid/flags", handler)
                    .with_state(state),
            )
            .await
            .unwrap();
        });
        (format!("http://{address}"), server)
    }

    fn response(user_uuid: Uuid) -> UserFlagsResponse {
        UserFlagsResponse {
            user_uuid,
            flags: HashMap::from([("flag_a".to_string(), true)]),
        }
    }

    #[test]
    fn cache_key_normalizes_keys() {
        let user_uuid = Uuid::new_v4();
        let a = UserFlagsCacheKey::new(user_uuid, Some(&["flag_b", "flag_a", "flag_a", ""]));
        let b = UserFlagsCacheKey::new(user_uuid, Some(&["flag_a", "flag_b"]));

        assert_eq!(a, b);
    }

    #[test]
    fn cache_key_treats_empty_keys_as_all_flags() {
        let user_uuid = Uuid::new_v4();
        let a = UserFlagsCacheKey::new(user_uuid, None);
        let b = UserFlagsCacheKey::new(user_uuid, Some(&[]));
        let c = UserFlagsCacheKey::new(user_uuid, Some(&["", " "]));

        assert_eq!(a, b);
        assert_eq!(b, c);
    }

    #[tokio::test]
    async fn cache_entries_expire() {
        let cache = UserFlagsCache::new(Duration::from_millis(5));
        let user_uuid = Uuid::new_v4();
        let key = UserFlagsCacheKey::new(user_uuid, Some(&["flag_a"]));

        cache.insert(key.clone(), response(user_uuid));
        assert!(cache.get(&key).is_some());

        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(cache.get(&key).is_none());
    }

    #[test]
    fn cache_is_bounded_and_evicts_oldest() {
        let cache =
            UserFlagsCache::with_capacity(NonZeroUsize::new(2).unwrap(), Duration::from_secs(60));
        let u1 = Uuid::new_v4();
        let u2 = Uuid::new_v4();
        let u3 = Uuid::new_v4();
        let k1 = UserFlagsCacheKey::new(u1, Some(&["flag_a"]));
        let k2 = UserFlagsCacheKey::new(u2, Some(&["flag_a"]));
        let k3 = UserFlagsCacheKey::new(u3, Some(&["flag_a"]));

        cache.insert(k1.clone(), response(u1));
        cache.insert(k2.clone(), response(u2));
        cache.insert(k3.clone(), response(u3));

        assert_eq!(cache.inner.lock().unwrap().len(), 2);
        assert!(cache.get(&k1).is_none());
        assert!(cache.get(&k2).is_some());
        assert!(cache.get(&k3).is_some());
    }

    #[tokio::test]
    async fn client_refuses_redirects_and_oversized_responses() {
        use axum::http::header;

        let test_user = Uuid::new_v4();
        let valid_flags =
            format!(r#"{{"user_uuid":"{test_user}","flags":{{"{TEST_FLAG_KEY}":true}}}}"#);
        let padded_valid_flags = format!(
            "{}{}",
            " ".repeat(MAX_FLAGS_RESPONSE_BYTES + 1 - valid_flags.len()),
            valid_flags
        );
        assert!(padded_valid_flags.len() > MAX_FLAGS_RESPONSE_BYTES);
        assert!(serde_json::from_str::<UserFlagsResponse>(&padded_valid_flags).is_ok());

        let redirect_target_hits = Arc::new(AtomicUsize::new(0));
        let hits = redirect_target_hits.clone();
        let app = Router::new()
            .route(
                "/v1/users/:user_uuid/flags",
                get(move |Path(user_uuid): Path<Uuid>| {
                    let padded_valid_flags = padded_valid_flags.clone();
                    async move {
                        if user_uuid.is_nil() {
                            (
                                StatusCode::FOUND,
                                [(header::LOCATION, "/stolen")],
                                "secret-upstream-redirect-detail",
                            )
                                .into_response()
                        } else if user_uuid == Uuid::max() {
                            (
                                StatusCode::INTERNAL_SERVER_ERROR,
                                "secret-upstream-500-detail",
                            )
                                .into_response()
                        } else {
                            (StatusCode::OK, padded_valid_flags).into_response()
                        }
                    }
                }),
            )
            .route(
                "/stolen",
                get(move || {
                    hits.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::OK }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client =
            OsFlagsClient::new(format!("http://{address}"), Some("secret-key".into())).unwrap();

        let redirect_err = client
            .get_user_flags(Uuid::nil(), Some(&[TEST_FLAG_KEY]))
            .await
            .unwrap_err();
        assert!(
            matches!(
                &redirect_err,
                OsFlagsError::Service {
                    status: StatusCode::FOUND,
                    message,
                } if !message.contains("secret-upstream-redirect-detail")
            ),
            "expected redacted 302 service error, got {redirect_err:?}"
        );
        assert_eq!(redirect_target_hits.load(Ordering::SeqCst), 0);

        let server_err = client
            .get_user_flags(Uuid::max(), Some(&[TEST_FLAG_KEY]))
            .await
            .unwrap_err();
        assert!(
            matches!(
                &server_err,
                OsFlagsError::Service {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    message,
                } if message.contains("500") && !message.contains("secret-upstream-500-detail")
            ),
            "expected redacted 500 service error, got {server_err:?}"
        );

        let big_err = client
            .get_user_flags(test_user, Some(&[TEST_FLAG_KEY]))
            .await
            .unwrap_err();
        assert!(
            matches!(&big_err, OsFlagsError::InvalidResponse(msg) if msg.contains("exceeds")),
            "expected size-limit error, got {big_err:?}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn flag_is_cached_by_user_including_false() {
        let state = FlagServerState::default();
        let calls = state.calls.clone();
        let (base_url, server) = spawn_flag_server(state, get(cached_flag)).await;
        let client = OsFlagsClient::new(base_url, None).unwrap();
        let first_user = Uuid::new_v4();
        let second_user = Uuid::new_v4();

        assert_eq!(
            client
                .get_bool_flag(first_user, TEST_FLAG_KEY)
                .await
                .unwrap(),
            Some(false)
        );
        assert_eq!(
            client
                .get_bool_flag(first_user, TEST_FLAG_KEY)
                .await
                .unwrap(),
            Some(false)
        );
        assert_eq!(
            client
                .get_bool_flag(second_user, TEST_FLAG_KEY)
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn flag_errors_are_not_cached() {
        let state = FlagServerState::default();
        let calls = state.calls.clone();
        let (base_url, server) = spawn_flag_server(state, get(transient_flag_error)).await;
        let client = OsFlagsClient::new(base_url, None).unwrap();
        let user_uuid = Uuid::new_v4();

        assert!(client
            .get_bool_flag(user_uuid, TEST_FLAG_KEY)
            .await
            .is_err());
        assert_eq!(
            client
                .get_bool_flag(user_uuid, TEST_FLAG_KEY)
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn web_search_v2_responses_flag_uses_dedicated_cache() {
        async fn v2_flag_handler(
            Path(user_uuid): Path<Uuid>,
            Query(query): Query<HashMap<String, String>>,
            State(state): State<FlagServerState>,
        ) -> Json<serde_json::Value> {
            state.calls.fetch_add(1, Ordering::SeqCst);
            assert_eq!(
                query.get("keys").map(String::as_str),
                Some(WEB_SEARCH_V2_RESPONSES_FEATURE_FLAG_KEY)
            );
            Json(json!({
                "user_uuid": user_uuid,
                "flags": { (WEB_SEARCH_V2_RESPONSES_FEATURE_FLAG_KEY): true }
            }))
        }

        let state = FlagServerState::default();
        let calls = state.calls.clone();
        let (base_url, server) = spawn_flag_server(state, get(v2_flag_handler)).await;
        let client = OsFlagsClient::new(base_url, None).unwrap();
        let user_uuid = Uuid::new_v4();

        assert_eq!(
            client
                .get_web_search_v2_responses_flag(user_uuid)
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(
            client
                .get_web_search_v2_responses_flag(user_uuid)
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn short_ttl_cache_separates_keys_and_caches_false() {
        async fn multi_key_handler(
            Path(user_uuid): Path<Uuid>,
            Query(query): Query<HashMap<String, String>>,
            State(state): State<FlagServerState>,
        ) -> Json<serde_json::Value> {
            state.calls.fetch_add(1, Ordering::SeqCst);
            let key = query.get("keys").cloned().unwrap_or_default();
            let value = key == WEB_SEARCH_V2_RESPONSES_FEATURE_FLAG_KEY;
            Json(json!({
                "user_uuid": user_uuid,
                "flags": { key: value }
            }))
        }

        let state = FlagServerState::default();
        let calls = state.calls.clone();
        let (base_url, server) = spawn_flag_server(state, get(multi_key_handler)).await;
        let client = OsFlagsClient::new(base_url, None).unwrap();
        let user_uuid = Uuid::new_v4();

        assert_eq!(
            client
                .get_web_search_v2_responses_flag(user_uuid)
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(
            client
                .get_bool_flag_short_ttl(user_uuid, PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
                .await
                .unwrap(),
            Some(false)
        );
        // Repeated lookups for both keys stay cached.
        assert_eq!(
            client
                .get_web_search_v2_responses_flag(user_uuid)
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(
            client
                .get_bool_flag_short_ttl(user_uuid, PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
                .await
                .unwrap(),
            Some(false)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        server.abort();
    }

    #[tokio::test]
    async fn uncached_lookup_bypasses_all_caches_and_honors_timeout() {
        async fn flipping_handler(
            Path(user_uuid): Path<Uuid>,
            State(state): State<FlagServerState>,
        ) -> Json<serde_json::Value> {
            let call = state.calls.fetch_add(1, Ordering::SeqCst);
            Json(json!({
                "user_uuid": user_uuid,
                "flags": { (PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): call % 2 == 0 }
            }))
        }

        let state = FlagServerState::default();
        let calls = state.calls.clone();
        let (base_url, server) = spawn_flag_server(state, get(flipping_handler)).await;
        let client = OsFlagsClient::new(base_url, None).unwrap();
        let user_uuid = Uuid::new_v4();

        // Populate both caches first; uncached lookup must not read them.
        assert_eq!(
            client
                .get_bool_flag_short_ttl(user_uuid, PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(
            client
                .get_bool_flag_uncached(user_uuid, PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
                .await
                .unwrap(),
            Some(false)
        );
        assert_eq!(
            client
                .get_bool_flag_uncached(user_uuid, PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
                .await
                .unwrap(),
            Some(true)
        );
        // Short-TTL cache entry from the first call was not overwritten by uncached lookups.
        assert_eq!(
            client
                .get_bool_flag_short_ttl(user_uuid, PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);

        let zero_budget_err = client
            .get_bool_flag_uncached_with_timeout(
                user_uuid,
                PASSKEY_FIRST_ENROLLMENT_FLAG_KEY,
                Duration::ZERO,
            )
            .await
            .unwrap_err();
        assert!(matches!(zero_budget_err, OsFlagsError::InvalidResponse(_)));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[tokio::test]
    async fn mismatched_response_user_uuid_fails_closed_and_is_never_cached() {
        async fn mismatch_then_valid(
            Path(user_uuid): Path<Uuid>,
            State(state): State<FlagServerState>,
        ) -> Json<serde_json::Value> {
            let call = state.calls.fetch_add(1, Ordering::SeqCst);
            let reported_uuid = if call < 3 { Uuid::new_v4() } else { user_uuid };
            Json(json!({
                "user_uuid": reported_uuid,
                "flags": { (PASSKEY_FIRST_ENROLLMENT_FLAG_KEY): true }
            }))
        }

        let state = FlagServerState::default();
        let calls = state.calls.clone();
        let (base_url, server) = spawn_flag_server(state, get(mismatch_then_valid)).await;
        let client = OsFlagsClient::new(base_url, None).unwrap();
        let user_uuid = Uuid::new_v4();

        // All three lookup paths reject mismatched user_uuid fail-closed without caching.
        let err_default = client
            .get_user_flags(user_uuid, Some(&[PASSKEY_FIRST_ENROLLMENT_FLAG_KEY]))
            .await
            .unwrap_err();
        assert!(matches!(err_default, OsFlagsError::InvalidResponse(_)));

        let err_short = client
            .get_bool_flag_short_ttl(user_uuid, PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
            .await
            .unwrap_err();
        assert!(matches!(err_short, OsFlagsError::InvalidResponse(_)));

        let err_uncached = client
            .get_bool_flag_uncached(user_uuid, PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
            .await
            .unwrap_err();
        assert!(matches!(err_uncached, OsFlagsError::InvalidResponse(_)));

        // Because mismatched responses were not cached, a subsequent matching response succeeds.
        assert_eq!(
            client
                .get_bool_flag_short_ttl(user_uuid, PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
                .await
                .unwrap(),
            Some(true)
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        server.abort();
    }
}
