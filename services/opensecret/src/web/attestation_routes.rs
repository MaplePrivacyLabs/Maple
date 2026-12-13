use crate::{encrypt::generate_random, ApiError, AppMode, AppState};
use aws_nitro_enclaves_nsm_api::{
    api::{Request, Response},
    driver::{nsm_exit, nsm_init, nsm_process_request},
};
use axum::{extract::State, routing::get, Json};
use axum::{http::StatusCode, Router};
use base64::{engine::general_purpose, Engine as _};
use chrono::{Duration, Utc};
use secp256k1::{PublicKey, Secp256k1, SecretKey};
use serde::Serialize;
use serde_bytes::ByteBuf;
use serde_cbor::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration as StdDuration;
use tokio::{sync::Semaphore, task};
use tracing::error;
use yasna::models::ObjectIdentifier;
use yasna::{construct_der, Tag};

const MAX_ATTESTATION_NONCE_BYTES: usize = 512;

#[derive(Serialize)]
struct AttestationResponse {
    attestation_document: String,
}

/// The public attestation document.
///
/// This is not a transport: it establishes no session and attests no key. It
/// lets anyone fetch a fresh document for a nonce they chose and inspect the
/// enclave's measurements, as the apps' verification page and deployment
/// checks do. A Transport V2 session carries its own attestation, bound to
/// its handshake, in the `POST /v2/session` or `POST /v3/session` response.
pub fn router(app_state: Arc<AppState>) -> Router<()> {
    Router::new()
        .route("/attestation/:nonce", get(get_attestation))
        .with_state(app_state)
}

fn validate_attestation_nonce(nonce: &str) -> Result<(), ApiError> {
    if nonce.len() > MAX_ATTESTATION_NONCE_BYTES {
        return Err(ApiError::BadRequest);
    }
    Ok(())
}

async fn get_attestation(
    State(data): State<Arc<AppState>>,
    axum::extract::Path(nonce): axum::extract::Path<String>,
) -> Result<(StatusCode, Json<AttestationResponse>), ApiError> {
    validate_attestation_nonce(&nonce)?;

    let request = Request::Attestation {
        user_data: None,
        public_key: None,
        nonce: Some(ByteBuf::from(nonce.into_bytes())),
    };

    let document = generate_attestation_document(data, NsmLane::PublicAttestation, request).await?;
    Ok(attestation_response(document))
}

/// Separate NSM admission lanes so unauthenticated `GET /attestation/:nonce`
/// traffic cannot exhaust `POST /v2/session` NSM permits. Total concurrent
/// blocking NSM calls stay capped at 4 (`1 + 3`), matching the previous ceiling.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NsmLane {
    PublicAttestation,
    SessionHandshake,
}

const MAX_PUBLIC_NSM_IN_FLIGHT: usize = 1;
const MAX_PUBLIC_NSM_WAITERS: usize = 16;
const PUBLIC_NSM_ACQUIRE_TIMEOUT: StdDuration = StdDuration::from_secs(2);

const MAX_SESSION_NSM_IN_FLIGHT: usize = 3;
const MAX_SESSION_NSM_WAITERS: usize = 128;
const SESSION_NSM_ACQUIRE_TIMEOUT: StdDuration = StdDuration::from_secs(5);

struct NsmGate {
    in_flight: Arc<Semaphore>,
    queue: Arc<Semaphore>,
    acquire_timeout: StdDuration,
}

impl NsmGate {
    fn new(in_flight: usize, max_waiters: usize, acquire_timeout: StdDuration) -> Self {
        Self {
            in_flight: Arc::new(Semaphore::new(in_flight)),
            queue: Arc::new(Semaphore::new(in_flight + max_waiters)),
            acquire_timeout,
        }
    }

