use serde::{Deserialize, Serialize};
use std::future::Future;
use std::io::{Read, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, RwLock};
use vsock::{VsockAddr, VsockStream};

pub(crate) const PARENT_CID: u32 = 3;
pub(crate) const CREDENTIAL_REQUESTER_PORT: u32 = 8003;
pub(crate) const MAX_VSOCK_RESPONSE_BYTES: u64 = 256 * 1024;
const VSOCK_SOCKET_TIMEOUT: Duration = Duration::from_secs(10);
const VSOCK_FETCH_TIMEOUT: Duration = Duration::from_secs(15);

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

    #[error("Timed out waiting for credentials")]
    Timeout,

    #[error("VSOCK response exceeded {max_bytes} bytes")]
    ResponseTooLarge { max_bytes: u64 },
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
    last_refresh_attempt: Arc<RwLock<Option<Instant>>>,
}

impl AwsCredentialManager {
    pub fn new() -> Self {
        Self {
            credentials: Arc::new(RwLock::new(None)),
            refresh_lock: Arc::new(Mutex::new(())),
            last_refresh_attempt: Arc::new(RwLock::new(None)),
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
    }

    /// Returns cached credentials if fresher than `max_age`, otherwise performs
    /// a single-flight non-blocking vsock refresh (M-18).
    pub async fn get_or_refresh_credentials(
        &self,
        max_age: Duration,
    ) -> Result<AwsCredentials, AwsCredentialError> {
        self.get_or_refresh_with(max_age, Self::fetch_credentials_from_vsock)
            .await
    }

    pub(crate) async fn get_or_refresh_with<F, Fut>(
        &self,
        max_age: Duration,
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

        *self.last_refresh_attempt.write().await = Some(Instant::now());
        let creds = fetcher().await?;
        self.set_credentials(creds.clone()).await;
        Ok(creds)
    }

    /// Forces a single-flight credential refresh after an AWS authentication or
    /// expired-token failure, coalescing concurrent callers and rate-limiting
    /// repeated vsock probes to at most once per `min_interval` (M-18).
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

        // Back off repeated failed refresh attempts to avoid storming vsock.
        if let Some(last_attempt) = *self.last_refresh_attempt.read().await {
            if last_attempt.elapsed() < min_interval {
                return self
                    .get_credentials()
                    .await
                    .ok_or(AwsCredentialError::Authentication);
            }
        }

        *self.last_refresh_attempt.write().await = Some(Instant::now());
        let creds = fetcher().await?;
        self.set_credentials(creds.clone()).await;
        Ok(creds)
    }

    pub async fn fetch_credentials(&self) -> Result<AwsCredentials, AwsCredentialError> {
        let _refresh_guard = self.refresh_lock.lock().await;
        *self.last_refresh_attempt.write().await = Some(Instant::now());
        let creds = Self::fetch_credentials_from_vsock().await?;
        self.set_credentials(creds.clone()).await;
        Ok(creds)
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
        // Offload blocking vsock I/O off Tokio async workers with an explicit
        // timeout so a stalled parent host never stalls request handling (M-18).
        tokio::time::timeout(
            VSOCK_FETCH_TIMEOUT,
            tokio::task::spawn_blocking(Self::fetch_credentials_from_vsock_blocking),
        )
        .await
        .map_err(|_| AwsCredentialError::Timeout)?
        .map_err(|e| AwsCredentialError::Io(std::io::Error::other(e.to_string())))?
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
                mgr.get_or_refresh_with(Duration::from_secs(60), || async move {
                    count.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Ok(sample_creds("token-1"))
                })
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
            .get_or_refresh_with(Duration::from_secs(60), || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(sample_creds("token-2"))
            })
            .await
            .expect("cache hit");
        assert_eq!(cached.token, "token-1");
        assert_eq!(fetches.load(Ordering::SeqCst), 1);

        // Expired cache triggers refresh.
        let refreshed = manager
            .get_or_refresh_with(Duration::ZERO, || async {
                fetches.fetch_add(1, Ordering::SeqCst);
                Ok(sample_creds("token-2"))
            })
            .await
            .expect("expired refresh");
        assert_eq!(refreshed.token, "token-2");
        assert_eq!(fetches.load(Ordering::SeqCst), 2);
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
