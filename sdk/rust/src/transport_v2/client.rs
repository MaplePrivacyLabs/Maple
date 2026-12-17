use std::{
    collections::{HashMap, VecDeque},
    future::Future,
    marker::PhantomData,
    net::IpAddr,
    pin::Pin,
    str::FromStr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use futures_util::{stream, StreamExt};
use reqwest::{header, redirect::Policy, Client, Url};
use serde::{de, Deserialize, Deserializer, Serialize};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;

use crate::{
    attestation::{AttestationDocument, AttestationVerifier},
    cbor::{self, Value as CborValue},
    client_app::ClientApp,
    pcr::Pcr0TrustPolicy,
    release_verification::{
        format_release_verification_header, ReleaseVerificationOutcome, ReleaseVerificationResult,
        ReleaseVerifier,
    },
};

use super::{
    crypto::{
        derive_v3_session, v3_attestation_user_data, v3_transcript_hash, SessionId, SessionSecrets,
        HANDSHAKE_CHALLENGE_BYTES, MIN_REQUEST_RECORD_BYTES,
    },
    envelope::{LogicalRequest, RequestId},
    framing::{ResponseDecoder, ResponseEvent},
    key_exchange::{KeyExchange, KeyExchangeError, X25519MlKem768},
    Result, TransportV2Error, ROUTING_KEY_HEADER,
};

const SESSION_HANDSHAKE_VERSION: u8 = 3;
const MAX_SESSION_RESPONSE_BYTES: usize = 64 * 1024;
const EXPECTED_SESSION_LIFETIME_SECONDS: u64 = 60 * 60;
const SESSION_EXPIRY_SKEW: Duration = Duration::from_secs(30);
const SESSION_CONTENT_TYPE: &str = "application/json";
const REQUEST_CONTENT_TYPE: &str = "application/octet-stream";

pub(crate) type ResponseEventStream =
    Pin<Box<dyn Stream<Item = Result<ResponseEvent>> + Send + 'static>>;

#[cfg(test)]
type AttestationVerifierForTest = dyn Fn(&str, &[u8]) -> Result<AttestationDocument> + Send + Sync;
#[cfg(test)]
type ReleaseObserverForTest = dyn Fn(AttestationDocument) -> futures_util::future::BoxFuture<'static, ReleaseVerificationResult>
    + Send
    + Sync;

#[derive(Clone, Default)]
struct ReleaseVerificationLatch {
    state: Arc<ReleaseVerificationLatchState>,
}

#[derive(Default)]
struct ReleaseVerificationLatchState {
    consumed: AtomicBool,
    header: Mutex<Option<String>>,
}

impl ReleaseVerificationLatch {
    fn new() -> Self {
        Self::default()
    }

    fn settled(header: String) -> Self {
        Self {
            state: Arc::new(ReleaseVerificationLatchState {
                consumed: AtomicBool::new(false),
                header: Mutex::new(Some(header)),
            }),
        }
    }

    fn set(&self, header: String) {
        if self.state.consumed.load(Ordering::Acquire) {
            return;
        }
        let mut slot = self
            .state
            .header
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if !self.state.consumed.load(Ordering::Acquire) {
            *slot = Some(header);
        }
    }

    fn take(&self) -> Option<String> {
        if self.state.consumed.load(Ordering::Acquire) {
            return None;
        }
        let mut slot = self
            .state
            .header
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let header = slot.take()?;
        self.state.consumed.store(true, Ordering::Release);
        Some(header)
    }
}

#[derive(Default)]
struct ReleaseObservationState {
    tasks: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    last_result: RwLock<Option<ReleaseVerificationResult>>,
}

#[derive(Default)]
struct ReleaseObservationOwner {
    state: Arc<ReleaseObservationState>,
}

fn record_release_result(state: &ReleaseObservationState, result: &ReleaseVerificationResult) {
    if let Ok(mut last_result) = state.last_result.write() {
        *last_result = Some(result.clone());
    }
    log_release_result(result);
}

impl ReleaseObservationOwner {
    fn start(
        &self,
        observation: impl Future<Output = ReleaseVerificationResult> + Send + 'static,
        latch: ReleaseVerificationLatch,
        client_app: Option<ClientApp>,
    ) {
        let state = Arc::clone(&self.state);
        let handle = tokio::spawn(async move {
            let result = observation.await;
            let header = format_release_verification_header(&result, client_app);
            // Populate the latch before publishing `last_result` so any reader
            // observing settlement sees the session header ready immediately.
            latch.set(header);
            record_release_result(&state, &result);
        });
        let mut tasks = self
            .state
            .tasks
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        tasks.retain(|task| !task.is_finished());
        tasks.push(handle);
    }

    fn last_result(&self) -> Option<ReleaseVerificationResult> {
        let last_result = self.state.last_result.read().ok()?;
        last_result.clone()
    }
}

fn log_release_result(result: &ReleaseVerificationResult) {
    let is_verified = result.outcome == ReleaseVerificationOutcome::Verified;
    let verified_identity = result.identity.as_ref().filter(|_| is_verified);
    if let Some(identity) = verified_identity {
        let environment = identity.environment.release_name();
        let pcr0 = identity.pcr0.as_str();
        let repository = identity.repository.as_str();
        let commit = identity.commit.as_str();
        let build_run = format!("{}/{}", identity.build_run_id, identity.build_run_attempt);
        tracing::info!(
            target: "maple_sdk::release_verification",
            outcome = ?result.outcome,
            category = result.category,
            source = ?result.source,
            tlog_verified = result.tlog_verified,
            refresh_error = result.refresh_error,
            environment,
            pcr0,
            repository,
            commit,
            build_run = %build_run,
            log_index = identity.log_index,
            "release verification observation completed"
        );
        return;
    }
    tracing::info!(
        target: "maple_sdk::release_verification",
        outcome = ?result.outcome,
        category = result.category,
        source = ?result.source,
        tlog_verified = result.tlog_verified,
        refresh_error = result.refresh_error,
        "release verification observation completed"
    );
}

impl Drop for ReleaseObservationOwner {
    fn drop(&mut self) {
        let mut tasks = match self.state.tasks.lock() {
            Ok(tasks) => tasks,
            Err(poison) => poison.into_inner(),
        };
        for task in tasks.drain(..) {
            task.abort();
        }
    }
}

#[derive(Clone)]
pub(crate) struct TransportV2Client {
    client: Client,
    base_url: String,
    use_mock_attestation: bool,
    pcr0_trust_policy: Pcr0TrustPolicy,
    /// `None` when the trust policy is a custom allowlist with no official
    /// Maple release to verify.
    release_verifier: Option<ReleaseVerifier>,
    release_observations: Arc<ReleaseObservationOwner>,
    require_release_verification: bool,
    client_app: Option<ClientApp>,
    #[cfg(test)]
    attestation_verifier_for_test: Option<Arc<AttestationVerifierForTest>>,
    #[cfg(test)]
    release_observer_for_test: Option<Arc<ReleaseObserverForTest>>,
}

pub(crate) struct TransportV2Session {
    secrets: Arc<SessionSecrets>,
    routing_key: [u8; HANDSHAKE_CHALLENGE_BYTES],
    expires_at: Instant,
    release_verification_latch: ReleaseVerificationLatch,
}

/// One request identifier reserved by its owning session for a future exact
/// request, such as native-handoff redemption. It is deliberately non-Clone
/// and is consumed by `send_with_id`; no client-side replay registry exists.
pub(crate) struct PreparedRequestId {
    session_id: SessionId,
    request_id: RequestId,
}

/// A single request after its one-time ID has been allocated and its complete
/// logical contents have been sealed. This value is deliberately non-Clone and
/// is consumed by `send_sealed`, preserving the transport's no-resend rule.
pub(crate) struct SealedRequest {
    session_id: SessionId,
    routing_key: [u8; HANDSHAKE_CHALLENGE_BYTES],
    encrypted: Vec<u8>,
    response_opener: super::crypto::ResponseOpener,
}

impl std::fmt::Debug for TransportV2Session {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TransportV2Session")
            .field("session_id", &self.secrets.session_id())
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl TransportV2Session {
    pub(crate) fn encoded_id(&self) -> String {
        self.secrets.session_id().to_string()
    }

    pub(crate) fn id_bytes(&self) -> [u8; 16] {
        *self.secrets.session_id().as_bytes()
    }

    pub(crate) fn is_expired(&self) -> bool {
        Instant::now() >= self.expires_at
    }

    pub(crate) fn prepare_request_id(&self) -> Result<PreparedRequestId> {
        if self.is_expired() {
            return Err(TransportV2Error::SessionExpired);
        }
        Ok(PreparedRequestId {
            session_id: self.secrets.session_id(),
            request_id: RequestId::random()?,
        })
    }
}

impl PreparedRequestId {
    pub(crate) fn encoded(&self) -> String {
        self.request_id.to_string()
    }
}

#[derive(Serialize)]
struct CreateSessionRequest<'a> {
    version: u8,
    challenge: &'a str,
    key_shares: [KeyShare<'a>; 1],
}

#[derive(Serialize)]
struct KeyShare<'a> {
    key_exchange: &'a str,
    key_share: String,
}

#[derive(Deserialize)]
#[cfg_attr(test, derive(Serialize))]
#[serde(deny_unknown_fields)]
struct CreateSessionResponse {
    version: u8,
    server_hello: String,
    session_id: String,
    attestation_document: String,
    expires_in_seconds: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServerHello {
    key_exchange: String,
    key_share: String,
    #[serde(default, rename = "extensions")]
    _extensions: serde_json::Map<String, serde_json::Value>,
}

/// Restrict derived structs to JSON objects while retaining Serde's field checks.
struct JsonObject<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for JsonObject<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> de::Visitor<'de> for ObjectVisitor<T> {
            type Value = JsonObject<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                T::deserialize(de::value::MapAccessDeserializer::new(map)).map(JsonObject)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

impl TransportV2Client {
    /// Construct a client with a release verifier of its own for an official
    /// policy, and none for a custom allowlist.
    pub(crate) fn new(base_url: String, pcr0_trust_policy: Pcr0TrustPolicy) -> Result<Self> {
        let release_verifier = match pcr0_trust_policy.release_environment() {
            Some(environment) => {
                let verifier = ReleaseVerifier::new(environment)
                    .map_err(|_| TransportV2Error::InvalidConfiguration)?;
                Some(verifier)
            }
            None => None,
        };
        Self::with_release_verifier(base_url, pcr0_trust_policy, release_verifier)
    }

    /// Construct a client that observes releases through `release_verifier`.
    ///
    /// The verifier must check the policy's official environment, and a custom
    /// allowlist, which names no official release, must come without one.
    pub(crate) fn with_release_verifier(
        base_url: String,
        pcr0_trust_policy: Pcr0TrustPolicy,
        release_verifier: Option<ReleaseVerifier>,
    ) -> Result<Self> {
        let verifier_environment = release_verifier.as_ref().map(ReleaseVerifier::environment);
        let verifier_matches_policy =
            verifier_environment == pcr0_trust_policy.release_environment();
        if !verifier_matches_policy {
            return Err(TransportV2Error::InvalidConfiguration);
        }
        let (base_url, use_mock_attestation) = canonical_base_url(base_url)?;
        let client = Client::builder()
            .tls_backend_preconfigured(crate::tls::http2_client_config())
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .build()
            .map_err(|_| TransportV2Error::InvalidConfiguration)?;
        Ok(Self {
            client,
            base_url,
            use_mock_attestation,
            pcr0_trust_policy,
            release_verifier,
            release_observations: Arc::new(ReleaseObservationOwner::default()),
            require_release_verification: false,
            client_app: None,
            #[cfg(test)]
            attestation_verifier_for_test: None,
            #[cfg(test)]
            release_observer_for_test: None,
        })
    }

    pub(crate) fn with_require_release_verification(mut self, require: bool) -> Result<Self> {
        if require && self.release_verifier.is_none() {
            return Err(TransportV2Error::InvalidConfiguration);
        }
        self.require_release_verification = require;
        Ok(self)
    }

    pub(crate) fn requires_release_verification(&self) -> bool {
        self.require_release_verification
    }

    pub(crate) fn set_client_app(&mut self, client_app: ClientApp) {
        self.client_app = Some(client_app);
    }

    fn authenticate_session_document(
        &self,
        document: &str,
        challenge: &[u8],
    ) -> Result<AttestationDocument> {
        #[cfg(test)]
        if let Some(verifier) = &self.attestation_verifier_for_test {
            return verifier(document, challenge);
        }
        AttestationVerifier::new()
            .verify_attestation_document_bytes(document, challenge)
            .map_err(|_| TransportV2Error::AttestationRejected)
    }

    fn observe_authenticated_document(
        &self,
        document: AttestationDocument,
        latch: ReleaseVerificationLatch,
    ) {
        // Checked before the test observer so tests see exactly what a
        // custom-allowlist session does in production: nothing.
        let Some(verifier) = &self.release_verifier else {
            return;
        };
        #[cfg(test)]
        if let Some(observer) = &self.release_observer_for_test {
            self.release_observations
                .start(observer(document), latch, self.client_app);
            return;
        }
        let verifier = verifier.clone();
        self.release_observations.start(
            async move { verifier.observe(&document).await },
            latch,
            self.client_app,
        );
    }

    async fn observe_document_once(
        &self,
        verifier: &ReleaseVerifier,
        document: AttestationDocument,
    ) -> ReleaseVerificationResult {
        #[cfg(test)]
        if let Some(observer) = &self.release_observer_for_test {
            return observer(document).await;
        }
        verifier.observe(&document).await
    }

    async fn verify_release_now(
        &self,
        document: AttestationDocument,
    ) -> Result<ReleaseVerificationLatch> {
        let Some(verifier) = &self.release_verifier else {
            return Err(TransportV2Error::ReleaseVerificationFailed(
                "verifier-failed",
            ));
        };
        let result = self.observe_document_once(verifier, document).await;
        record_release_result(&self.release_observations.state, &result);
        if !result.is_verified_pass() {
            return Err(TransportV2Error::ReleaseVerificationFailed(
                result.failure_reason(),
            ));
        }
        let header = format_release_verification_header(&result, self.client_app);
        Ok(ReleaseVerificationLatch::settled(header))
    }

    #[cfg(test)]
    pub(crate) fn with_fixture_attestation_for_test(self, pcrs: HashMap<usize, Vec<u8>>) -> Self {
        self.with_attestation_verifier_for_test(move |document, challenge| {
            let mut document = parse_mock_attestation(document)?;
            let has_expected_nonce = document.nonce.as_deref() == Some(challenge);
            if !has_expected_nonce {
                return Err(TransportV2Error::AttestationRejected);
            }
            document.pcrs = pcrs.clone();
            Ok(document)
        })
    }

    #[cfg(test)]
    fn with_attestation_verifier_for_test(
        mut self,
        verifier: impl Fn(&str, &[u8]) -> Result<AttestationDocument> + Send + Sync + 'static,
    ) -> Self {
        // Only the test seam can select the authenticated branch for a local
        // HTTP fixture. Production always uses the real Nitro verifier above.
        self.use_mock_attestation = false;
        self.attestation_verifier_for_test = Some(Arc::new(verifier));
        self
    }

    #[cfg(test)]
    fn with_release_observer_for_test<F, O>(mut self, observer: F) -> Self
    where
        F: Fn(AttestationDocument) -> O + Send + Sync + 'static,
        O: Future<Output = ReleaseVerificationResult> + Send + 'static,
    {
        self.release_observer_for_test =
            Some(Arc::new(move |document| Box::pin(observer(document))));
        self
    }

    pub(crate) fn last_release_verification(&self) -> Option<ReleaseVerificationResult> {
        self.release_observations.last_result()
    }

    pub(crate) fn release_verifier(&self) -> Option<&ReleaseVerifier> {
        self.release_verifier.as_ref()
    }

    /// Establish one session from a single attested X25519MLKEM768 exchange.
    ///
    /// A prepared client secret is never retried. Production documents pass
    /// Nitro verification and PCR policy before any derived key is trusted.
    pub(crate) async fn establish_session(&self) -> Result<TransportV2Session> {
        let started_at = Instant::now();
        let challenge = fresh_challenge()?;
        let encoded_routing_key = STANDARD.encode(challenge);
        let (client_share, client_state) =
            X25519MlKem768::client_start().map_err(|_| TransportV2Error::KeyDerivation)?;
        let request = CreateSessionRequest {
            version: SESSION_HANDSHAKE_VERSION,
            challenge: &encoded_routing_key,
            key_shares: [KeyShare {
                key_exchange: X25519MlKem768::NAME,
                key_share: STANDARD.encode(client_share),
            }],
        };
        let request_body =
            serde_json::to_vec(&request).map_err(|_| TransportV2Error::InvalidRequest)?;
        let request_body = Bytes::from(request_body);

        let response = self
            .client
            .post(format!("{}/v3/session", self.base_url))
            .header(header::CONTENT_TYPE, SESSION_CONTENT_TYPE)
            .header(ROUTING_KEY_HEADER, encoded_routing_key)
            .body(request_body.clone())
            .send()
            .await
            .map_err(TransportV2Error::Http)?;
        if response.status() != reqwest::StatusCode::OK
            || exact_content_type(response.headers()) != Some(SESSION_CONTENT_TYPE)
        {
            return Err(TransportV2Error::UntrustedOuterResponse);
        }
        let body = read_bounded_response(response, MAX_SESSION_RESPONSE_BYTES).await?;
        let JsonObject(response): JsonObject<CreateSessionResponse> =
            serde_json::from_slice(&body).map_err(|_| TransportV2Error::InvalidSessionResponse)?;
        if response.version != SESSION_HANDSHAKE_VERSION
            || response.expires_in_seconds != EXPECTED_SESSION_LIFETIME_SECONDS
        {
            return Err(TransportV2Error::InvalidSessionResponse);
        }

        let document = if self.use_mock_attestation {
            parse_mock_attestation(&response.attestation_document)?
        } else {
            let document =
                self.authenticate_session_document(&response.attestation_document, &challenge)?;
            if !self.require_release_verification {
                verify_attested_pcr0(&self.pcr0_trust_policy, &document).await?;
            }
            document
        };

        // Authenticate the exact hello bytes before parsing their JSON or using a share.
        let server_hello = decode_canonical_base64(&response.server_hello)?;
        let transcript_hash = Zeroizing::new(v3_transcript_hash(&request_body, &server_hello)?);
        validate_attested_transcript(&document, &challenge, &transcript_hash)?;

        let server_share = parse_server_hello(&server_hello)?;
        let shared_secret = X25519MlKem768::client_finish(client_state, &server_share).map_err(
            |error| match error {
                KeyExchangeError::NonContributoryKey => TransportV2Error::NonContributoryKey,
                KeyExchangeError::ShareLength | KeyExchangeError::MlKem => {
                    TransportV2Error::InvalidSessionResponse
                }
            },
        )?;
        let secrets = derive_v3_session(&challenge, shared_secret.as_bytes(), &transcript_hash)?;
        let stated_session_id = SessionId::from_str(&response.session_id)?;
        let session_id = secrets.session_id();
        let session_id_matches = session_id.as_bytes().ct_eq(stated_session_id.as_bytes());
        if !bool::from(session_id_matches) {
            return Err(TransportV2Error::InvalidSessionResponse);
        }
        let release_verification_latch = if self.use_mock_attestation {
            ReleaseVerificationLatch::new()
        } else if self.require_release_verification {
            self.verify_release_now(document).await?
        } else {
            let latch = ReleaseVerificationLatch::new();
            self.observe_authenticated_document(document, latch.clone());
            latch
        };
        Ok(TransportV2Session {
            secrets: Arc::new(secrets),
            routing_key: challenge,
            expires_at: started_at
                + Duration::from_secs(EXPECTED_SESSION_LIFETIME_SECONDS)
                    .saturating_sub(SESSION_EXPIRY_SKEW),
            release_verification_latch,
        })
    }

    /// Send exactly one encrypted request. This method never retries.
    #[cfg(test)]
    pub(crate) async fn send(
        &self,
        session: &TransportV2Session,
        request: LogicalRequest,
    ) -> Result<ResponseEventStream> {
        let sealed = self.seal(session, request)?;
        self.send_sealed(sealed).await
    }

    #[cfg(test)]
    pub(crate) async fn send_with_id(
        &self,
        session: &TransportV2Session,
        prepared: PreparedRequestId,
        request: LogicalRequest,
    ) -> Result<ResponseEventStream> {
        let sealed = self.seal_with_id(session, prepared, request)?;
        self.send_sealed(sealed).await
    }

    /// Allocate a one-time request ID and synchronously seal one logical
    /// request. No network work or other await point occurs here.
    #[cfg(test)]
    pub(crate) fn seal(
        &self,
        session: &TransportV2Session,
        request: LogicalRequest,
    ) -> Result<SealedRequest> {
        let prepared = session.prepare_request_id()?;
        self.seal_with_id(session, prepared, request)
    }

    pub(crate) fn seal_with_id(
        &self,
        session: &TransportV2Session,
        prepared: PreparedRequestId,
        request: LogicalRequest,
    ) -> Result<SealedRequest> {
        let sealed = self.seal_request_with_id(session, prepared, &request)?;
        drop(request);
        Ok(sealed)
    }

    /// Seal a captured logical request under a fresh one-use request ID.
    /// Keeping the captured request permits bounded recovery on a replacement
    /// session without re-reading input bodies, credentials, headers, or the
    /// cache namespace root, while letting each session attach its own latch.
    pub(crate) fn seal_request(
        &self,
        session: &TransportV2Session,
        request: &LogicalRequest,
    ) -> Result<SealedRequest> {
        let prepared = session.prepare_request_id()?;
        self.seal_request_with_id(session, prepared, request)
    }

    fn seal_request_with_id(
        &self,
        session: &TransportV2Session,
        prepared: PreparedRequestId,
        request: &LogicalRequest,
    ) -> Result<SealedRequest> {
        if session.is_expired() {
            return Err(TransportV2Error::SessionExpired);
        }
        if prepared.session_id != session.secrets.session_id() {
            return Err(TransportV2Error::InvalidRequest);
        }
        let plaintext = request
            .encode_with_release_verification(|| session.release_verification_latch.take())?;
        let request_id = prepared.request_id;
        let encrypted = session.secrets.encrypt_request(request_id, &plaintext)?;
        let response_opener = session.secrets.response_opener(request_id)?;
        debug_assert!(encrypted.len() >= MIN_REQUEST_RECORD_BYTES);

        Ok(SealedRequest {
            session_id: session.secrets.session_id(),
            routing_key: session.routing_key,
            encrypted,
            response_opener,
        })
    }

    /// Transmit one already-sealed request exactly once. Callers must not
    /// retain or reconstruct `sealed` after this function begins.
    pub(crate) async fn send_sealed(&self, sealed: SealedRequest) -> Result<ResponseEventStream> {
        let response = self
            .client
            .post(format!("{}/v2/request", self.base_url))
            .header(header::CONTENT_TYPE, REQUEST_CONTENT_TYPE)
            .header("x-session-id", sealed.session_id.to_string())
            .header(ROUTING_KEY_HEADER, STANDARD.encode(sealed.routing_key))
            .body(sealed.encrypted)
            .send()
            .await
            .map_err(TransportV2Error::Http)?;
        if let Some(hint) = session_recovery_hint(response.status(), response.headers()) {
            return Err(TransportV2Error::SessionRecoveryHint(hint));
        }
        if response.status() != reqwest::StatusCode::OK
            || exact_content_type(response.headers()) != Some(REQUEST_CONTENT_TYPE)
        {
            return Err(TransportV2Error::UntrustedOuterResponse);
        }

        let source = response.bytes_stream();
        let decoder = ResponseDecoder::new(sealed.response_opener);
        let stream = stream::unfold(
            (source, decoder, VecDeque::new(), false),
            |(mut source, mut decoder, mut pending, done)| async move {
                if let Some(event) = pending.pop_front() {
                    return Some((Ok(event), (source, decoder, pending, done)));
                }
                if done {
                    return None;
                }
                loop {
                    match source.next().await {
                        Some(Ok(chunk)) => match decoder.push(&chunk) {
                            Ok(events) => {
                                pending.extend(events);
                                if let Some(event) = pending.pop_front() {
                                    return Some((Ok(event), (source, decoder, pending, false)));
                                }
                            }
                            Err(error) => {
                                return Some((Err(error), (source, decoder, pending, true)));
                            }
                        },
                        Some(Err(error)) => {
                            return Some((
                                Err(TransportV2Error::Http(error)),
                                (source, decoder, pending, true),
                            ));
                        }
                        None => {
                            return Some((decoder.finish(), (source, decoder, pending, true)));
                        }
                    }
                }
            },
        );
        Ok(Box::pin(stream))
    }
}

async fn verify_attested_pcr0(
    policy: &Pcr0TrustPolicy,
    document: &AttestationDocument,
) -> Result<()> {
    let pcr0 = document
        .pcrs
        .get(&0)
        .ok_or(TransportV2Error::AttestationRejected)?;
    policy
        .verify_pcr0(pcr0)
        .await
        .map_err(|_| TransportV2Error::AttestationRejected)
}

fn fresh_challenge() -> Result<[u8; HANDSHAKE_CHALLENGE_BYTES]> {
    let mut randomness = Zeroizing::new([0_u8; HANDSHAKE_CHALLENGE_BYTES]);
    getrandom::fill(&mut *randomness).map_err(|_| TransportV2Error::RandomnessUnavailable)?;
    Ok(*randomness)
}

fn validate_attested_transcript(
    document: &AttestationDocument,
    challenge: &[u8; HANDSHAKE_CHALLENGE_BYTES],
    transcript_hash: &[u8; 32],
) -> Result<()> {
    let expected_user_data = Zeroizing::new(v3_attestation_user_data(transcript_hash));
    if document.nonce.as_deref() != Some(challenge.as_slice())
        || document.user_data.as_deref() != Some(expected_user_data.as_slice())
        || document.public_key.is_some()
    {
        return Err(TransportV2Error::AttestationRejected);
    }
    Ok(())
}

fn decode_canonical_base64(encoded: &str) -> Result<Vec<u8>> {
    let decoded = STANDARD
        .decode(encoded)
        .map_err(|_| TransportV2Error::InvalidSessionResponse)?;
    if STANDARD.encode(&decoded) != encoded {
        return Err(TransportV2Error::InvalidSessionResponse);
    }
    Ok(decoded)
}

fn parse_server_hello(bytes: &[u8]) -> Result<Vec<u8>> {
    let JsonObject(hello): JsonObject<ServerHello> =
        serde_json::from_slice(bytes).map_err(|_| TransportV2Error::InvalidSessionResponse)?;
    if hello.key_exchange != X25519MlKem768::NAME {
        return Err(TransportV2Error::InvalidSessionResponse);
    }
    let server_share = decode_canonical_base64(&hello.key_share)?;
    if server_share.len() != X25519MlKem768::SERVER_SHARE_BYTES {
        return Err(TransportV2Error::InvalidSessionResponse);
    }
    Ok(server_share)
}

const ERROR_CONTRACT_HEADER: &str = "x-opensecret-error-contract";
const ERROR_CODE_HEADER: &str = "x-opensecret-error-code";

fn session_recovery_hint(
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> Option<super::SessionRecoveryHint> {
    use super::SessionRecoveryHint;

    if status != reqwest::StatusCode::BAD_REQUEST
        || exact_header(headers, ERROR_CONTRACT_HEADER) != Some("1")
    {
        return None;
    }
    match exact_header(headers, ERROR_CODE_HEADER)? {
        "session_not_found" => Some(SessionRecoveryHint::SessionNotFound),
        "request_decryption_failed" => Some(SessionRecoveryHint::RequestDecryptionFailed),
        _ => None,
    }
}

fn exact_header<'a>(headers: &'a reqwest::header::HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
}

fn exact_content_type(headers: &reqwest::header::HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    Some(value)
}

async fn read_bounded_response(response: reqwest::Response, limit: usize) -> Result<Bytes> {
    let mut source = response.bytes_stream();
    let mut body = BytesMut::new();
    while let Some(chunk) = source.next().await {
        let chunk = chunk.map_err(TransportV2Error::Http)?;
        let next = body
            .len()
            .checked_add(chunk.len())
            .ok_or(TransportV2Error::InvalidSessionResponse)?;
        if next > limit {
            return Err(TransportV2Error::InvalidSessionResponse);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body.freeze())
}

fn canonical_base_url(base_url: String) -> Result<(String, bool)> {
    let mut parsed = Url::parse(&base_url).map_err(|_| TransportV2Error::InvalidConfiguration)?;
    if !matches!(parsed.scheme(), "http" | "https")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(TransportV2Error::InvalidConfiguration);
    }
    let host = parsed
        .host_str()
        .ok_or(TransportV2Error::InvalidConfiguration)?
        .trim_end_matches('.');
    let local_host = if host.eq_ignore_ascii_case("localhost") {
        true
    } else {
        let address_host = host
            .strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .unwrap_or(host);
        address_host.parse::<IpAddr>().is_ok_and(|address| {
            address.is_loopback()
                || (cfg!(target_os = "android") && address == IpAddr::from([10, 0, 2, 2]))
        })
    };
    let use_mock_attestation = parsed.scheme() == "http" && local_host;
    if parsed.scheme() != "https" && !use_mock_attestation {
        return Err(TransportV2Error::InvalidConfiguration);
    }

    let path = parsed.path().trim_end_matches('/').to_string();
    parsed.set_path(if path.is_empty() { "/" } else { &path });
    Ok((
        parsed.as_str().trim_end_matches('/').to_string(),
        use_mock_attestation,
    ))
}

fn parse_mock_attestation(document_b64: &str) -> Result<AttestationDocument> {
    let document_bytes = STANDARD
        .decode(document_b64)
        .map_err(|_| TransportV2Error::AttestationRejected)?;
    let cose: CborValue =
        cbor::from_slice(&document_bytes).map_err(|_| TransportV2Error::AttestationRejected)?;
    let payload = match cose {
        CborValue::Array(values) if values.len() == 4 => match &values[2] {
            CborValue::Bytes(bytes) => bytes.clone(),
            _ => return Err(TransportV2Error::AttestationRejected),
        },
        _ => return Err(TransportV2Error::AttestationRejected),
    };
    let document: CborValue =
        cbor::from_slice(&payload).map_err(|_| TransportV2Error::AttestationRejected)?;
    let map = match document {
        CborValue::Map(map) => map,
        _ => return Err(TransportV2Error::AttestationRejected),
    };

    let mut has_public_key = false;
    let mut user_data = None;
    let mut nonce = None;
    for (key, value) in map {
        let CborValue::Text(key) = key else {
            continue;
        };
        match (key.as_str(), value) {
            ("public_key", CborValue::Null) if !has_public_key => has_public_key = true,
            ("public_key", _) => return Err(TransportV2Error::AttestationRejected),
            ("user_data", CborValue::Bytes(bytes)) => user_data = Some(bytes),
            ("nonce", CborValue::Bytes(bytes)) => nonce = Some(bytes),
            _ => {}
        }
    }
    if !has_public_key {
        return Err(TransportV2Error::AttestationRejected);
    }
    Ok(AttestationDocument {
        module_id: "mock-module".to_string(),
        timestamp: 1,
        digest: "SHA384".to_string(),
        pcrs: HashMap::new(),
        certificate: Vec::new(),
        cabundle: Vec::new(),
        public_key: None,
        user_data,
        nonce,
    })
}

#[cfg(test)]
impl TransportV2Session {
    fn from_secrets(secrets: SessionSecrets) -> Self {
        Self::from_secrets_with_expiry(secrets, Instant::now() + Duration::from_secs(60))
    }

    fn from_secrets_with_expiry(secrets: SessionSecrets, expires_at: Instant) -> Self {
        Self {
            secrets: Arc::new(secrets),
            routing_key: [0x11; HANDSHAKE_CHALLENGE_BYTES],
            expires_at,
            release_verification_latch: ReleaseVerificationLatch::new(),
        }
    }
}

#[cfg(test)]
pub(crate) use tests::{SessionResponder, TestV2ServerState};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release_verification::{ReleaseBundleSource, RELEASE_VERIFICATION_HEADER};
    use crate::transport_v2::{
        crypto::{open_request_for_test, session_from_shared_for_test, HandshakeTranscript},
        envelope::{Credential, CredentialKind, LogicalHeader, LogicalRequest},
        framing::frame_response_for_test,
    };
    use http::Method;
    use serde_json::{json, Value};
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex as StdMutex},
    };
    use wiremock::{
        matchers::{method, path},
        Mock, MockServer, Request, Respond, ResponseTemplate,
    };

    #[derive(Clone)]
    pub(crate) struct TestV2ServerState {
        secrets: Arc<StdMutex<Option<Arc<SessionSecrets>>>>,
        responses: Arc<StdMutex<VecDeque<TestLogicalResponse>>>,
        requests: Arc<StdMutex<Vec<serde_json::Value>>>,
        request_ids: Arc<StdMutex<Vec<String>>>,
        request_bodies: Arc<StdMutex<Vec<Bytes>>>,
        request_plaintexts: Arc<StdMutex<Vec<Bytes>>>,
    }

    struct TestLogicalResponse {
        status: u16,
        headers: Vec<LogicalHeader>,
        body: Bytes,
        delay: Option<Duration>,
    }

    impl TestV2ServerState {
        pub(crate) fn new() -> Self {
            Self {
                secrets: Arc::new(StdMutex::new(None)),
                responses: Arc::new(StdMutex::new(VecDeque::new())),
                requests: Arc::new(StdMutex::new(Vec::new())),
                request_ids: Arc::new(StdMutex::new(Vec::new())),
                request_bodies: Arc::new(StdMutex::new(Vec::new())),
                request_plaintexts: Arc::new(StdMutex::new(Vec::new())),
            }
        }

        pub(crate) fn queue_json_response(&self, status: u16, body: serde_json::Value) {
            self.responses
                .lock()
                .unwrap()
                .push_back(TestLogicalResponse {
                    status,
                    headers: vec![LogicalHeader::new(
                        "content-type".to_string(),
                        "application/json".to_string(),
                    )
                    .unwrap()],
                    body: Bytes::from(serde_json::to_vec(&body).unwrap()),
                    delay: None,
                });
        }

        pub(crate) fn queue_json_response_with_headers(
            &self,
            status: u16,
            body: serde_json::Value,
            headers: &[(&str, &str)],
        ) {
            self.queue_json_response(status, body);
            self.responses
                .lock()
                .unwrap()
                .back_mut()
                .unwrap()
                .headers
                .extend(headers.iter().map(|(name, value)| {
                    LogicalHeader::new((*name).to_string(), (*value).to_string()).unwrap()
                }));
        }

        pub(crate) fn queue_delayed_json_response(
            &self,
            status: u16,
            body: serde_json::Value,
            delay: Duration,
        ) {
            self.responses
                .lock()
                .unwrap()
                .push_back(TestLogicalResponse {
                    status,
                    headers: vec![LogicalHeader::new(
                        "content-type".to_string(),
                        "application/json".to_string(),
                    )
                    .unwrap()],
                    body: Bytes::from(serde_json::to_vec(&body).unwrap()),
                    delay: Some(delay),
                });
        }

        pub(crate) fn captured_requests(&self) -> Vec<serde_json::Value> {
            self.requests.lock().unwrap().clone()
        }

        pub(crate) fn captured_request_ids(&self) -> Vec<String> {
            self.request_ids.lock().unwrap().clone()
        }

        pub(crate) fn captured_request_bodies(&self) -> Vec<Bytes> {
            self.request_bodies.lock().unwrap().clone()
        }

        pub(crate) fn captured_request_plaintexts(&self) -> Vec<Bytes> {
            self.request_plaintexts.lock().unwrap().clone()
        }

        pub(crate) fn request_responder(&self) -> RequestResponder {
            RequestResponder {
                state: self.clone(),
                transform: None,
            }
        }

        pub(crate) fn request_responder_with_wire_transform(
            &self,
            transform: fn(Vec<u8>) -> Vec<u8>,
        ) -> RequestResponder {
            RequestResponder {
                state: self.clone(),
                transform: Some(transform),
            }
        }
    }

    pub(crate) struct SessionResponder {
        pub(crate) state: Option<TestV2ServerState>,
        pub(crate) delay: Option<Duration>,
    }

    pub(crate) struct RequestResponder {
        state: TestV2ServerState,
        transform: Option<fn(Vec<u8>) -> Vec<u8>>,
    }

    impl Respond for SessionResponder {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let (response, secrets) = answer_session(request, encode_server_hello);
            if let Some(state) = &self.state {
                *state.secrets.lock().unwrap() = Some(Arc::new(secrets));
            }
            let response = ResponseTemplate::new(200).set_body_json(response);
            match self.delay {
                Some(delay) => response.set_delay(delay),
                None => response,
            }
        }
    }

    fn request_challenge(request: &Request) -> [u8; HANDSHAKE_CHALLENGE_BYTES] {
        let hello: Value = serde_json::from_slice(&request.body).unwrap();
        decode_challenge(&hello)
    }

    fn decode_challenge(hello: &Value) -> [u8; HANDSHAKE_CHALLENGE_BYTES] {
        let encoded = hello["challenge"].as_str().unwrap();
        STANDARD.decode(encoded).unwrap().try_into().unwrap()
    }

    fn encode_server_hello(share: KeyShare<'_>) -> Vec<u8> {
        serde_json::to_vec(&share).unwrap()
    }

    fn answer_session(
        request: &Request,
        write_server_hello: impl FnOnce(KeyShare<'_>) -> Vec<u8>,
    ) -> (CreateSessionResponse, SessionSecrets) {
        let hello: Value = serde_json::from_slice(&request.body).unwrap();
        let challenge = decode_challenge(&hello);
        let offer = &hello["key_shares"][0];
        assert_eq!(offer["key_exchange"], X25519MlKem768::NAME);
        let client_share = decode_canonical_base64(offer["key_share"].as_str().unwrap()).unwrap();
        let (server_share, shared_secret) = X25519MlKem768::server_respond(&client_share).unwrap();
        let server_hello = write_server_hello(KeyShare {
            key_exchange: X25519MlKem768::NAME,
            key_share: STANDARD.encode(server_share),
        });
        let transcript_hash = v3_transcript_hash(&request.body, &server_hello).unwrap();
        let user_data = v3_attestation_user_data(&transcript_hash);
        assert_eq!(user_data.len(), 78);
        let secrets =
            derive_v3_session(&challenge, shared_secret.as_bytes(), &transcript_hash).unwrap();
        let response = CreateSessionResponse {
            version: SESSION_HANDSHAKE_VERSION,
            server_hello: STANDARD.encode(server_hello),
            session_id: secrets.session_id().to_string(),
            attestation_document: mock_document(&challenge, user_data, Some(CborValue::Null)),
            expires_in_seconds: EXPECTED_SESSION_LIFETIME_SECONDS,
        };
        (response, secrets)
    }

    /// Wraps mock attestation fields in the COSE_Sign1 envelope the parser
    /// expects and base64-encodes the result.
    fn encode_mock_document(fields: Vec<(CborValue, CborValue)>) -> String {
        let payload = cbor::to_vec(&CborValue::Map(fields)).unwrap();
        let cose = CborValue::Array(vec![
            CborValue::Bytes(Vec::new()),
            CborValue::Map(Vec::new()),
            CborValue::Bytes(payload),
            CborValue::Bytes(Vec::new()),
        ]);
        STANDARD.encode(cbor::to_vec(&cose).unwrap())
    }

    fn mock_document(nonce: &[u8], user_data: Vec<u8>, public_key: Option<CborValue>) -> String {
        let mut fields = vec![
            (
                CborValue::Text("nonce".into()),
                CborValue::Bytes(nonce.to_vec()),
            ),
            (
                CborValue::Text("user_data".into()),
                CborValue::Bytes(user_data),
            ),
        ];
        if let Some(public_key) = public_key {
            fields.push((CborValue::Text("public_key".into()), public_key));
        }
        encode_mock_document(fields)
    }

    impl Respond for RequestResponder {
        fn respond(&self, request: &Request) -> ResponseTemplate {
            let secrets = self
                .state
                .secrets
                .lock()
                .unwrap()
                .clone()
                .expect("test session was established before its request");
            let (request_id, plaintext) = open_request_for_test(&secrets, &request.body);
            self.state
                .request_plaintexts
                .lock()
                .unwrap()
                .push(Bytes::copy_from_slice(&plaintext));
            let metadata_length = u32::from_be_bytes(
                plaintext[..4]
                    .try_into()
                    .expect("test request metadata length is present"),
            ) as usize;
            let metadata: serde_json::Value =
                serde_json::from_slice(&plaintext[4..4 + metadata_length]).unwrap();
            self.state.requests.lock().unwrap().push(metadata);
            self.state
                .request_ids
                .lock()
                .unwrap()
                .push(request_id.to_string());
            self.state
                .request_bodies
                .lock()
                .unwrap()
                .push(Bytes::copy_from_slice(&plaintext[4 + metadata_length..]));

            let response = self
                .state
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("test response was queued");
            let mut start = vec![1];
            start.extend(
                serde_json::to_vec(&serde_json::json!({
                    "status": response.status,
                    "headers": response.headers,
                }))
                .unwrap(),
            );
            let mut wire = frame_response_for_test(&secrets, request_id, 0, &start);
            let mut sequence = 1;
            if !response.body.is_empty() {
                let chunk = [&[2][..], response.body.as_ref()].concat();
                wire.extend(frame_response_for_test(
                    &secrets, request_id, sequence, &chunk,
                ));
                sequence += 1;
            }
            wire.extend(frame_response_for_test(
                &secrets,
                request_id,
                sequence,
                &[3],
            ));
            if let Some(transform) = self.transform {
                wire = transform(wire);
            }
            let response_template = ResponseTemplate::new(200)
                .insert_header("content-type", REQUEST_CONTENT_TYPE)
                .set_body_bytes(wire);
            match response.delay {
                Some(delay) => response_template.set_delay(delay),
                None => response_template,
            }
        }
    }

    #[test]
    fn recovery_hint_requires_exact_single_contract_and_code_headers() {
        use super::super::SessionRecoveryHint;
        let mut headers = header::HeaderMap::new();
        for (code, expected) in [
            ("session_not_found", SessionRecoveryHint::SessionNotFound),
            (
                "request_decryption_failed",
                SessionRecoveryHint::RequestDecryptionFailed,
            ),
        ] {
            headers.insert(ERROR_CONTRACT_HEADER, "1".parse().unwrap());
            headers.insert(ERROR_CODE_HEADER, code.parse().unwrap());
            assert_eq!(
                session_recovery_hint(reqwest::StatusCode::BAD_REQUEST, &headers),
                Some(expected)
            );
            for status in [200, 401, 403, 404, 409, 429, 500, 503] {
                assert_eq!(
                    session_recovery_hint(reqwest::StatusCode::from_u16(status).unwrap(), &headers),
                    None
                );
            }
            for name in [ERROR_CONTRACT_HEADER, ERROR_CODE_HEADER] {
                let valid = headers[name].clone();
                for invalid in [
                    "",
                    " ",
                    "1, 1",
                    "session_not_found,session_not_found",
                    "SESSION_NOT_FOUND",
                    "request_authentication_failed",
                ] {
                    headers.insert(name, invalid.parse().unwrap());
                    assert_eq!(
                        session_recovery_hint(reqwest::StatusCode::BAD_REQUEST, &headers),
                        None
                    );
                }
                headers.insert(name, header::HeaderValue::from_bytes(&[0xff]).unwrap());
                assert_eq!(
                    session_recovery_hint(reqwest::StatusCode::BAD_REQUEST, &headers),
                    None
                );
                headers.remove(name);
                assert_eq!(
                    session_recovery_hint(reqwest::StatusCode::BAD_REQUEST, &headers),
                    None
                );
                headers.insert(name, valid.clone());
                headers.append(name, valid.clone());
                assert_eq!(
                    session_recovery_hint(reqwest::StatusCode::BAD_REQUEST, &headers),
                    None
                );
                headers.insert(name, valid);
            }
        }
    }

    fn test_session() -> TransportV2Session {
        TransportV2Session::from_secrets(session_from_shared_for_test(
            [0x44; 32],
            HandshakeTranscript::new([0x11; 32], [0x22; 32], [0x33; 32]),
        ))
    }

    fn test_attestation_document(pcr0: Option<Vec<u8>>) -> AttestationDocument {
        let mut pcrs = HashMap::new();
        if let Some(pcr0) = pcr0 {
            pcrs.insert(0, pcr0);
        }
        AttestationDocument {
            module_id: "test-module".to_string(),
            timestamp: 1,
            digest: "SHA384".to_string(),
            pcrs,
            certificate: Vec::new(),
            cabundle: Vec::new(),
            public_key: None,
            user_data: None,
            nonce: None,
        }
    }

    #[test]
    fn only_exact_http_loopback_uses_mock_attestation() {
        for url in [
            "http://localhost:3000",
            "http://localhost.:3000",
            "http://127.0.0.1:3000",
            "http://[::1]:3000",
        ] {
            assert!(canonical_base_url(url.into()).unwrap().1, "{url}");
        }
        assert!(
            !canonical_base_url("https://localhost:3000".into())
                .unwrap()
                .1
        );
        for url in [
            "http://example.com",
            "http://localhost.example.com",
            "http://127.0.0.1.example.com",
            "http://0.0.0.0:3000",
            "https://user@example.com",
            "https://example.com?redirect=http://localhost",
            "https://example.com#localhost",
        ] {
            assert!(canonical_base_url(url.into()).is_err(), "{url}");
        }
        assert_eq!(
            canonical_base_url("http://10.0.2.2:3000".into()).is_ok(),
            cfg!(target_os = "android")
        );
    }

    fn release_pcrs() -> HashMap<usize, Vec<u8>> {
        [
            "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce",
            "fd4f3c58b46537910b09bcc0a8de26f7032d166e9cd6d7ed443405981ec1d4216cbdbee32b5447fc2163622e8fa1734b",
            "6c717c63612ec1850eb0977a1a95959f4eae0c7fcf80f1e067c1c156677d1e01911f07ae0558176c9ad13cee02d9bb36",
        ]
        .into_iter()
        .enumerate()
        .map(|(index, pcr)| (index, hex::decode(pcr).unwrap()))
        .collect()
    }

    fn release_policy(
        environment: crate::pcr::Pcr0Environment,
        pcrs: &HashMap<usize, Vec<u8>>,
    ) -> Pcr0TrustPolicy {
        let pcr0 = hex::encode(pcrs.get(&0).expect("release fixture supplies PCR0"));
        Pcr0TrustPolicy::official_for(environment)
            .with_additional_pcr0s([pcr0])
            .unwrap()
            .without_remote_history()
    }

    fn static_allowlist_policy(pcrs: &HashMap<usize, Vec<u8>>) -> Pcr0TrustPolicy {
        let pcr0 = hex::encode(pcrs.get(&0).expect("release fixture supplies PCR0"));
        Pcr0TrustPolicy::from_static_allowlist([pcr0]).unwrap()
    }

    async fn authenticated_session_client(
        environment: crate::pcr::Pcr0Environment,
        pcrs: HashMap<usize, Vec<u8>>,
    ) -> (
        TransportV2Client,
        MockServer,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        let policy = release_policy(environment, &pcrs);
        authenticated_session_client_with_policy(policy, pcrs).await
    }

    async fn authenticated_session_client_with_policy(
        policy: Pcr0TrustPolicy,
        pcrs: HashMap<usize, Vec<u8>>,
    ) -> (
        TransportV2Client,
        MockServer,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        let server = measured_session_server().await;
        let client = TransportV2Client::new(server.uri(), policy).unwrap();
        let (client, authenticated) = with_fixture_attestation(client, pcrs);
        (client, server, authenticated)
    }

    /// An authenticated session client that observes releases through a
    /// clone of `verifier`, as every client of one application would.
    async fn authenticated_session_client_sharing(
        verifier: &ReleaseVerifier,
        pcrs: HashMap<usize, Vec<u8>>,
    ) -> (
        TransportV2Client,
        MockServer,
        Arc<std::sync::atomic::AtomicBool>,
    ) {
        let server = measured_session_server().await;
        let policy = release_policy(verifier.environment(), &pcrs);
        let client =
            TransportV2Client::with_release_verifier(server.uri(), policy, Some(verifier.clone()))
                .unwrap();
        let (client, authenticated) = with_fixture_attestation(client, pcrs);
        (client, server, authenticated)
    }

    async fn measured_session_server() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    fn with_fixture_attestation(
        client: TransportV2Client,
        pcrs: HashMap<usize, Vec<u8>>,
    ) -> (TransportV2Client, Arc<std::sync::atomic::AtomicBool>) {
        use std::sync::atomic::{AtomicBool, Ordering};

        let authenticated = Arc::new(AtomicBool::new(false));
        let authenticated_by_verifier = Arc::clone(&authenticated);
        let client = client.with_attestation_verifier_for_test(move |document, challenge| {
            let mut document = parse_mock_attestation(document)?;
            let has_expected_nonce = document.nonce.as_deref() == Some(challenge);
            if !has_expected_nonce {
                return Err(TransportV2Error::AttestationRejected);
            }
            // This callback represents the successful verifier boundary,
            // including measurements returned by a real Nitro verifier.
            // The real PCR0 and transcript gates still run below it.
            document.pcrs = pcrs.clone();
            authenticated_by_verifier.store(true, Ordering::Release);
            Ok(document)
        });
        (client, authenticated)
    }

    fn verified_observer_result() -> ReleaseVerificationResult {
        ReleaseVerificationResult {
            outcome: crate::release_verification::ReleaseVerificationOutcome::Verified,
            category: "verified",
            source: crate::release_verification::ReleaseBundleSource::Embedded,
            tlog_verified: true,
            refresh_error: None,
            identity: Some(crate::release_verification::ReleaseVerificationIdentity {
                environment: crate::pcr::Pcr0Environment::Development,
                pcr0: "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce".to_owned(),
                repository: "https://github.com/MaplePrivacyLabs/Maple".to_owned(),
                commit: "3c5a3ea9622b7dcce427395752c4f5ae59d4d116".to_owned(),
                build_run_id: "46558988768".to_owned(),
                build_run_attempt: 1,
                log_index: 225908687,
            }),
        }
    }

    // Bounds every wait in these tests so a broken implementation fails
    // instead of hanging the suite; each wait ends on a signal or result,
    // never on elapsed time.
    const HANG_GUARD: Duration = Duration::from_secs(5);
    const RESULT_POLL_INTERVAL: Duration = Duration::from_millis(5);
    // Backstop bound on how long the mock server thread may sit in `respond`
    // waiting for the gate; normally the test releases it first.
    const BUNDLE_GATE_TIMEOUT: Duration = Duration::from_secs(10);

    async fn completed_release_result(client: &TransportV2Client) -> ReleaseVerificationResult {
        tokio::time::timeout(HANG_GUARD, async {
            loop {
                if let Some(result) = client.last_release_verification() {
                    return result;
                }
                tokio::time::sleep(RESULT_POLL_INTERVAL).await;
            }
        })
        .await
        .expect("completed release result becomes readable")
    }

    #[derive(Clone, Default)]
    struct CapturedLog(Arc<StdMutex<Vec<u8>>>);

    impl std::io::Write for CapturedLog {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let mut captured = self.0.lock().unwrap();
            captured.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn release_document() -> AttestationDocument {
        AttestationDocument {
            module_id: "local-test".to_owned(),
            timestamp: 0,
            digest: "SHA384".to_owned(),
            pcrs: release_pcrs(),
            certificate: Vec::new(),
            cabundle: Vec::new(),
            public_key: None,
            user_data: None,
            nonce: None,
        }
    }

    #[tokio::test]
    async fn verified_release_log_names_the_environment_and_authenticated_pcr0() {
        let verifier = ReleaseVerifier::new(crate::pcr::Pcr0Environment::Development).unwrap();
        let result = verifier.observe(&release_document()).await;
        assert_eq!(
            result.outcome,
            crate::release_verification::ReleaseVerificationOutcome::Verified
        );

        let captured = CapturedLog::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, || log_release_result(&result));

        let logged = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        let expected_pcr0 = hex::encode(&release_pcrs()[&0]);
        assert!(logged.contains("release verification observation completed"));
        assert!(logged.contains("environment=\"development\""));
        assert!(logged.contains(&format!("pcr0=\"{expected_pcr0}\"")));
        assert!(logged.contains("source=Embedded"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn authenticated_session_starts_injected_observer_after_checks_without_waiting() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::sync::Notify;

        let (client, _server, authenticated) =
            authenticated_session_client(crate::pcr::Pcr0Environment::Development, release_pcrs())
                .await;
        let calls = Arc::new(AtomicUsize::new(0));
        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let observer_calls = Arc::clone(&calls);
        let observer_started = Arc::clone(&started);
        let observer_finish = Arc::clone(&finish);
        let authenticated_before_observer = Arc::clone(&authenticated);
        let client = client.with_release_observer_for_test(move |_document| {
            assert!(authenticated_before_observer.load(Ordering::Acquire));
            observer_calls.fetch_add(1, Ordering::SeqCst);
            let observer_finish = Arc::clone(&observer_finish);
            let observer_started = Arc::clone(&observer_started);
            async move {
                observer_started.notify_one();
                observer_finish.notified().await;
                verified_observer_result()
            }
        });
        // The observer parks on `finish`, which is only notified after the
        // assertions below, so establishment returning at all is the proof.
        let session = tokio::time::timeout(HANG_GUARD, client.establish_session())
            .await
            .expect("a blocked observer cannot hold establishment past the hang guard")
            .unwrap();
        tokio::time::timeout(HANG_GUARD, started.notified())
            .await
            .expect("the blocked observer still starts");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(authenticated.load(Ordering::Acquire));
        assert!(client.last_release_verification().is_none());

        finish.notify_one();
        let result = completed_release_result(&client).await;
        assert_eq!(
            result.outcome,
            crate::release_verification::ReleaseVerificationOutcome::Verified
        );
        drop(session);
    }

    // Answers the bundle request only after the test releases the gate.
    // Wiremock calls `respond` synchronously on its own server thread, so
    // blocking here never starves the test runtime.
    struct GatedBundleResponder {
        bundle: Vec<u8>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl Respond for GatedBundleResponder {
        fn respond(&self, _request: &Request) -> ResponseTemplate {
            let released = self
                .release
                .lock()
                .unwrap()
                .recv_timeout(BUNDLE_GATE_TIMEOUT)
                .is_ok();
            if released {
                return ResponseTemplate::new(200).set_body_bytes(self.bundle.clone());
            }
            ResponseTemplate::new(500)
        }
    }

    const DEVELOPMENT_BUNDLE: &[u8] = include_bytes!(
        "../../assets/release/development/9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce.json"
    );

    fn release_bundle_path() -> String {
        format!("/{}.json", hex::encode(&release_pcrs()[&0]))
    }

    /// A bundle host that holds the one expected bundle request until the
    /// returned sender releases it. Bind the pair as `(server, sender)` so the
    /// sender drops first on unwind, which unblocks a responder parked in
    /// `respond` instead of deadlocking `MockServer::drop`.
    async fn gated_bundle_server() -> (MockServer, std::sync::mpsc::Sender<()>) {
        let bundle_server = MockServer::start().await;
        let (release_bundle, bundle_gate) = std::sync::mpsc::channel::<()>();
        Mock::given(method("GET"))
            .and(path(release_bundle_path()))
            .respond_with(GatedBundleResponder {
                bundle: DEVELOPMENT_BUNDLE.to_vec(),
                release: std::sync::Mutex::new(bundle_gate),
            })
            .expect(1)
            .mount(&bundle_server)
            .await;
        (bundle_server, release_bundle)
    }

    async fn bundle_requests(bundle_server: &MockServer) -> usize {
        let requests = bundle_server.received_requests().await;
        requests.expect("request recording is enabled").len()
    }

    async fn wait_for_flight_waiters(verifier: &ReleaseVerifier, expected: usize) {
        let document = release_document();
        tokio::time::timeout(HANG_GUARD, async {
            while verifier.flight_waiters(&document) != expected {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("timed out waiting for {expected} release observers"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocked_bundle_host_does_not_delay_session_establishment() {
        let (bundle_server, release_bundle) = gated_bundle_server().await;
        let verifier =
            ReleaseVerifier::fetching_for_test(Url::parse(&bundle_server.uri()).unwrap());
        let (client, _session_server, authenticated) =
            authenticated_session_client_sharing(&verifier, release_pcrs()).await;

        // The gate stays closed until establish_session has returned, so the
        // bundle host cannot answer before then; the hang guard fails the
        // test if establishment somehow waits for it.
        let session = tokio::time::timeout(HANG_GUARD, client.establish_session())
            .await
            .expect("a blocked bundle host cannot hold establishment past the hang guard")
            .unwrap();
        assert!(authenticated.load(std::sync::atomic::Ordering::Acquire));
        assert!(client.last_release_verification().is_none());
        release_bundle.send(()).expect("release the bundle gate");
        let result = completed_release_result(&client).await;
        assert_eq!(result.outcome, ReleaseVerificationOutcome::Verified);
        assert_eq!(result.source, ReleaseBundleSource::Remote);
        assert!(result.tlog_verified);
        drop(session);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn clients_sharing_a_verifier_reuse_its_verified_release() {
        let bundle_server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(release_bundle_path()))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(DEVELOPMENT_BUNDLE))
            .expect(1)
            .mount(&bundle_server)
            .await;
        let verifier =
            ReleaseVerifier::fetching_for_test(Url::parse(&bundle_server.uri()).unwrap());
        let (first_client, _first_server, _) =
            authenticated_session_client_sharing(&verifier, release_pcrs()).await;
        let (second_client, _second_server, _) =
            authenticated_session_client_sharing(&verifier, release_pcrs()).await;

        let _first_session = first_client.establish_session().await.unwrap();
        let first = completed_release_result(&first_client).await;
        assert_eq!(first.outcome, ReleaseVerificationOutcome::Verified);
        assert_eq!(first.source, ReleaseBundleSource::Remote);

        let _second_session = second_client.establish_session().await.unwrap();
        let second = completed_release_result(&second_client).await;
        assert_eq!(second.outcome, ReleaseVerificationOutcome::Verified);
        assert_eq!(second.source, ReleaseBundleSource::Cache);
        assert_eq!(bundle_requests(&bundle_server).await, 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn overlapping_clients_share_one_bundle_fetch_and_verification() {
        let (bundle_server, release_bundle) = gated_bundle_server().await;
        let worker_starts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let verifier =
            ReleaseVerifier::fetching_for_test(Url::parse(&bundle_server.uri()).unwrap())
                .with_worker_start_counter(Arc::clone(&worker_starts));
        let (first_client, _first_server, _) =
            authenticated_session_client_sharing(&verifier, release_pcrs()).await;
        let (second_client, _second_server, _) =
            authenticated_session_client_sharing(&verifier, release_pcrs()).await;

        let _first_session = first_client.establish_session().await.unwrap();
        wait_for_flight_waiters(&verifier, 1).await;
        let _second_session = second_client.establish_session().await.unwrap();
        wait_for_flight_waiters(&verifier, 2).await;
        release_bundle.send(()).expect("release the bundle gate");

        let first = completed_release_result(&first_client).await;
        let second = completed_release_result(&second_client).await;
        assert_eq!(first.outcome, ReleaseVerificationOutcome::Verified);
        assert_eq!(first.source, ReleaseBundleSource::Remote);
        assert_eq!(second.outcome, ReleaseVerificationOutcome::Verified);
        assert_eq!(second.source, ReleaseBundleSource::Cache);
        assert_eq!(bundle_requests(&bundle_server).await, 1);
        assert_eq!(worker_starts.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_one_client_leaves_the_shared_observation_running() {
        let (bundle_server, release_bundle) = gated_bundle_server().await;
        let verifier =
            ReleaseVerifier::fetching_for_test(Url::parse(&bundle_server.uri()).unwrap());
        let (first_client, _first_server, _) =
            authenticated_session_client_sharing(&verifier, release_pcrs()).await;
        let (second_client, _second_server, _) =
            authenticated_session_client_sharing(&verifier, release_pcrs()).await;

        let first_session = first_client.establish_session().await.unwrap();
        wait_for_flight_waiters(&verifier, 1).await;
        let _second_session = second_client.establish_session().await.unwrap();
        wait_for_flight_waiters(&verifier, 2).await;
        // Dropping the client that started the fetch aborts its observation.
        drop(first_session);
        drop(first_client);
        wait_for_flight_waiters(&verifier, 1).await;
        release_bundle.send(()).expect("release the bundle gate");

        let second = completed_release_result(&second_client).await;
        assert_eq!(second.outcome, ReleaseVerificationOutcome::Verified);
        assert!(second.tlog_verified);
        assert_eq!(bundle_requests(&bundle_server).await, 1);
    }

    #[test]
    fn release_verifier_for_another_environment_is_rejected() {
        let verifier = ReleaseVerifier::new(crate::pcr::Pcr0Environment::Development).unwrap();
        let production = Pcr0TrustPolicy::official_for(crate::pcr::Pcr0Environment::Production);
        let client = TransportV2Client::with_release_verifier(
            "https://enclave.example.test".into(),
            production,
            Some(verifier),
        );
        assert!(matches!(
            client,
            Err(TransportV2Error::InvalidConfiguration)
        ));
    }

    #[test]
    fn static_allowlist_cannot_be_paired_with_a_release_verifier() {
        let verifier = ReleaseVerifier::new(crate::pcr::Pcr0Environment::Development).unwrap();
        let policy = static_allowlist_policy(&release_pcrs());
        let client = TransportV2Client::with_release_verifier(
            "https://enclave.example.test".into(),
            policy,
            Some(verifier),
        );
        assert!(matches!(
            client,
            Err(TransportV2Error::InvalidConfiguration)
        ));
    }

    #[test]
    fn official_policy_cannot_skip_its_release_verifier() {
        let development = Pcr0TrustPolicy::official_for(crate::pcr::Pcr0Environment::Development);
        let client = TransportV2Client::with_release_verifier(
            "https://enclave.example.test".into(),
            development,
            None,
        );
        assert!(matches!(
            client,
            Err(TransportV2Error::InvalidConfiguration)
        ));
    }

    #[tokio::test]
    async fn loopback_session_never_starts_release_observation() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .expect(0)
            .mount(&server)
            .await;
        let client = TransportV2Client::new(
            server.uri(),
            release_policy(crate::pcr::Pcr0Environment::Development, &release_pcrs()),
        )
        .unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let observer_calls = Arc::clone(&calls);
        let client = client.with_release_observer_for_test(move |_document| {
            observer_calls.fetch_add(1, Ordering::SeqCst);
            async { verified_observer_result() }
        });
        assert!(client.use_mock_attestation);
        client.establish_session().await.unwrap();
        assert!(client
            .release_observations
            .state
            .tasks
            .lock()
            .unwrap()
            .is_empty());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(client.last_release_verification().is_none());
    }

    #[test]
    fn static_allowlist_client_has_no_release_verifier() {
        // The release verifier is the only component that contacts the
        // release bundle host, so without one no bundle request can be made.
        let policy = static_allowlist_policy(&release_pcrs());
        let client = TransportV2Client::new("https://enclave.example.test".into(), policy).unwrap();
        assert!(client.release_verifier.is_none());
    }

    #[tokio::test]
    async fn static_allowlist_session_never_starts_release_observation() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let pcrs = release_pcrs();
        let policy = static_allowlist_policy(&pcrs);
        let (client, _server, authenticated) =
            authenticated_session_client_with_policy(policy, pcrs).await;
        let calls = Arc::new(AtomicUsize::new(0));
        let observer_calls = Arc::clone(&calls);
        let client = client.with_release_observer_for_test(move |_document| {
            observer_calls.fetch_add(1, Ordering::SeqCst);
            async { verified_observer_result() }
        });

        client.establish_session().await.unwrap();

        assert!(authenticated.load(Ordering::Acquire));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert!(client
            .release_observations
            .state
            .tasks
            .lock()
            .unwrap()
            .is_empty());
        assert!(client.last_release_verification().is_none());
    }

    #[tokio::test]
    async fn static_allowlist_session_logs_no_release_verification() {
        let pcrs = release_pcrs();
        let policy = static_allowlist_policy(&pcrs);
        let (client, _server, _) = authenticated_session_client_with_policy(policy, pcrs).await;
        let client =
            client.with_release_observer_for_test(|_document| async { verified_observer_result() });
        let captured = CapturedLog::default();
        let writer = captured.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        // This test runs on a single-threaded runtime, so any observation task
        // would run on this thread and log through this subscriber.
        let _log_capture = tracing::subscriber::set_default(subscriber);

        client.establish_session().await.unwrap();
        // Run anything that was scheduled to completion so a stray observation
        // has logged before the check below, rather than racing it.
        let scheduled: Vec<_> = client
            .release_observations
            .state
            .tasks
            .lock()
            .unwrap()
            .drain(..)
            .collect();
        for task in scheduled {
            task.await.unwrap();
        }

        let logged = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert!(!logged.contains("release verification"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn last_client_drop_cancels_observation_and_discards_its_pending_result() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use tokio::sync::Notify;

        struct CancelSignal {
            cancelled: Arc<AtomicBool>,
            signal: Arc<Notify>,
        }
        impl Drop for CancelSignal {
            fn drop(&mut self) {
                self.cancelled.store(true, Ordering::Release);
                self.signal.notify_one();
            }
        }

        let (client, _server, _) =
            authenticated_session_client(crate::pcr::Pcr0Environment::Development, release_pcrs())
                .await;
        let started = Arc::new(Notify::new());
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_signal = Arc::new(Notify::new());
        let completed = Arc::new(AtomicBool::new(false));
        let observer_started = Arc::clone(&started);
        let observer_cancelled = Arc::clone(&cancelled);
        let observer_cancelled_signal = Arc::clone(&cancelled_signal);
        let observer_completed = Arc::clone(&completed);
        let client = client.with_release_observer_for_test(move |_document| {
            let signal = CancelSignal {
                cancelled: Arc::clone(&observer_cancelled),
                signal: Arc::clone(&observer_cancelled_signal),
            };
            let observer_started = Arc::clone(&observer_started);
            let completed = Arc::clone(&observer_completed);
            async move {
                let _cancel_on_drop = signal;
                observer_started.notify_one();
                std::future::pending::<()>().await;
                completed.store(true, Ordering::Release);
                verified_observer_result()
            }
        });
        client.establish_session().await.unwrap();
        let cloned_client = client.clone();
        drop(client);
        tokio::time::timeout(HANG_GUARD, started.notified())
            .await
            .expect("another client clone keeps observation alive");
        let observation_state = Arc::clone(&cloned_client.release_observations.state);
        drop(cloned_client);
        tokio::time::timeout(HANG_GUARD, cancelled_signal.notified())
            .await
            .expect("last client drop aborts the observation task");
        assert!(cancelled.load(Ordering::Acquire));
        assert!(!completed.load(Ordering::Acquire));
        assert!(observation_state.last_result.read().unwrap().is_none());
    }

    #[tokio::test]
    async fn authenticated_development_session_stores_verified_release_result() {
        let (client, _server, _) =
            authenticated_session_client(crate::pcr::Pcr0Environment::Development, release_pcrs())
                .await;
        client.establish_session().await.unwrap();
        let result = completed_release_result(&client).await;
        assert_eq!(
            result.outcome,
            crate::release_verification::ReleaseVerificationOutcome::Verified
        );
        assert_eq!(
            result.source,
            crate::release_verification::ReleaseBundleSource::Embedded
        );
        assert!(result.tlog_verified);
    }

    #[tokio::test]
    async fn authenticated_session_survives_release_measurement_rejection() {
        let mut pcrs = release_pcrs();
        pcrs.get_mut(&1).unwrap()[0] ^= 1;
        let (client, _server, _) =
            authenticated_session_client(crate::pcr::Pcr0Environment::Development, pcrs).await;
        client.establish_session().await.unwrap();
        let result = completed_release_result(&client).await;
        assert_eq!(
            result.outcome,
            crate::release_verification::ReleaseVerificationOutcome::Rejected
        );
        assert_eq!(result.category, "statement-measurement-mismatch");
    }

    #[tokio::test]
    async fn authenticated_production_session_stores_verified_release_result() {
        let pcrs = [
            "1441e85edceb363a853f1ced82ba9d4576ff4fa35651efd22619da6657769dab71cdacc3062a6327f948e7d39cb8da05",
            "e83dc536d4cf82daf0e0821e7fdbddf25cd76090602cb67bef7c9d5ab2914417ee6a94bd0c9c1e7ed15a3c3c3bfcc0a3",
            "8ca95eee5f8da7a7d7f8bc806ec3ebc07a23b1aa16fea4074a2214b1a6cf75b07e547bc21a052f887bdd8ad963e33357",
        ].into_iter().enumerate().map(|(index, pcr)| (index, hex::decode(pcr).unwrap())).collect();
        let (client, _server, _) =
            authenticated_session_client(crate::pcr::Pcr0Environment::Production, pcrs).await;
        client.establish_session().await.unwrap();
        let result = completed_release_result(&client).await;
        assert_eq!(
            result.outcome,
            crate::release_verification::ReleaseVerificationOutcome::Verified
        );
        assert_eq!(
            result.source,
            crate::release_verification::ReleaseBundleSource::Embedded
        );
    }

    #[tokio::test]
    async fn one_round_mock_handshake_binds_both_keys_and_binary_challenge() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
        let session = client.establish_session().await.unwrap();
        assert_eq!(session.encoded_id().len(), 32);
        assert!(session.prepare_request_id().is_ok());
    }

    #[tokio::test]
    async fn attestation_challenge_routing_key_is_reused_for_the_session_request() {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_json_response(200, serde_json::json!({"ok": true}));
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(state.request_responder())
            .expect(1)
            .mount(&server)
            .await;

        let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
        let session = client.establish_session().await.unwrap();
        let request =
            LogicalRequest::new(None, None, Method::GET, "/v1/models".into(), vec![], None)
                .unwrap();
        let mut response = client.send(&session, request).await.unwrap();
        while let Some(event) = response.next().await {
            event.unwrap();
        }

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        let session_routing_key = requests[0]
            .headers
            .get(ROUTING_KEY_HEADER)
            .unwrap()
            .to_str()
            .unwrap();
        let request_routing_key = requests[1]
            .headers
            .get(ROUTING_KEY_HEADER)
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(request_routing_key, session_routing_key);
        let session_body: serde_json::Value = serde_json::from_slice(&requests[0].body).unwrap();
        assert_eq!(session_body["challenge"], session_routing_key);
        let decoded = STANDARD.decode(session_routing_key).unwrap();
        assert_eq!(decoded.len(), HANDSHAKE_CHALLENGE_BYTES);
        assert_eq!(STANDARD.encode(decoded), session_routing_key);
        assert!(session_routing_key.ends_with('='));
        let hello = &requests[0];
        assert_eq!(hello.url.query(), None);
        assert_eq!(hello.headers[header::CONTENT_TYPE], SESSION_CONTENT_TYPE);
        for forbidden in [
            "authorization",
            "proxy-authorization",
            "cookie",
            "content-encoding",
        ] {
            assert!(!hello.headers.contains_key(forbidden));
        }
        let share = session_body["key_shares"][0]["key_share"].as_str().unwrap();
        assert_eq!(
            session_body,
            json!({
                "version": 3,
                "challenge": session_routing_key,
                "key_shares": [{"key_exchange": "X25519MLKEM768", "key_share": share}],
            })
        );
        let client_share = STANDARD.decode(share).unwrap();
        assert_eq!(client_share.len(), X25519MlKem768::CLIENT_SHARE_BYTES);
        assert_eq!(STANDARD.encode(client_share), share);
    }

    async fn session_fixture(
        respond: impl Fn(&Request) -> CreateSessionResponse + Send + Sync + 'static,
    ) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(move |request: &Request| {
                ResponseTemplate::new(200).set_body_json(respond(request))
            })
            .expect(1)
            .mount(&server)
            .await;
        server
    }

    fn client_with_release_observation_forbidden(server: &MockServer) -> TransportV2Client {
        let policy = release_policy(crate::pcr::Pcr0Environment::Development, &release_pcrs());
        TransportV2Client::new(server.uri(), policy)
            .unwrap()
            .with_release_observer_for_test(|_| -> std::future::Ready<ReleaseVerificationResult> {
                panic!("unexpected release observation")
            })
    }

    #[tokio::test]
    async fn nitro_authentication_rejects_before_decoding_server_hello() {
        let server = session_fixture(|request| {
            let (mut response, _) = answer_session(request, encode_server_hello);
            response.server_hello = "!".into();
            response
        })
        .await;
        let mut client = client_with_release_observation_forbidden(&server);
        // Exercise the real Nitro verifier against an unsigned fixture.
        client.use_mock_attestation = false;
        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::AttestationRejected)
        ));
    }

    #[tokio::test]
    async fn pcr_policy_rejects_before_decoding_server_hello() {
        let server = session_fixture(|request| {
            let (mut response, _) = answer_session(request, encode_server_hello);
            response.server_hello = "!".into();
            response
        })
        .await;
        let client = client_with_release_observation_forbidden(&server)
            .with_attestation_verifier_for_test(|document, _| {
                let mut document = parse_mock_attestation(document)?;
                document.pcrs.insert(0, vec![0x43; 48]);
                Ok(document)
            });
        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::AttestationRejected)
        ));
    }

    #[tokio::test]
    async fn transcript_rejects_tampered_hello_before_json_parsing() {
        let server = session_fixture(|request| {
            let (mut response, _) = answer_session(request, encode_server_hello);
            response.server_hello = STANDARD.encode(b"invalid JSON");
            response
        })
        .await;
        let client = client_with_release_observation_forbidden(&server)
            .with_attestation_verifier_for_test(|document, _| {
                let mut document = parse_mock_attestation(document)?;
                document.pcrs = release_pcrs();
                Ok(document)
            });
        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::AttestationRejected)
        ));
    }

    #[tokio::test]
    async fn transcript_covers_exact_request_and_server_hello_bytes() {
        for changed_message in ["request body", "server hello"] {
            let server = session_fixture(move |request| {
                let (mut response, _) = answer_session(request, encode_server_hello);
                let mut server_hello = STANDARD.decode(&response.server_hello).unwrap();
                if changed_message == "server hello" {
                    server_hello.push(b' ');
                    response.server_hello = STANDARD.encode(server_hello);
                } else {
                    let mut other_body = request.body.clone();
                    other_body.push(b' ');
                    let hash = v3_transcript_hash(&other_body, &server_hello).unwrap();
                    response.attestation_document = mock_document(
                        &request_challenge(request),
                        v3_attestation_user_data(&hash),
                        Some(CborValue::Null),
                    );
                }
                response
            })
            .await;
            let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
            assert!(
                matches!(
                    client.establish_session().await,
                    Err(TransportV2Error::AttestationRejected)
                ),
                "{changed_message} whitespace must affect the transcript"
            );
        }
    }

    #[tokio::test]
    async fn mock_attestation_requires_explicit_null_public_key() {
        for public_key in [
            None,
            Some(CborValue::Integer(1.into())),
            Some(CborValue::Bytes(vec![0; 32])),
        ] {
            let server = session_fixture(move |request| {
                let (mut response, _) = answer_session(request, encode_server_hello);
                let document = parse_mock_attestation(&response.attestation_document).unwrap();
                response.attestation_document = mock_document(
                    &document.nonce.unwrap(),
                    document.user_data.unwrap(),
                    public_key.clone(),
                );
                response
            })
            .await;
            let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
            assert!(matches!(
                client.establish_session().await,
                Err(TransportV2Error::AttestationRejected)
            ));
        }
    }

    #[test]
    fn mock_attestation_rejects_repeated_public_key() {
        let fields = vec![
            (
                CborValue::Text("nonce".into()),
                CborValue::Bytes(vec![0; 32]),
            ),
            (
                CborValue::Text("user_data".into()),
                CborValue::Bytes(vec![0; 78]),
            ),
            (CborValue::Text("public_key".into()), CborValue::Null),
            (CborValue::Text("public_key".into()), CborValue::Null),
        ];
        let encoded = encode_mock_document(fields);

        assert!(matches!(
            parse_mock_attestation(&encoded),
            Err(TransportV2Error::AttestationRejected)
        ));
    }

    #[test]
    fn authenticated_transcript_requires_nonce_user_data_and_null_public_key() {
        let challenge = [0x11; HANDSHAKE_CHALLENGE_BYTES];
        let transcript_hash = [0x22; 32];
        let user_data = v3_attestation_user_data(&transcript_hash);
        let valid = AttestationDocument {
            nonce: Some(challenge.to_vec()),
            user_data: Some(user_data.clone()),
            ..test_attestation_document(None)
        };
        validate_attested_transcript(&valid, &challenge, &transcript_hash).unwrap();
        let mut wrong_nonce = challenge;
        wrong_nonce[0] ^= 1;
        let mut wrong_user_data = user_data;
        wrong_user_data[0] ^= 1;
        for document in [
            AttestationDocument {
                nonce: Some(wrong_nonce.to_vec()),
                ..valid.clone()
            },
            AttestationDocument {
                user_data: Some(wrong_user_data),
                ..valid.clone()
            },
            AttestationDocument {
                public_key: Some(Vec::new()),
                ..valid
            },
        ] {
            assert!(matches!(
                validate_attested_transcript(&document, &challenge, &transcript_hash),
                Err(TransportV2Error::AttestationRejected)
            ));
        }
    }

    #[tokio::test]
    async fn server_hello_accepts_and_binds_exact_json_with_extensions() {
        for extensions in [json!({}), json!({"future": 1})] {
            let server = session_fixture(move |request| {
                let (response, _) = answer_session(request, |share| {
                    serde_json::to_vec_pretty(&json!({
                        "extensions": extensions,
                        "key_exchange": share.key_exchange,
                        "key_share": share.key_share,
                    }))
                    .unwrap()
                });
                response
            })
            .await;
            let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
            client.establish_session().await.unwrap();
        }
    }

    #[test]
    fn server_hello_rejects_unknown_duplicate_fields_and_invalid_extensions() {
        let share = STANDARD.encode([0; X25519MlKem768::SERVER_SHARE_BYTES]);
        let exchange = X25519MlKem768::NAME;
        let fields = format!(r#""key_exchange":"{exchange}","key_share":"{share}""#);
        for other_fields in [
            r#""extensions":null"#,
            r#""extensions":[]"#,
            r#""extensions":1"#,
            r#""future":1"#,
            r#""extensions":{},"extensions":{}"#,
            r#""key_share":"duplicate""#,
        ] {
            let hello = format!("{{{fields},{other_fields}}}");
            assert!(
                parse_server_hello(hello.as_bytes()).is_err(),
                "unexpectedly accepted {other_fields}"
            );
        }
        let array = json!([exchange, share, {}]);
        assert!(parse_server_hello(&serde_json::to_vec(&array).unwrap()).is_err());
    }

    #[test]
    fn server_hello_requires_offered_exchange_and_canonical_share() {
        let share = STANDARD.encode([0; X25519MlKem768::SERVER_SHARE_BYTES]);
        let short_share = STANDARD.encode([0; X25519MlKem768::SERVER_SHARE_BYTES - 1]);
        for (exchange, share) in [
            ("X25519", share.as_str()),
            (X25519MlKem768::NAME, short_share.as_str()),
            (X25519MlKem768::NAME, share.trim_end_matches('=')),
        ] {
            let bytes = encode_server_hello(KeyShare {
                key_exchange: exchange,
                key_share: share.into(),
            });
            assert!(parse_server_hello(&bytes).is_err());
        }
    }

    #[tokio::test]
    async fn response_requires_canonical_server_hello_base64() {
        let server = session_fixture(|request| {
            let (mut response, _) = answer_session(request, encode_server_hello);
            let mut hello = STANDARD.decode(&response.server_hello).unwrap();
            // Ensure the canonical encoding requires padding.
            while hello.len() % 3 != 1 {
                hello.push(b' ');
            }
            let hash = v3_transcript_hash(&request.body, &hello).unwrap();
            response.attestation_document = mock_document(
                &request_challenge(request),
                v3_attestation_user_data(&hash),
                Some(CborValue::Null),
            );
            response.server_hello = STANDARD.encode(hello).trim_end_matches('=').into();
            response
        })
        .await;
        let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::InvalidSessionResponse)
        ));
    }

    #[tokio::test]
    async fn one_bit_ml_kem_ciphertext_flip_fails_session_confirmation() {
        let server = session_fixture(|request| {
            // The fixture binds the modified hello into both the document and
            // the session ID, but derives the latter with the encapsulated secret.
            let (response, _) = answer_session(request, |mut share| {
                let mut bytes = STANDARD.decode(&share.key_share).unwrap();
                bytes[0] ^= 1;
                share.key_share = STANDARD.encode(bytes);
                encode_server_hello(share)
            });
            response
        })
        .await;
        let client = client_with_release_observation_forbidden(&server)
            .with_attestation_verifier_for_test(|document, _| {
                let mut document = parse_mock_attestation(document)?;
                document.pcrs = release_pcrs();
                Ok(document)
            });
        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::InvalidSessionResponse)
        ));
    }

    #[tokio::test]
    async fn rejects_non_contributory_x25519_in_an_attested_share() {
        use crate::transport_v2::key_exchange::ML_KEM_768_CIPHERTEXT_BYTES;

        let server = session_fixture(|request| {
            let (response, _) = answer_session(request, |mut share| {
                let mut bytes = STANDARD.decode(&share.key_share).unwrap();
                bytes[ML_KEM_768_CIPHERTEXT_BYTES..].fill(0);
                share.key_share = STANDARD.encode(bytes);
                encode_server_hello(share)
            });
            response
        })
        .await;
        let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::NonContributoryKey)
        ));
    }

    #[tokio::test]
    async fn rejects_mismatched_session_id_after_a_valid_exchange() {
        let server = session_fixture(|request| {
            let (mut response, _) = answer_session(request, encode_server_hello);
            let replacement = if response.session_id.starts_with('0') {
                "1"
            } else {
                "0"
            };
            response.session_id.replace_range(..1, replacement);
            response
        })
        .await;
        let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::InvalidSessionResponse)
        ));
    }

    #[tokio::test]
    async fn verified_document_must_pass_the_configured_pcr0_policy() {
        let approved = vec![0x42; 48];
        let policy = Pcr0TrustPolicy::from_static_allowlist([hex::encode(&approved)]).unwrap();

        verify_attested_pcr0(&policy, &test_attestation_document(Some(approved)))
            .await
            .unwrap();
        assert!(matches!(
            verify_attested_pcr0(&policy, &test_attestation_document(Some(vec![0x43; 48]))).await,
            Err(TransportV2Error::AttestationRejected)
        ));
        assert!(matches!(
            verify_attested_pcr0(&policy, &test_attestation_document(None)).await,
            Err(TransportV2Error::AttestationRejected)
        ));
    }

    #[tokio::test]
    async fn rejected_v3_session_does_not_retry_or_fall_back() {
        for status in [400, 404] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/v3/session"))
                .respond_with(ResponseTemplate::new(status))
                .expect(1)
                .mount(&server)
                .await;

            let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
            assert!(matches!(
                client.establish_session().await,
                Err(TransportV2Error::UntrustedOuterResponse)
            ));
            let requests = server.received_requests().await.unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].url.path(), "/v3/session");
        }
    }

    #[tokio::test]
    async fn redirects_are_not_followed_during_session_setup() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(ResponseTemplate::new(307).insert_header("location", "/must-not-follow"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/must-not-follow"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;

        let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::UntrustedOuterResponse)
        ));
    }

    #[tokio::test]
    async fn request_outer_carries_only_transport_metadata_and_is_not_retried() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
        let request = LogicalRequest::new(
            Some(Credential::new(CredentialKind::ApiKey, "inside-only-secret".into()).unwrap()),
            None,
            Method::GET,
            "/v1/models".into(),
            vec![],
            None,
        )
        .unwrap();
        assert!(matches!(
            client.send(&test_session(), request).await,
            Err(TransportV2Error::UntrustedOuterResponse)
        ));

        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        let request = &requests[0];
        assert_eq!(
            request.headers.get("content-type").unwrap(),
            REQUEST_CONTENT_TYPE
        );
        assert_eq!(
            request.headers.get("x-session-id").unwrap(),
            "f7258fb103137c612baab47ced4a5a02"
        );
        assert_eq!(
            request
                .headers
                .get(ROUTING_KEY_HEADER)
                .unwrap()
                .to_str()
                .unwrap(),
            STANDARD.encode([0x11; HANDSHAKE_CHALLENGE_BYTES])
        );
        for forbidden in ["authorization", "proxy-authorization", "cookie"] {
            assert!(!request.headers.contains_key(forbidden));
        }
        assert!(request.body.len() >= MIN_REQUEST_RECORD_BYTES);
        assert!(!request
            .body
            .windows(b"inside-only-secret".len())
            .any(|window| window == b"inside-only-secret"));
    }

    #[tokio::test]
    async fn prepared_request_id_is_consumed_and_bound_to_its_session() {
        let server = MockServer::start().await;
        let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
        let first = test_session();
        let second = TransportV2Session::from_secrets(session_from_shared_for_test(
            [0x45; 32],
            HandshakeTranscript::new([0x11; 32], [0x22; 32], [0x33; 32]),
        ));
        let prepared = first.prepare_request_id().unwrap();
        assert_eq!(prepared.encoded().len(), 32);
        let request =
            LogicalRequest::new(None, None, Method::GET, "/v1/models".into(), vec![], None)
                .unwrap();
        assert!(matches!(
            client.send_with_id(&second, prepared, request).await,
            Err(TransportV2Error::InvalidRequest)
        ));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn expired_sessions_fail_before_request_id_or_network_use() {
        let server = MockServer::start().await;
        let client = TransportV2Client::new(server.uri(), Pcr0TrustPolicy::default()).unwrap();
        let expired = TransportV2Session::from_secrets_with_expiry(
            session_from_shared_for_test(
                [0x44; 32],
                HandshakeTranscript::new([0x11; 32], [0x22; 32], [0x33; 32]),
            ),
            Instant::now(),
        );
        assert!(matches!(
            expired.prepare_request_id(),
            Err(TransportV2Error::SessionExpired)
        ));
        let request =
            LogicalRequest::new(None, None, Method::GET, "/v1/models".into(), vec![], None)
                .unwrap();
        assert!(matches!(
            client.send(&expired, request).await,
            Err(TransportV2Error::SessionExpired)
        ));
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    fn release_verification_headers(request: &Value) -> Vec<&str> {
        request["headers"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|header| {
                header["name"]
                    .as_str()
                    .unwrap()
                    .eq_ignore_ascii_case(RELEASE_VERIFICATION_HEADER)
            })
            .map(|header| header["value"].as_str().unwrap())
            .collect()
    }

    async fn authenticated_request_fixture(
        policy: Pcr0TrustPolicy,
        pcrs: HashMap<usize, Vec<u8>>,
        response_count: u64,
    ) -> (TransportV2Client, MockServer, TestV2ServerState) {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        for _ in 0..response_count {
            state.queue_json_response(200, json!({"ok": true}));
        }
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(state.request_responder())
            .expect(response_count)
            .mount(&server)
            .await;
        let client = TransportV2Client::new(server.uri(), policy).unwrap();
        let (client, _authenticated) = with_fixture_attestation(client, pcrs);
        (client, server, state)
    }

    async fn send_models_request(
        client: &TransportV2Client,
        session: &TransportV2Session,
        headers: Vec<LogicalHeader>,
    ) {
        let request =
            LogicalRequest::new(None, None, Method::GET, "/v1/models".into(), headers, None)
                .unwrap();
        let mut response = client.send(session, request).await.unwrap();
        while let Some(event) = response.next().await {
            event.unwrap();
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn report_only_latch_never_blocks_attaches_once_after_settlement_and_strips_spoofed_headers(
    ) {
        use tokio::sync::Notify;

        let pcrs = release_pcrs();
        let policy = release_policy(crate::pcr::Pcr0Environment::Development, &pcrs);
        let (mut client, server, state) = authenticated_request_fixture(policy, pcrs, 3).await;
        client.set_client_app(ClientApp::Work);

        let started = Arc::new(Notify::new());
        let finish = Arc::new(Notify::new());
        let observer_started = Arc::clone(&started);
        let observer_finish = Arc::clone(&finish);
        let client = client.with_release_observer_for_test(move |_document| {
            let observer_started = Arc::clone(&observer_started);
            let observer_finish = Arc::clone(&observer_finish);
            async move {
                observer_started.notify_one();
                observer_finish.notified().await;
                verified_observer_result()
            }
        });

        let session = tokio::time::timeout(HANG_GUARD, client.establish_session())
            .await
            .expect("session establishment does not wait for background observer")
            .unwrap();
        tokio::time::timeout(HANG_GUARD, started.notified())
            .await
            .expect("background observer starts");

        // Request 1 fires before settlement: must not block, must omit the
        // report header, and must strip caller-supplied copies.
        tokio::time::timeout(
            HANG_GUARD,
            send_models_request(
                &client,
                &session,
                vec![LogicalHeader::new(
                    RELEASE_VERIFICATION_HEADER.into(),
                    "spoofed-before".into(),
                )
                .unwrap()],
            ),
        )
        .await
        .expect("request before settlement does not block on background observer");

        // Let background verification settle, then send Request 2 and Request 3.
        finish.notify_one();
        let result = completed_release_result(&client).await;
        assert_eq!(result.outcome, ReleaseVerificationOutcome::Verified);

        send_models_request(
            &client,
            &session,
            vec![
                LogicalHeader::new(RELEASE_VERIFICATION_HEADER.into(), "spoofed-settled".into())
                    .unwrap(),
            ],
        )
        .await;
        send_models_request(
            &client,
            &session,
            vec![
                LogicalHeader::new(RELEASE_VERIFICATION_HEADER.into(), "spoofed-after".into())
                    .unwrap(),
            ],
        )
        .await;

        let captured = state.captured_requests();
        assert_eq!(captured.len(), 3);
        assert!(release_verification_headers(&captured[0]).is_empty());
        assert_eq!(
            release_verification_headers(&captured[1]),
            vec![
                "outcome=pass; source=embedded; reason=none; sdk=rust/5.1; app=work; platform=rust"
            ]
        );
        assert!(release_verification_headers(&captured[2]).is_empty());

        for outer in server.received_requests().await.unwrap() {
            assert!(!outer.headers.contains_key(RELEASE_VERIFICATION_HEADER));
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn report_only_latch_emits_failure_with_folded_refresh_error_once() {
        let pcrs = release_pcrs();
        let policy = release_policy(crate::pcr::Pcr0Environment::Development, &pcrs);
        let (client, _server, state) = authenticated_request_fixture(policy, pcrs, 2).await;
        let client = client.with_release_observer_for_test(|_document| async {
            ReleaseVerificationResult {
                outcome: ReleaseVerificationOutcome::Rejected,
                category: "tlog-unknown-log",
                source: ReleaseBundleSource::Remote,
                tlog_verified: false,
                refresh_error: Some("trust-refresh-failed"),
                identity: None,
            }
        });

        let session = client.establish_session().await.unwrap();
        let result = completed_release_result(&client).await;
        assert_eq!(result.outcome, ReleaseVerificationOutcome::Rejected);

        send_models_request(&client, &session, Vec::new()).await;
        send_models_request(&client, &session, Vec::new()).await;

        let captured = state.captured_requests();
        assert_eq!(captured.len(), 2);
        assert_eq!(
            release_verification_headers(&captured[0]),
            vec!["outcome=fail; source=fetched; reason=trust-refresh-failed; sdk=rust/5.1; app=other; platform=rust"]
        );
        assert!(release_verification_headers(&captured[1]).is_empty());
    }

    #[tokio::test]
    async fn enforcing_mode_accepts_valid_bundle_without_legacy_pcr0_history_and_latches_first_request(
    ) {
        let pcrs = release_pcrs();
        // Official development static roots do not include the test bundle's
        // PCR0, so disabling remote history proves legacy PCR0 approval rejects
        // while enforcing mode accepts on valid Sigstore release evidence alone.
        let strict_legacy_policy =
            Pcr0TrustPolicy::official_for(crate::pcr::Pcr0Environment::Development)
                .without_remote_history();

        let (report_only_client, _report_server, _) =
            authenticated_session_client_with_policy(strict_legacy_policy.clone(), pcrs.clone())
                .await;
        assert!(matches!(
            report_only_client.establish_session().await,
            Err(TransportV2Error::AttestationRejected)
        ));

        let (mut enforcing_client, server, state) =
            authenticated_request_fixture(strict_legacy_policy, pcrs, 2).await;
        enforcing_client.set_client_app(ClientApp::Work);
        let enforcing_client = enforcing_client
            .with_require_release_verification(true)
            .unwrap();

        let session = enforcing_client.establish_session().await.unwrap();
        let recorded = enforcing_client
            .last_release_verification()
            .expect("enforcing handshake records verification before returning");
        assert_eq!(recorded.outcome, ReleaseVerificationOutcome::Verified);
        assert_eq!(recorded.source, ReleaseBundleSource::Embedded);
        assert!(recorded.tlog_verified);

        send_models_request(&enforcing_client, &session, Vec::new()).await;
        send_models_request(&enforcing_client, &session, Vec::new()).await;

        let captured = state.captured_requests();
        assert_eq!(captured.len(), 2);
        assert_eq!(
            release_verification_headers(&captured[0]),
            vec![
                "outcome=pass; source=embedded; reason=none; sdk=rust/5.1; app=work; platform=rust"
            ]
        );
        assert!(release_verification_headers(&captured[1]).is_empty());
        for outer in server.received_requests().await.unwrap() {
            assert!(!outer.headers.contains_key(RELEASE_VERIFICATION_HEADER));
        }
    }

    fn mutated_development_bundle(mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
        let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
        mutate(&mut bundle);
        serde_json::to_vec(&bundle).unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn enforcing_mode_blocks_establish_session_on_invalid_sigstore_evidence() {
        let wrong_key_bundle = mutated_development_bundle(|bundle| {
            let signature = bundle["dsseEnvelope"]["signatures"][0]["sig"]
                .as_str()
                .unwrap();
            let mut decoded = STANDARD.decode(signature).unwrap();
            decoded[0] ^= 1;
            bundle["dsseEnvelope"]["signatures"][0]["sig"] =
                Value::String(STANDARD.encode(decoded));
        });
        let missing_inclusion_proof = mutated_development_bundle(|bundle| {
            bundle["verificationMaterial"]["tlogEntries"][0]
                .as_object_mut()
                .unwrap()
                .remove("inclusionProof");
        });
        let tampered_checkpoint = mutated_development_bundle(|bundle| {
            let envelope = &mut bundle["verificationMaterial"]["tlogEntries"][0]["inclusionProof"]
                ["checkpoint"]["envelope"];
            let original = envelope.as_str().unwrap();
            let mut lines: Vec<String> = original.lines().map(str::to_owned).collect();
            lines[0] = "forged.log.example - 12345".to_owned();
            *envelope = Value::String(lines.join("\n") + "\n");
        });
        let missing_timestamp = mutated_development_bundle(|bundle| {
            bundle["verificationMaterial"]["timestampVerificationData"]["rfc3161Timestamps"] =
                json!([]);
        });

        let cases = [
            (
                "wrong_signature",
                ResponseTemplate::new(200).set_body_bytes(wrong_key_bundle),
            ),
            (
                "missing_inclusion_proof",
                ResponseTemplate::new(200).set_body_bytes(missing_inclusion_proof),
            ),
            (
                "tampered_checkpoint",
                ResponseTemplate::new(200).set_body_bytes(tampered_checkpoint),
            ),
            (
                "missing_timestamp",
                ResponseTemplate::new(200).set_body_bytes(missing_timestamp),
            ),
            ("bundle_not_found", ResponseTemplate::new(404)),
            ("bundle_server_error", ResponseTemplate::new(500)),
        ];

        for (label, template) in cases {
            let bundle_server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path(release_bundle_path()))
                .respond_with(template)
                .expect(1)
                .mount(&bundle_server)
                .await;
            let verifier =
                ReleaseVerifier::fetching_for_test(Url::parse(&bundle_server.uri()).unwrap());
            let (client, _session_server, _) =
                authenticated_session_client_sharing(&verifier, release_pcrs()).await;
            let client = client.with_require_release_verification(true).unwrap();

            let err = client
                .establish_session()
                .await
                .expect_err(&format!("enforcing mode must reject {label}"));
            assert!(
                matches!(err, TransportV2Error::ReleaseVerificationFailed(_)),
                "unexpected error for {label}: {err:?}"
            );
            let recorded = client
                .last_release_verification()
                .expect("failed enforcing check records rejection");
            assert_eq!(recorded.outcome, ReleaseVerificationOutcome::Rejected);
        }
    }

    #[tokio::test]
    async fn enforcing_mode_blocks_establish_session_on_tampered_pcr() {
        let mut pcrs = release_pcrs();
        pcrs.get_mut(&1).unwrap()[0] ^= 1;
        let (client, _server, _) =
            authenticated_session_client(crate::pcr::Pcr0Environment::Development, pcrs).await;
        let client = client.with_require_release_verification(true).unwrap();

        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::ReleaseVerificationFailed(
                "statement-measurement-mismatch"
            ))
        ));
    }

    #[tokio::test]
    async fn enforcing_mode_blocks_when_tlog_is_not_verified() {
        let (client, _server, _) =
            authenticated_session_client(crate::pcr::Pcr0Environment::Development, release_pcrs())
                .await;
        let client = client
            .with_require_release_verification(true)
            .unwrap()
            .with_release_observer_for_test(|_document| async {
                ReleaseVerificationResult {
                    outcome: ReleaseVerificationOutcome::Verified,
                    category: "verified",
                    source: ReleaseBundleSource::Embedded,
                    tlog_verified: false,
                    refresh_error: None,
                    identity: None,
                }
            });

        assert!(matches!(
            client.establish_session().await,
            Err(TransportV2Error::ReleaseVerificationFailed(
                "verifier-failed"
            ))
        ));
    }

    #[tokio::test]
    async fn enforcing_mode_still_requires_nitro_attestation_and_transcript_binding() {
        let unsigned_server = session_fixture(|request| {
            let (mut response, _) = answer_session(request, encode_server_hello);
            response.server_hello = "!".into();
            response
        })
        .await;
        let mut unsigned_client = client_with_release_observation_forbidden(&unsigned_server)
            .with_require_release_verification(true)
            .unwrap();
        unsigned_client.use_mock_attestation = false;
        assert!(matches!(
            unsigned_client.establish_session().await,
            Err(TransportV2Error::AttestationRejected)
        ));

        let tampered_server = session_fixture(|request| {
            let (mut response, _) = answer_session(request, encode_server_hello);
            response.server_hello = STANDARD.encode(b"invalid JSON");
            response
        })
        .await;
        let tampered_client = client_with_release_observation_forbidden(&tampered_server)
            .with_require_release_verification(true)
            .unwrap()
            .with_attestation_verifier_for_test(|document, _| {
                let mut document = parse_mock_attestation(document)?;
                document.pcrs = release_pcrs();
                Ok(document)
            });
        assert!(matches!(
            tampered_client.establish_session().await,
            Err(TransportV2Error::AttestationRejected)
        ));
    }

    #[tokio::test]
    async fn enforcing_mode_rejects_static_allowlist_and_preserves_loopback_mock() {
        let static_policy = static_allowlist_policy(&release_pcrs());
        let static_client =
            TransportV2Client::new("https://enclave.example.test".into(), static_policy).unwrap();
        assert!(matches!(
            static_client.with_require_release_verification(true),
            Err(TransportV2Error::InvalidConfiguration)
        ));

        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_json_response(200, json!({"ok": true}));
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(state.request_responder())
            .expect(1)
            .mount(&server)
            .await;

        let loopback_client = TransportV2Client::new(
            server.uri(),
            Pcr0TrustPolicy::official_for(crate::pcr::Pcr0Environment::Development),
        )
        .unwrap()
        .with_require_release_verification(true)
        .unwrap();
        let session = loopback_client.establish_session().await.unwrap();
        assert!(loopback_client.last_release_verification().is_none());
        send_models_request(&loopback_client, &session, Vec::new()).await;
        assert!(release_verification_headers(&state.captured_requests()[0]).is_empty());
    }
}