    /// Bounds both concurrent blocking NSM calls and queued waiters. Permits
    /// are moved into the blocking closure, so a cancelled caller cannot
    /// release capacity while its kernel ioctl is still running.
    async fn run_blocking<T, F>(&self, operation: F) -> Result<T, ApiError>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let queue_permit = Arc::clone(&self.queue)
            .try_acquire_owned()
            .map_err(|_| ApiError::ServiceUnavailable)?;
        let in_flight_permit = tokio::time::timeout(
            self.acquire_timeout,
            Arc::clone(&self.in_flight).acquire_owned(),
        )
        .await
        .map_err(|_| ApiError::ServiceUnavailable)?
        .map_err(|_| {
            error!("NSM request permit semaphore is closed");
            ApiError::InternalServerError
        })?;
        task::spawn_blocking(move || {
            let result = operation();
            drop(in_flight_permit);
            drop(queue_permit);
            result
        })
        .await
        .map_err(|join_error| {
            error!("NSM blocking task did not complete: {join_error}");
            ApiError::InternalServerError
        })
    }
}

static PUBLIC_NSM_GATE: LazyLock<NsmGate> = LazyLock::new(|| {
    NsmGate::new(
        MAX_PUBLIC_NSM_IN_FLIGHT,
        MAX_PUBLIC_NSM_WAITERS,
        PUBLIC_NSM_ACQUIRE_TIMEOUT,
    )
});
static SESSION_NSM_GATE: LazyLock<NsmGate> = LazyLock::new(|| {
    NsmGate::new(
        MAX_SESSION_NSM_IN_FLIGHT,
        MAX_SESSION_NSM_WAITERS,
        SESSION_NSM_ACQUIRE_TIMEOUT,
    )
});

pub(crate) async fn generate_attestation_document(
    data: Arc<AppState>,
    lane: NsmLane,
    request: Request,
) -> Result<Vec<u8>, ApiError> {
    match data.app_mode {
        AppMode::Local => generate_mock_attestation_document(data, request).await,
        _ => run_nsm_blocking(lane, move || generate_real_attestation_document(request)).await?,
    }
}

/// Runs one synchronous NSM operation on Tokio's blocking pool under its lane's
/// permit and wait-queue bounds, so the device ioctl never stalls an async
/// worker thread and public attestation floods cannot exhaust session-lane permits.
async fn run_nsm_blocking<T, F>(lane: NsmLane, operation: F) -> Result<T, ApiError>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    let gate = match lane {
        NsmLane::PublicAttestation => &*PUBLIC_NSM_GATE,
        NsmLane::SessionHandshake => &*SESSION_NSM_GATE,
    };
    gate.run_blocking(operation).await
}

fn attestation_response(document: Vec<u8>) -> (StatusCode, Json<AttestationResponse>) {
    let attestation_document = general_purpose::STANDARD.encode(document);
    (
        StatusCode::OK,
        Json(AttestationResponse {
            attestation_document,
        }),
    )
}

async fn generate_mock_attestation_document(
    data: Arc<AppState>,
    request: Request,
) -> Result<Vec<u8>, ApiError> {
    let (user_data, nonce, public_key) = match request {
        Request::Attestation {
            user_data,
            nonce,
            public_key,
        } => (user_data, nonce, public_key),
        _ => unreachable!(),
    };

    // Create a mock attestation document
    let mock_document =
        create_mock_attestation_document(data.clone(), user_data, nonce, public_key).await;

    // Encode the mock document
    let encoded_document = serde_cbor::to_vec(&mock_document).map_err(|e| {
        error!("Failed to encode mock document: {}", e);
        ApiError::InternalServerError
    })?;

    // Sign the mock document
    let (signature, _) = sign_mock_document(&encoded_document).map_err(|e| {
        error!("Failed to sign mock document: {}", e);
        ApiError::InternalServerError
    })?;

    // Create the COSE_Sign1 structure
    let cose_sign1 = create_cose_sign1(encoded_document, signature);

    // Encode the COSE_Sign1 structure
    let final_document = serde_cbor::to_vec(&cose_sign1).map_err(|e| {
        error!("Failed to encode COSE_Sign1 structure: {}", e);
        ApiError::InternalServerError
    })?;

    Ok(final_document)
}

