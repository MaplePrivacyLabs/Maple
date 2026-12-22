use serde::{Deserialize, Serialize};
use std::future::Future;
use std::io::{Read, Write};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock, Semaphore};
use vsock::{VsockAddr, VsockStream};

pub(crate) const PARENT_CID: u32 = 3;
pub(crate) const CREDENTIAL_REQUESTER_PORT: u32 = 8003;
pub(crate) const MAX_VSOCK_RESPONSE_BYTES: u64 = 256 * 1024;
const VSOCK_SOCKET_TIMEOUT: Duration = Duration::from_secs(10);
const VSOCK_FETCH_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_FAILURE_COOLDOWN: Duration = Duration::from_secs(5);

static VSOCK_FETCH_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(1)));

pub(crate) fn set_vsock_timeouts(
    stream: &VsockStream,
    timeout: Duration,
) -> Result<(), AwsCredentialError> {
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(())
}

pub(crate) fn read_vsock_response_string_limited(
    stream: &mut VsockStream,
    max_bytes: u64,
) -> Result<String, AwsCredentialError> {
    let mut limited = (&mut *stream).take(max_bytes.saturating_add(1));
    let mut response = String::new();
    limited.read_to_string(&mut response)?;

    if limited.limit() == 0 {
        return Err(AwsCredentialError::ResponseTooLarge { max_bytes });
    }

    Ok(response)
}

#[derive(Clone, Deserialize, Serialize)]
pub struct AwsCredentials {
    #[serde(rename = "AccessKeyId")]
    pub access_key_id: String,
    #[serde(rename = "SecretAccessKey")]
    pub secret_access_key: String,
    #[serde(rename = "Token")]
    pub token: String,
    #[serde(rename = "Region")]
    pub region: String,
}