async fn create_mock_attestation_document(
    data: Arc<AppState>,
    user_data: Option<ByteBuf>,
    nonce: Option<ByteBuf>,
    public_key: Option<ByteBuf>,
) -> Value {
    let mut pcrs = BTreeMap::new();
    for i in 0..3 {
        let random_bytes = generate_random::<48>();
        pcrs.insert(
            Value::Integer(i.into()),
            Value::Bytes(random_bytes.to_vec()),
        );
    }

    let module_id = format!("i-{}", hex::encode(generate_random::<8>()));

    // Create a mock certificate
    let mock_cert = create_mock_certificate(data.clone()).await;
    let cabundle = vec![
        create_mock_certificate(data.clone()).await,
        create_mock_certificate(data.clone()).await,
    ];

    let mut document = BTreeMap::new();
    document.insert(Value::Text("module_id".into()), Value::Text(module_id));
    document.insert(Value::Text("digest".into()), Value::Text("SHA384".into()));
    document.insert(
        Value::Text("timestamp".into()),
        Value::Integer(chrono::Utc::now().timestamp().into()),
    );
    document.insert(Value::Text("pcrs".into()), Value::Map(pcrs));
    document.insert(Value::Text("certificate".into()), Value::Bytes(mock_cert));
    document.insert(
        Value::Text("cabundle".into()),
        Value::Array(cabundle.into_iter().map(Value::Bytes).collect()),
    );

    // Always include public_key, even if None
    document.insert(
        Value::Text("public_key".into()),
        public_key.map_or(Value::Null, |p| Value::Bytes(p.to_vec())),
    );

    // Always include user_data, even if None
    document.insert(
        Value::Text("user_data".into()),
        user_data.map_or(Value::Null, |u| Value::Bytes(u.into_vec())),
    );

    // Always include nonce, even if None
    document.insert(
        Value::Text("nonce".into()),
        nonce.map_or(Value::Null, |n| Value::Bytes(n.into_vec())),
    );
    Value::Map(document)
}

async fn create_mock_certificate(_data: Arc<AppState>) -> Vec<u8> {
    let random_8_bytes = generate_random::<8>();
    let random_32_bytes = generate_random::<32>();

    let result = construct_der(|writer| {
        writer.write_sequence(|writer| {
            // TBSCertificate
            writer.next().write_sequence(|writer| {
                // Version
                writer.next().write_tagged(Tag::context(0), |writer| {
                    writer.write_i32(2) // v3
                });
                // SerialNumber
                writer.next().write_u64(u64::from_be_bytes(random_8_bytes));
                // Signature Algorithm
                writer.next().write_sequence(|writer| {
                    writer
                        .next()
                        .write_oid(&ObjectIdentifier::from_slice(&[1, 2, 840, 10045, 4, 3, 2]));
                    // ecdsa-with-SHA256
                });
                // Issuer
                writer.next().write_sequence(|writer| {
                    writer.next().write_set(|writer| {
                        writer.next().write_sequence(|writer| {
                            writer
                                .next()
                                .write_oid(&ObjectIdentifier::from_slice(&[2, 5, 4, 3])); // commonName
                            writer.next().write_utf8_string("Mock CA");
                        });
                    });
                });
                // Validity
                writer.next().write_sequence(|writer| {
                    let now = Utc::now();
                    let not_after = now + Duration::days(365);

                    // Write dates as bytes
                    writer
                        .next()
                        .write_bytes(&now.format("%y%m%d%H%M%SZ").to_string().into_bytes());
                    writer
                        .next()
                        .write_bytes(&not_after.format("%y%m%d%H%M%SZ").to_string().into_bytes());
                });
                // Subject
                writer.next().write_sequence(|writer| {
                    writer.next().write_set(|writer| {
                        writer.next().write_sequence(|writer| {
                            writer
                                .next()
                                .write_oid(&ObjectIdentifier::from_slice(&[2, 5, 4, 3])); // commonName
                            writer.next().write_utf8_string("Mock Enclave");
                        });
                    });
                });
                // SubjectPublicKeyInfo
                writer.next().write_sequence(|writer| {
                    writer.next().write_sequence(|writer| {
                        writer
                            .next()
                            .write_oid(&ObjectIdentifier::from_slice(&[1, 2, 840, 10045, 2, 1])); // ecPublicKey
                        writer
                            .next()
                            .write_oid(&ObjectIdentifier::from_slice(&[1, 3, 132, 0, 34]));
                        // secp384r1
                    });
                    writer
                        .next()
                        .write_bitvec_bytes(&random_32_bytes, random_32_bytes.len() * 8);
                });
            });
            // SignatureAlgorithm
            writer.next().write_sequence(|writer| {
                writer
                    .next()
                    .write_oid(&ObjectIdentifier::from_slice(&[1, 2, 840, 10045, 4, 3, 2]));
                // ecdsa-with-SHA256
            });
            // SignatureValue
            writer
                .next()
                .write_bitvec_bytes(&random_32_bytes, random_32_bytes.len() * 8);
        })
    });
    result
}

fn sign_mock_document(document: &[u8]) -> Result<(Vec<u8>, PublicKey), String> {
    let secp = Secp256k1::new();
    let secret_key = SecretKey::from_slice(&[0x42; 32])
        .map_err(|e| format!("Failed to create secret key: {}", e))?;
    let public_key = PublicKey::from_secret_key(&secp, &secret_key);

    let mut hasher = Sha256::new();
    hasher.update(document);
    let message_hash = hasher.finalize();

    let message = secp256k1::Message::from_digest_slice(&message_hash)
        .map_err(|e| format!("Failed to create message from digest: {}", e))?;

    let signature = secp.sign_ecdsa(&message, &secret_key);

    Ok((signature.serialize_compact().to_vec(), public_key))
}

fn create_cose_sign1(payload: Vec<u8>, signature: Vec<u8>) -> Value {
    Value::Array(vec![
        Value::Bytes(vec![]),        // Protected header (empty)
        Value::Map(BTreeMap::new()), // Unprotected header (empty)
        Value::Bytes(payload),
        Value::Bytes(signature),
    ])
}

fn generate_real_attestation_document(request: Request) -> Result<Vec<u8>, ApiError> {
    // Initialize the Nitro Secure Module (NSM) driver
    let nsm_fd = nsm_init();
    if nsm_fd < 0 {
        return Err(ApiError::InternalServerError);
    }

    // Process the request and get the response
    let response = nsm_process_request(nsm_fd, request);

    // Close the NSM file descriptor
    nsm_exit(nsm_fd);

    // Handle the response
    match response {
        Response::Attestation { document } => Ok(document),
        Response::Error(_) => {
            error!("NSM returned an error response");
            Err(ApiError::InternalServerError)
        }
        _ => {
            error!("Unexpected response from NSM");
            Err(ApiError::InternalServerError)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nonce_limit_is_measured_in_bytes() {
        assert!(validate_attestation_nonce(&"a".repeat(512)).is_ok());
        assert!(matches!(
            validate_attestation_nonce(&"a".repeat(513)),
            Err(ApiError::BadRequest)
        ));

        assert!(validate_attestation_nonce(&"é".repeat(256)).is_ok());
        assert!(matches!(
            validate_attestation_nonce(&"é".repeat(257)),
            Err(ApiError::BadRequest)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn nsm_blocking_operations_respect_the_permit_bound_and_all_complete() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::time::Duration;

        const BOUND: usize = 2;
        const OPERATIONS: usize = BOUND * 6;
        let gate = Arc::new(NsmGate::new(BOUND, OPERATIONS, Duration::from_secs(5)));
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));

        let mut tasks = Vec::new();
        for index in 0..OPERATIONS {
            let gate = Arc::clone(&gate);
            let in_flight = Arc::clone(&in_flight);
            let peak = Arc::clone(&peak);
            tasks.push(tokio::spawn(async move {
                gate.run_blocking(move || {
                    let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(current, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(5));
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    index
                })
                .await
            }));
        }

        let mut completed = Vec::new();
        for task in tasks {
            completed.push(task.await.unwrap().unwrap());
        }
        completed.sort_unstable();
        assert_eq!(completed, (0..OPERATIONS).collect::<Vec<_>>());
        assert!(peak.load(Ordering::SeqCst) >= 1);
        assert!(peak.load(Ordering::SeqCst) <= BOUND);
        assert_eq!(gate.in_flight.available_permits(), BOUND);
        assert_eq!(gate.queue.available_permits(), BOUND + OPERATIONS);
    }

    #[tokio::test]
    async fn nsm_blocking_panic_is_an_internal_error_and_releases_its_permit() {
        use std::time::Duration;

        let gate = NsmGate::new(1, 2, Duration::from_secs(5));
        let failed: Result<(), ApiError> =
            gate.run_blocking(|| panic!("simulated NSM failure")).await;
        assert!(matches!(failed, Err(ApiError::InternalServerError)));
        assert_eq!(gate.in_flight.available_permits(), 1);
        assert_eq!(gate.queue.available_permits(), 3);
        assert_eq!(gate.run_blocking(|| 7).await.unwrap(), 7);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_waiter_keeps_its_permit_until_the_operation_finishes() {
        use std::sync::mpsc;
        use std::time::Duration;

        let gate = Arc::new(NsmGate::new(1, 4, Duration::from_millis(200)));
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        // Start one operation and abandon its caller once the blocking
        // operation is known to be running.
        let waiter = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move {
                gate.run_blocking(move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                })
                .await
            }
        });
        task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();
        waiter.abort();
        assert!(waiter.await.unwrap_err().is_cancelled());

        // The abandoned operation still holds the only permit, so a second
        // operation times out with 503 instead of running concurrently.
        assert_eq!(gate.in_flight.available_permits(), 0);
        assert!(matches!(
            gate.run_blocking(|| 1).await,
            Err(ApiError::ServiceUnavailable)
        ));

        // Releasing the running operation returns both permits.
        release_tx.send(()).unwrap();
        let value = tokio::time::timeout(Duration::from_secs(5), gate.run_blocking(|| 2))
            .await
            .expect("permit was not returned after the abandoned operation finished")
            .unwrap();
        assert_eq!(value, 2);
        assert_eq!(gate.in_flight.available_permits(), 1);
        assert_eq!(gate.queue.available_permits(), 5);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn nsm_queue_overflow_fails_fast_with_service_unavailable() {
        use std::sync::mpsc;
        use std::time::Duration;

        // 1 in-flight + 0 waiters => second concurrent caller must immediately 503.
        let gate = Arc::new(NsmGate::new(1, 0, Duration::from_secs(5)));
        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        let holder = tokio::spawn({
            let gate = Arc::clone(&gate);
            async move {
                gate.run_blocking(move || {
                    started_tx.send(()).unwrap();
                    release_rx.recv().unwrap();
                })
                .await
            }
        });
        task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();

        let overflow = tokio::time::timeout(Duration::from_millis(200), gate.run_blocking(|| 99))
            .await
            .expect("queue overflow must fail immediately without waiting");
        assert!(matches!(overflow, Err(ApiError::ServiceUnavailable)));

        release_tx.send(()).unwrap();
        holder.await.unwrap().unwrap();
        assert_eq!(gate.in_flight.available_permits(), 1);
        assert_eq!(gate.queue.available_permits(), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saturated_public_nsm_lane_does_not_starve_session_lane() {
        use std::sync::mpsc;
        use std::time::Duration;

        let (started_tx, started_rx) = mpsc::channel::<()>();
        let (release_tx, release_rx) = mpsc::channel::<()>();

        // Saturate the sole public attestation permit.
        let public_holder = tokio::spawn(async move {
            run_nsm_blocking(NsmLane::PublicAttestation, move || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            })
            .await
        });
        task::spawn_blocking(move || started_rx.recv().unwrap())
            .await
            .unwrap();

        // Session handshakes still complete immediately on their dedicated lane.
        let session_result = tokio::time::timeout(
            Duration::from_secs(2),
            run_nsm_blocking(NsmLane::SessionHandshake, || 42),
        )
        .await
        .expect("session handshake lane was starved by public attestation lane")
        .unwrap();
        assert_eq!(session_result, 42);

        release_tx.send(()).unwrap();
        public_holder.await.unwrap().unwrap();
    }
}