impl std::fmt::Debug for AwsCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AwsCredentials")
            .field("access_key_id", &"[redacted]")
            .field("secret_access_key", &"[redacted]")
            .field("token", &"[redacted]")
            .field("region", &self.region)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EnclaveRequest {
    pub request_type: String,
    pub key_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ParentResponse {
    pub response_type: String,
    pub response_value: serde_json::Value,
}

#[derive(Debug, thiserror::Error)]
pub enum AwsCredentialError {
    #[error("IO error: {0}")]
    Io(#[from] std::io::Error),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("Authentication error")]
    Authentication,

    #[error("Credential refresh skipped during failure cooldown")]
    RefreshCooldown,

    #[error("Timed out waiting for credentials")]
    Timeout,

    #[error("VSOCK response exceeded {max_bytes} bytes")]
    ResponseTooLarge { max_bytes: u64 },
}

impl AwsCredentialError {
    /// Fixed error category safe for operational logs without echoing malformed
    /// JSON or response payloads.
    pub fn category(&self) -> &'static str {
        match self {
            Self::Io(_) => "io",
            Self::Json(_) => "json",
            Self::Authentication => "authentication",
            Self::RefreshCooldown => "refresh_cooldown",
            Self::Timeout => "timeout",
            Self::ResponseTooLarge { .. } => "response_too_large",
        }
    }
}

#[derive(Clone)]
struct CachedCredentials {
    credentials: AwsCredentials,
    fetched_at: Instant,
}

#[derive(Clone, Default)]
pub struct AwsCredentialManager {
    credentials: Arc<RwLock<Option<CachedCredentials>>>,
    refresh_lock: Arc<Mutex<()>>,
    last_refresh_failure: Arc<RwLock<Option<Instant>>>,
}

impl AwsCredentialManager {
    pub fn new() -> Self {
        Self {
            credentials: Arc::new(RwLock::new(None)),
            refresh_lock: Arc::new(Mutex::new(())),
            last_refresh_failure: Arc::new(RwLock::new(None)),
        }
    }

    pub async fn get_credentials(&self) -> Option<AwsCredentials> {
        let creds = self.credentials.read().await;
        creds.as_ref().map(|entry| entry.credentials.clone())
    }

    pub async fn set_credentials(&self, credentials: AwsCredentials) {
        let mut creds = self.credentials.write().await;
        *creds = Some(CachedCredentials {
            credentials,
            fetched_at: Instant::now(),
        });
        *self.last_refresh_failure.write().await = None;
    }

    /// Returns cached credentials if fresher than `max_age`, otherwise performs
    /// a single-flight non-blocking vsock refresh with completion-stamped
    /// failure coalescing (M-18).
    pub async fn get_or_refresh_credentials(
        &self,
        max_age: Duration,
    ) -> Result<AwsCredentials, AwsCredentialError> {
        self.get_or_refresh_with(
            max_age,
            DEFAULT_FAILURE_COOLDOWN,
            Self::fetch_credentials_from_vsock,
        )
        .await
    }

    pub(crate) async fn get_or_refresh_with<F, Fut>(
        &self,
        max_age: Duration,
        failure_cooldown: Duration,
        fetcher: F,
    ) -> Result<AwsCredentials, AwsCredentialError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<AwsCredentials, AwsCredentialError>>,
    {
        {
            let creds = self.credentials.read().await;
            if let Some(entry) = creds.as_ref() {
                if entry.fetched_at.elapsed() < max_age {
                    return Ok(entry.credentials.clone());
                }
            }
        }

        let _refresh_guard = self.refresh_lock.lock().await;
        {
            let creds = self.credentials.read().await;
            if let Some(entry) = creds.as_ref() {
                if entry.fetched_at.elapsed() < max_age {
                    return Ok(entry.credentials.clone());
                }
            }
        }

        // Coalesce concurrent waiters after a recent refresh failure so an
        // unreachable parent host does not trigger sequential vsock stalls.
        if let Some(failed_at) = *self.last_refresh_failure.read().await {
            if failed_at.elapsed() < failure_cooldown {
                return Err(AwsCredentialError::RefreshCooldown);
            }
        }

        match fetcher().await {
            Ok(creds) => {
                self.set_credentials(creds.clone()).await;
                Ok(creds)
            }
            Err(err) => {
                *self.last_refresh_failure.write().await = Some(Instant::now());
                Err(err)
            }
        }
    }

    /// Forces a single-flight credential refresh after an AWS authentication or
    /// expired-token failure, coalescing both successful and failed concurrent
    /// refreshes with a completion-stamped `min_interval` cooldown (M-18).
    pub async fn force_refresh_credentials(
        &self,
        min_interval: Duration,
    ) -> Result<AwsCredentials, AwsCredentialError> {
        self.force_refresh_with(min_interval, Self::fetch_credentials_from_vsock)
            .await
    }

    pub(crate) async fn force_refresh_with<F, Fut>(
        &self,
        min_interval: Duration,
        fetcher: F,
    ) -> Result<AwsCredentials, AwsCredentialError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<AwsCredentials, AwsCredentialError>>,
    {
        let _refresh_guard = self.refresh_lock.lock().await;

        // If another task just fetched fresh credentials within `min_interval`,
        // return them immediately instead of repeating the vsock round-trip.
        {
            let creds = self.credentials.read().await;
            if let Some(entry) = creds.as_ref() {
                if entry.fetched_at.elapsed() < min_interval {
                    return Ok(entry.credentials.clone());
                }
            }
        }

        // Back off repeated failed refresh attempts measured from completion so
        // slow failures cannot bypass cooldown, and never hand back rejected
        // stale credentials as `Ok`.
        if let Some(failed_at) = *self.last_refresh_failure.read().await {
            if failed_at.elapsed() < min_interval {
                return Err(AwsCredentialError::RefreshCooldown);
            }
        }

        match fetcher().await {
            Ok(creds) => {
                self.set_credentials(creds.clone()).await;
                Ok(creds)
            }
            Err(err) => {
                *self.last_refresh_failure.write().await = Some(Instant::now());
                Err(err)
            }
        }
    }

    pub async fn fetch_credentials(&self) -> Result<AwsCredentials, AwsCredentialError> {
        let _refresh_guard = self.refresh_lock.lock().await;
        match Self::fetch_credentials_from_vsock().await {
            Ok(creds) => {
                self.set_credentials(creds.clone()).await;
                Ok(creds)
            }
            Err(err) => {
                *self.last_refresh_failure.write().await = Some(Instant::now());
                Err(err)
            }
        }
    }

    fn fetch_credentials_from_vsock_blocking() -> Result<AwsCredentials, AwsCredentialError> {
        let cid = PARENT_CID;
        let port = CREDENTIAL_REQUESTER_PORT;

        let sock_addr = VsockAddr::new(cid, port);
        let mut stream = VsockStream::connect(&sock_addr)?;
        set_vsock_timeouts(&stream, VSOCK_SOCKET_TIMEOUT)?;

        let request = EnclaveRequest {
            request_type: "credentials".to_string(),
            key_name: None,
        };
        let request_json = serde_json::to_string(&request)?;
        stream.write_all(request_json.as_bytes())?;

        let response = read_vsock_response_string_limited(&mut stream, MAX_VSOCK_RESPONSE_BYTES)?;

        let parent_response: ParentResponse = serde_json::from_str(&response)?;
        if parent_response.response_type == "credentials" {
            let creds: AwsCredentials = serde_json::from_value(parent_response.response_value)?;
            Ok(creds)
        } else {
            Err(AwsCredentialError::Authentication)
        }
    }

    async fn fetch_credentials_from_vsock() -> Result<AwsCredentials, AwsCredentialError> {
        // Offload blocking vsock I/O off Tokio async workers with a single
        // deadline across permit acquisition and blocking work. Moving the
        // permit into `spawn_blocking` ensures a timed-out call cannot overlap
        // new blocking threads while it finishes exiting (M-18).
        let deadline = tokio::time::Instant::now() + VSOCK_FETCH_TIMEOUT;
        let permit = tokio::time::timeout_at(
            deadline,
            Arc::clone(&*VSOCK_FETCH_SEMAPHORE).acquire_owned(),
        )
        .await
        .map_err(|_| AwsCredentialError::Timeout)?
        .map_err(|_| AwsCredentialError::Timeout)?;

        tokio::time::timeout_at(
            deadline,
            tokio::task::spawn_blocking(move || {
                let result = Self::fetch_credentials_from_vsock_blocking();
                drop(permit);
                result
            }),
        )
        .await
        .map_err(|_| AwsCredentialError::Timeout)?
        .map_err(|e| AwsCredentialError::Io(std::io::Error::other(e.to_string())))?
    }

    #[cfg(test)]
    pub(crate) async fn backdate_credentials_for_test(&self, age: Duration) {
        if let Some(entry) = self.credentials.write().await.as_mut() {
            entry.fetched_at = Instant::now() - age;
        }
    }

    #[cfg(test)]
    pub(crate) async fn record_refresh_failure_for_test(&self) {
        *self.last_refresh_failure.write().await = Some(Instant::now());
    }

    pub async fn wait_for_credentials(&self) -> AwsCredentials {
        tracing::info!("Waiting for initial AWS credentials");
        let max_retries = 12; // 1 minute total with 5s delay
        let mut attempts = 0;

        loop {
            match self.fetch_credentials().await {
                Ok(c) => return c,
                Err(e) => {
                    attempts += 1;
                    if attempts >= max_retries {
                        tracing::error!(
                            "Failed to get credentials after {} attempts, giving up",
                            max_retries
                        );
                        panic!("Could not obtain AWS credentials after maximum retries");
                    }
                    tracing::error!("Failed to refresh AWS credentials: {:?}", e);
                    tracing::info!(
                        "Retrying in 5 seconds... (attempt {}/{})",
                        attempts,
                        max_retries
                    );
                    tokio::time::sleep(Duration::from_secs(5)).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample_creds(token: &str) -> AwsCredentials {
        AwsCredentials {
            access_key_id: "access-key-id-value".to_string(),
            secret_access_key: "secret-access-key-value".to_string(),
            token: token.to_string(),
            region: "us-east-2".to_string(),
        }
    }

    #[test]
    fn aws_credentials_debug_output_redacts_secrets() {
        let credentials = sample_creds("session-token-value");

        let debug = format!("{credentials:?}");

        assert!(debug.starts_with("AwsCredentials"));
        assert!(debug.contains("us-east-2"));
        for secret in [
            "access-key-id-value",
            "secret-access-key-value",
            "session-token-value",
        ] {
            assert!(!debug.contains(secret), "{secret} leaked into {debug}");
        }
    }

    #[tokio::test]
    async fn get_or_refresh_uses_fresh_cache_and_coalesces_concurrent_refreshes() {
        let manager = AwsCredentialManager::new();
        let fetches = Arc::new(AtomicUsize::new(0));

        // Concurrent cold misses coalesce into one fetch.
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let mgr = manager.clone();
            let count = Arc::clone(&fetches);
            tasks.push(tokio::spawn(async move {
                mgr.get_or_refresh_with(
                    Duration::from_secs(60),
                    Duration::from_secs(5),
                    || async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(20)).await;
                        Ok(sample_creds("token-1"))
                    },
                )
                .await
            }));
        }
        for task in tasks {
            let creds = task.await.unwrap().expect("coalesced fetch should succeed");
            assert_eq!(creds.token, "token-1");
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // Fresh cache hit skips fetcher.
        let cached = manager
            .get_or_refresh_with(Duration::from_secs(60), Duration::from_secs(5), || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(sample_creds("token-2"))
            })
            .await
            .expect("cache hit");
        assert_eq!(cached.token, "token-1");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // Expired cache triggers refresh.
        let refreshed = manager
            .get_or_refresh_with(Duration::ZERO, Duration::from_secs(5), || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(sample_creds("token-2"))
            })
            .await
            .expect("expired refresh");
        assert_eq!(refreshed.token, "token-2");
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_failed_refreshes_coalesce_with_completion_stamped_cooldown() {
        let manager = AwsCredentialManager::new();
        manager.set_credentials(sample_creds("stale-token")).await;
        manager
            .credentials
            .write()
            .await
            .as_mut()
            .unwrap()
            .fetched_at = Instant::now() - Duration::from_secs(60);

        let fetches = Arc::new(AtomicUsize::new(0));
        let mut tasks = Vec::new();
        // Failure takes 40ms > 30ms cooldown: completion-stamped cooldown must
        // still suppress every concurrent waiter instead of letting them retry.
        for _ in 0..8 {
            let mgr = manager.clone();
            let count = Arc::clone(&fetches);
            tasks.push(tokio::spawn(async move {
                mgr.get_or_refresh_with(
                    Duration::from_secs(10),
                    Duration::from_millis(30),
                    || async move {
                        count.fetch_add(1, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(40)).await;
                        Err(AwsCredentialError::Timeout)
                    },
                )
                .await
            }));
        }
        let mut timeout_errors = 0;
        let mut cooldown_errors = 0;
        for task in tasks {
            let err = task
                .await
                .unwrap()
                .expect_err("all concurrent waiters must observe failure");
            match err {
                AwsCredentialError::Timeout => timeout_errors += 1,
                AwsCredentialError::RefreshCooldown => {
                    assert_eq!(err.category(), "refresh_cooldown");
                    cooldown_errors += 1;
                }
                other => panic!("unexpected error variant during failure cooldown: {other:?}"),
            }
        }
        assert_eq!(timeout_errors, 1);
        assert_eq!(cooldown_errors, 7);
        assert_eq!(
            fetches.load(Ordering::SeqCst),
            1,
            "all concurrent waiters must coalesce on the single failed refresh"
        );

        // Forced refresh during failure cooldown must also return RefreshCooldown (never stale Ok or Authentication).
        let forced = manager
            .force_refresh_with(Duration::from_secs(5), || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(sample_creds("should-not-run"))
            })
            .await
            .expect_err("forced refresh during cooldown must fail");
        assert!(matches!(forced, AwsCredentialError::RefreshCooldown));
        assert_eq!(forced.category(), "refresh_cooldown");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn force_refresh_respects_min_interval_and_refreshes_stale_creds() {
        let manager = AwsCredentialManager::new();
        manager.set_credentials(sample_creds("stale-token")).await;
        // Backdate cached entry so it is eligible for immediate force-refresh.
        manager
            .credentials
            .write()
            .await
            .as_mut()
            .unwrap()
            .fetched_at = Instant::now() - Duration::from_secs(30);

        let fetches = Arc::new(AtomicUsize::new(0));
        let fresh = manager
            .force_refresh_with(Duration::from_secs(5), || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(sample_creds("fresh-token"))
            })
            .await
            .expect("force refresh should fetch");
        assert_eq!(fresh.token, "fresh-token");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // Immediate second force_refresh within min_interval reuses the just-fetched token.
        let reused = manager
            .force_refresh_with(Duration::from_secs(5), || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(sample_creds("should-not-fetch"))
            })
            .await
            .expect("within min_interval should reuse fresh token");
        assert_eq!(reused.token, "fresh-token");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
    }
}
