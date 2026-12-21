use super::bundle::{
    decode_release_statement, parse_without_duplicate_keys, verify_release_bundle,
    MeasurementTuple, ReleasePolicy, VerificationFailure, BUILDER_MEMBER, BUILD_MEMBER,
    CERTIFICATE_MEMBER, COMMIT_MEMBER, DSSE_ENVELOPE_MEMBER, ENVIRONMENT_MEMBER,
    INCLUSION_PROOF_MEMBER, LOG_INDEX_MEMBER, MESSAGE_SIGNATURE_MEMBER, PAYLOAD_MEMBER,
    PREDICATE_MEMBER, RAW_BYTES_MEMBER, REPOSITORY_MEMBER, RFC3161_TIMESTAMPS_MEMBER,
    RUN_ATTEMPT_MEMBER, RUN_ID_MEMBER, SIGNATURE_MEMBER, SOURCE_MEMBER, STATEMENT_TYPE_MEMBER,
    TIMESTAMP_VERIFICATION_DATA_MEMBER, TLOG_ENTRIES_MEMBER, VERIFICATION_MATERIAL_MEMBER,
    WORKFLOW_MEMBER,
};
use super::test_support;
use super::trust::{approval_key, embedded_trusted_root, tuf_http_client, RootRefresher};
use super::{
    format_release_verification_header, format_sdk_label, ObservationTimeouts, ReleaseBundleSource,
    ReleaseVerificationOutcome, ReleaseVerificationResult, ReleaseVerifier,
    DEFAULT_ROOT_REFRESH_COOLDOWN, MAX_BUNDLE_BYTES,
};
use crate::attestation::AttestationDocument;
use crate::client_app::ClientApp;
use crate::pcr::Pcr0Environment;
use base64::{engine::general_purpose::STANDARD as BASE64, Engine};
use futures_util::future::BoxFuture;
use reqwest::Url;
use serde_json::{Map, Value};
use sigstore_trust_root::{SigstoreInstance, TrustedRoot, TufBootstrap, TufConfig};
use sigstore_types::DerPublicKey;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Notify;
use wiremock::matchers::{any, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

// The fixture release these tests exercise (Dev PCR0 9caf0196…). The
// embedded bundles are refreshed on every release, so every historical
// assertion about this release reads the fixture, never the live embedded files.
const DEVELOPMENT_BUNDLE: &[u8] =
    include_bytes!("../../tests/fixtures/release/development.sigstore.json");
const DEVELOPMENT_PCR0: &str =
    "9caf0196d84084520477ddb71097be01fedcf2fa9aa18c3864891a6c3b833f549e74720697314986cbe439bffdd3c6ce";
const DEVELOPMENT_PCR1: &str =
    "fd4f3c58b46537910b09bcc0a8de26f7032d166e9cd6d7ed443405981ec1d4216cbdbee32b5447fc2163622e8fa1734b";
const DEVELOPMENT_PCR2: &str =
    "6c717c63612ec1850eb0977a1a95959f4eae0c7fcf80f1e067c1c156677d1e01911f07ae0558176c9ad13cee02d9bb36";
const DEVELOPMENT_REPOSITORY: &str = "https://github.com/MaplePrivacyLabs/Maple";
const DEVELOPMENT_COMMIT: &str = "3c5a3ea9622b7dcce427395752c4f5ae59d4d116";
const DEVELOPMENT_BUILD_RUN_ID: &str = "46558988768";
const DEVELOPMENT_BUILD_RUN_ATTEMPT: u64 = 1;
const DEVELOPMENT_LOG_INDEX: u64 = 225908687;
const UNSUPPORTED_STATEMENT_TYPE_ALIAS_MEMBER: &str = "payloadType";
const LOG_ID_MEMBER: &str = "logId";
const KEY_ID_MEMBER: &str = "keyId";
const HASHES_MEMBER: &str = "hashes";
const SIGNED_TIMESTAMP_MEMBER: &str = "signedTimestamp";
const CHECKPOINT_MEMBER: &str = "checkpoint";
const ENVELOPE_MEMBER: &str = "envelope";
const TEST_WAIT_TIMEOUT: Duration = Duration::from_secs(5);

struct RefreshGate {
    started: Notify,
    resume: Notify,
}

struct RootRefreshControl {
    result: Arc<Mutex<Result<TrustedRoot, ()>>>,
    calls: Arc<AtomicUsize>,
    gate: Option<Arc<RefreshGate>>,
}

impl RootRefreshControl {
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn set_result(&self, result: Result<TrustedRoot, ()>) {
        *self.result.lock().unwrap() = result;
    }

    async fn wait_until_started(&self) {
        let gate = self.gate.as_ref().expect("refresh control has a gate");
        tokio::time::timeout(TEST_WAIT_TIMEOUT, gate.started.notified())
            .await
            .expect("the first refresh started");
    }

    fn finish_refresh(&self) {
        let gate = self.gate.as_ref().expect("refresh control has a gate");
        gate.resume.notify_one();
    }
}

struct StubRootRefresher {
    result: Arc<Mutex<Result<TrustedRoot, ()>>>,
    calls: Arc<AtomicUsize>,
    gate: Option<Arc<RefreshGate>>,
}

impl StubRootRefresher {
    fn with_result(result: Result<TrustedRoot, ()>) -> (Box<dyn RootRefresher>, Arc<AtomicUsize>) {
        let (refresher, control) = Self::controlled(result, None);
        (refresher, control.calls)
    }

    fn changing_result(
        result: Result<TrustedRoot, ()>,
    ) -> (Box<dyn RootRefresher>, RootRefreshControl) {
        Self::controlled(result, None)
    }

    fn pausable(result: Result<TrustedRoot, ()>) -> (Box<dyn RootRefresher>, RootRefreshControl) {
        let gate = RefreshGate {
            started: Notify::new(),
            resume: Notify::new(),
        };
        Self::controlled(result, Some(Arc::new(gate)))
    }

    fn controlled(
        result: Result<TrustedRoot, ()>,
        gate: Option<Arc<RefreshGate>>,
    ) -> (Box<dyn RootRefresher>, RootRefreshControl) {
        let result = Arc::new(Mutex::new(result));
        let calls = Arc::new(AtomicUsize::new(0));
        let refresher = Self {
            result: Arc::clone(&result),
            calls: Arc::clone(&calls),
            gate: gate.clone(),
        };
        let control = RootRefreshControl {
            result,
            calls,
            gate,
        };
        (Box::new(refresher), control)
    }

    fn good_root() -> (Box<dyn RootRefresher>, Arc<AtomicUsize>) {
        Self::with_result(Ok(embedded_trusted_root().unwrap()))
    }
}

impl RootRefresher for StubRootRefresher {
    fn refresh(&self) -> BoxFuture<'_, Result<TrustedRoot, ()>> {
        Box::pin(async move {
            let call_index = self.calls.fetch_add(1, Ordering::SeqCst);
            if call_index == 0 {
                if let Some(gate) = &self.gate {
                    gate.started.notify_one();
                    gate.resume.notified().await;
                }
            }
            self.result.lock().map_err(|_| ())?.clone()
        })
    }
}

struct TestClock {
    now: Arc<Mutex<Instant>>,
}

impl TestClock {
    fn new() -> Self {
        Self {
            now: Arc::new(Mutex::new(Instant::now())),
        }
    }

    fn advance(&self, duration: Duration) {
        let mut now = self.now.lock().unwrap();
        *now += duration;
    }

    fn source(&self) -> impl Fn() -> Instant + Send + Sync + 'static {
        let now = Arc::clone(&self.now);
        move || *now.lock().unwrap()
    }
}

fn measurements() -> MeasurementTuple {
    MeasurementTuple {
        pcr0: hex::decode(DEVELOPMENT_PCR0).unwrap().try_into().unwrap(),
        pcr1: hex::decode(DEVELOPMENT_PCR1).unwrap().try_into().unwrap(),
        pcr2: hex::decode(DEVELOPMENT_PCR2).unwrap().try_into().unwrap(),
    }
}

fn embedded_document(environment: Pcr0Environment) -> AttestationDocument {
    let measurements = test_support::embedded_bundle_measurements(environment);
    let mut pcrs = std::collections::HashMap::new();
    pcrs.insert(0, measurements.pcr0.to_vec());
    pcrs.insert(1, measurements.pcr1.to_vec());
    pcrs.insert(2, measurements.pcr2.to_vec());
    AttestationDocument { pcrs, ..document() }
}

fn document() -> AttestationDocument {
    let measurements = measurements();
    let mut pcrs = std::collections::HashMap::new();
    pcrs.insert(0, measurements.pcr0.to_vec());
    pcrs.insert(1, measurements.pcr1.to_vec());
    pcrs.insert(2, measurements.pcr2.to_vec());
    AttestationDocument {
        module_id: "local-test".to_owned(),
        timestamp: 0,
        digest: "SHA384".to_owned(),
        pcrs,
        certificate: Vec::new(),
        cabundle: Vec::new(),
        public_key: None,
        user_data: None,
        nonce: None,
    }
}

fn development_key() -> DerPublicKey {
    approval_key(Pcr0Environment::Development).unwrap()
}

fn staging_tsa_root() -> TrustedRoot {
    TrustedRoot::from_json(include_str!(
        "../../tests/fixtures/managed-key/roots/production-staging-tsa.json"
    ))
    .unwrap()
}

async fn verify_candidate_bytes(
    verifier: &ReleaseVerifier,
    bytes: &[u8],
    approval_key: &DerPublicKey,
    measurements: MeasurementTuple,
) -> ReleaseVerificationResult {
    let cancelled = Arc::new(AtomicBool::new(false));
    verifier
        .state
        .verify_candidate(
            bytes.to_vec(),
            ReleaseBundleSource::Embedded,
            approval_key,
            &measurements,
            &cancelled,
        )
        .await
}

fn unused_host() -> Url {
    Url::parse("http://127.0.0.1:9/").unwrap()
}

fn development_verifier(
    trusted_root: TrustedRoot,
    root_refresher: Box<dyn RootRefresher>,
) -> ReleaseVerifier {
    ReleaseVerifier::for_test(
        Pcr0Environment::Development,
        development_key(),
        unused_host(),
        trusted_root,
        root_refresher,
    )
}

fn embedded_verifier() -> ReleaseVerifier {
    let (root_refresher, _) = StubRootRefresher::good_root();
    development_verifier(embedded_trusted_root().unwrap(), root_refresher)
}

/// Verify the Development bundle on its own task, bypassing observation
/// coalescing so that concurrent verifications of one bundle really overlap.
fn spawn_development_verification(
    verifier: &ReleaseVerifier,
) -> tokio::task::JoinHandle<ReleaseVerificationResult> {
    let verifier = verifier.clone();
    tokio::spawn(async move {
        verify_candidate_bytes(
            &verifier,
            DEVELOPMENT_BUNDLE,
            &development_key(),
            measurements(),
        )
        .await
    })
}

async fn wait_for_counter(counter: &AtomicUsize, expected: usize, event: &str) {
    tokio::time::timeout(TEST_WAIT_TIMEOUT, async {
        while counter.load(Ordering::SeqCst) < expected {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {event}"));
}

async fn await_observation(
    observation: tokio::task::JoinHandle<ReleaseVerificationResult>,
) -> ReleaseVerificationResult {
    tokio::time::timeout(TEST_WAIT_TIMEOUT, observation)
        .await
        .expect("observation completed")
        .expect("observation task did not panic")
}

fn verify_development_bundle(
    bytes: &[u8],
    root: &TrustedRoot,
) -> Result<super::ReleaseVerificationEvidence, VerificationFailure> {
    verify_release_bundle(
        bytes,
        &development_key(),
        root,
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
}

fn upstream_development_error(bytes: &[u8], root: &TrustedRoot) -> sigstore_verify::Error {
    let payload = decoded_payload(bytes);
    let digest = payload["subject"][0]["digest"]["sha256"].as_str().unwrap();
    let digest = sigstore_types::Sha256Hash::from_hex(digest).unwrap();
    let artifact = sigstore_types::Artifact::from_digest(digest);
    let bundle = sigstore_types::Bundle::from_json(std::str::from_utf8(bytes).unwrap()).unwrap();
    let policy = sigstore_verify::PublicKeyVerificationPolicy::new(development_key());
    sigstore_verify::Verifier::new(root)
        .unwrap()
        .verify(artifact, &bundle, &policy)
        .expect_err("the root must make the upstream verifier reject the bundle")
}

fn assert_upstream_timestamp_trust_failure(root: &TrustedRoot, diagnostic: &str) {
    let error = upstream_development_error(DEVELOPMENT_BUNDLE, root);
    match error {
        sigstore_verify::Error::Timestamp(sigstore_verify::TimestampError::Invalid(message)) => {
            assert!(message.contains(diagnostic), "{message}");
            assert!(super::bundle::timestamp_trust_failure(&message));
        }
        other => panic!("unexpected verifier error: {other:?}"),
    }
}

fn development_bundle_with_unknown_log() -> Vec<u8> {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    bundle[VERIFICATION_MATERIAL_MEMBER][TLOG_ENTRIES_MEMBER][0][LOG_ID_MEMBER][KEY_ID_MEMBER] =
        Value::String(BASE64.encode([0x55; 32]));
    serde_json::to_vec(&bundle).unwrap()
}

fn development_log_id() -> Vec<u8> {
    let bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    let key_id = bundle[VERIFICATION_MATERIAL_MEMBER][TLOG_ENTRIES_MEMBER][0][LOG_ID_MEMBER]
        [KEY_ID_MEMBER]
        .as_str()
        .unwrap();
    BASE64.decode(key_id).unwrap()
}

fn development_log_position(root: &TrustedRoot) -> usize {
    let key_id = development_log_id();
    root.tlogs
        .iter()
        .position(|log| log.log_id.key_id.as_bytes() == key_id.as_slice())
        .expect("the root contains the Development bundle's Rekor key")
}

async fn assert_root_refresh_recovers(initial_root: TrustedRoot, expected_code: &str) {
    let first_error = verify_development_bundle(DEVELOPMENT_BUNDLE, &initial_root)
        .expect_err("the stale root must reject the unchanged real bundle");
    assert_eq!(first_error.code(), expected_code);
    assert!(first_error.refreshable());

    let (root_refresher, refresh_calls) = StubRootRefresher::good_root();
    let verifier = development_verifier(initial_root, root_refresher);
    let result = verify_candidate_bytes(
        &verifier,
        DEVELOPMENT_BUNDLE,
        &development_key(),
        measurements(),
    )
    .await;
    assert_eq!(result.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(result.refresh_error, None);
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
}

async fn assert_failure_does_not_refresh(
    bytes: &[u8],
    root: TrustedRoot,
    approval_key: DerPublicKey,
    expected_code: &str,
) {
    let error = verify_release_bundle(
        bytes,
        &approval_key,
        &root,
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .expect_err("the verification must be rejected before any refresh decision");
    assert_eq!(error.code(), expected_code);
    assert!(!error.refreshable());

    let (root_refresher, refresh_control) = StubRootRefresher::changing_result(Ok(root.clone()));
    let verifier = development_verifier(root, root_refresher);
    let result = verify_candidate_bytes(&verifier, bytes, &approval_key, measurements()).await;
    assert_eq!(result.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(result.category, expected_code);
    assert_eq!(result.refresh_error, None);
    assert_eq!(refresh_control.calls(), 0);
}

async fn assert_development_failure_does_not_refresh(bytes: &[u8], expected_code: &str) {
    assert_failure_does_not_refresh(
        bytes,
        embedded_trusted_root().unwrap(),
        development_key(),
        expected_code,
    )
    .await;
}

fn concurrent_development_verifier(
    root_refresher: Box<dyn RootRefresher>,
    worker_starts: &Arc<AtomicUsize>,
    refresh_waiters: &Arc<AtomicUsize>,
    clock: &TestClock,
) -> ReleaseVerifier {
    development_verifier(staging_tsa_root(), root_refresher)
        .with_worker_start_counter(Arc::clone(worker_starts))
        .with_refresh_wait_counter(Arc::clone(refresh_waiters))
        .with_root_refresh_clock(clock.source())
}

fn remote_verifier(
    environment: Pcr0Environment,
    host: Url,
    root_refresher: Box<dyn RootRefresher>,
) -> ReleaseVerifier {
    ReleaseVerifier::for_test(
        environment,
        development_key(),
        host,
        embedded_trusted_root().unwrap(),
        root_refresher,
    )
    .without_embedded_bundle()
}

#[tokio::test]
async fn bundle_and_tuf_redirects_are_not_followed() {
    let redirected = MockServer::start().await;
    Mock::given(any())
        .respond_with(ResponseTemplate::new(200).set_body_bytes(DEVELOPMENT_BUNDLE))
        .expect(0)
        .mount(&redirected)
        .await;

    let bundle_server = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", redirected.uri().as_str()),
        )
        .mount(&bundle_server)
        .await;
    let (root_refresher, _) = StubRootRefresher::good_root();
    let verifier = remote_verifier(
        Pcr0Environment::Development,
        Url::parse(&bundle_server.uri()).unwrap(),
        root_refresher,
    );
    let result = verifier.observe(&document()).await;
    assert_eq!(result.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(result.category, "bundle-fetch-failed");

    let tuf_server = MockServer::start().await;
    Mock::given(any())
        .respond_with(
            ResponseTemplate::new(302).insert_header("location", redirected.uri().as_str()),
        )
        .mount(&tuf_server)
        .await;
    let config = TufConfig::custom(
        tuf_server.uri(),
        TufBootstrap::trusted(SigstoreInstance::PublicGood.tuf_root()),
    )
    .without_cache()
    .with_http_client(tuf_http_client().unwrap());
    assert!(TrustedRoot::from_tuf(config).await.is_err());
    tokio::time::sleep(Duration::from_millis(50)).await;
    redirected.verify().await;
}

fn decoded_payload(bundle: &[u8]) -> Value {
    let bundle: Value = serde_json::from_slice(bundle).unwrap();
    BASE64
        .decode(
            bundle[DSSE_ENVELOPE_MEMBER][PAYLOAD_MEMBER]
                .as_str()
                .unwrap(),
        )
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap()
}

fn unsigned_statement_carrier(encoded_payload: String) -> String {
    // This unsigned carrier exercises statement decoding and policy only.
    let mut envelope = Map::new();
    envelope.insert(PAYLOAD_MEMBER.to_owned(), Value::String(encoded_payload));
    let mut bundle = Map::new();
    bundle.insert(DSSE_ENVELOPE_MEMBER.to_owned(), Value::Object(envelope));
    Value::Object(bundle).to_string()
}

fn real_statement_mutation_error(mutate: impl FnOnce(&mut Value)) -> VerificationFailure {
    // A changed signed payload cannot pass DSSE verification. Exercise the
    // statement policy on this decoded real statement, as the other policy
    // mutation tests do, rather than constructing a look-alike statement.
    let mut payload = decoded_payload(DEVELOPMENT_BUNDLE);
    mutate(&mut payload);
    let encoded = BASE64.encode(serde_json::to_vec(&payload).unwrap());
    let carrier = unsigned_statement_carrier(encoded);
    decode_release_statement(carrier.as_bytes())
        .and_then(|(_, statement)| {
            statement.validate(ReleasePolicy::new(
                Pcr0Environment::Development,
                measurements(),
            ))
        })
        .expect_err("mutated real statement must be rejected")
}

fn assert_development_identity(result: &ReleaseVerificationResult) {
    let identity = result
        .identity
        .as_ref()
        .expect("verified result exposes signed audit data");
    assert_eq!(identity.repository, DEVELOPMENT_REPOSITORY);
    assert_eq!(identity.commit, DEVELOPMENT_COMMIT);
    assert_eq!(identity.build_run_id, DEVELOPMENT_BUILD_RUN_ID);
    assert_eq!(identity.build_run_attempt, DEVELOPMENT_BUILD_RUN_ATTEMPT);
    assert_eq!(identity.log_index, DEVELOPMENT_LOG_INDEX);
    assert_eq!(identity.environment, Pcr0Environment::Development);
    assert_eq!(identity.pcr0, DEVELOPMENT_PCR0);
}

#[test]
fn real_development_bundle_verifies_offline_with_verified_tlog() {
    let evidence = verify_release_bundle(
        DEVELOPMENT_BUNDLE,
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .unwrap();
    assert_eq!(DEVELOPMENT_BUNDLE.len(), 5565);
    assert!(evidence.tlog_verified);
    assert_eq!(evidence.repository, DEVELOPMENT_REPOSITORY);
    assert_eq!(evidence.commit, DEVELOPMENT_COMMIT);
    assert_eq!(evidence.build_run_id, DEVELOPMENT_BUILD_RUN_ID);
    assert_eq!(evidence.build_run_attempt, DEVELOPMENT_BUILD_RUN_ATTEMPT);
    assert_eq!(evidence.log_index, DEVELOPMENT_LOG_INDEX);
}

#[test]
fn development_bundle_cannot_be_relabeled_production_or_match_other_measurements() {
    let error = verify_release_bundle(
        DEVELOPMENT_BUNDLE,
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Production, measurements()),
    )
    .unwrap_err();
    assert_eq!(error.code(), "statement-environment-mismatch");

    let mut other_measurements = measurements();
    other_measurements.pcr1[0] ^= 1;
    let error = verify_release_bundle(
        DEVELOPMENT_BUNDLE,
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, other_measurements),
    )
    .unwrap_err();
    assert_eq!(error.code(), "statement-measurement-mismatch");
}

#[test]
fn entry_log_index_must_match_the_inclusion_proof() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    bundle[VERIFICATION_MATERIAL_MEMBER][TLOG_ENTRIES_MEMBER][0][LOG_INDEX_MEMBER] =
        Value::String("207716380".to_owned());
    let error = verify_release_bundle(
        bundle.to_string().as_bytes(),
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .expect_err("a changed entry index must not reach cryptographic verification");
    assert_eq!(error.code(), "tlog-index-mismatch");
}

#[test]
fn inclusion_proof_log_index_must_match_the_entry() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    bundle[VERIFICATION_MATERIAL_MEMBER][TLOG_ENTRIES_MEMBER][0][INCLUSION_PROOF_MEMBER]
        [LOG_INDEX_MEMBER] = Value::String("207716380".to_owned());
    let error = verify_release_bundle(
        bundle.to_string().as_bytes(),
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .expect_err("a changed proof index must not reach cryptographic verification");
    assert_eq!(error.code(), "tlog-index-mismatch");
}

#[test]
fn tlog_index_mismatch_precedes_an_unreadable_payload() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    bundle[VERIFICATION_MATERIAL_MEMBER][TLOG_ENTRIES_MEMBER][0][LOG_INDEX_MEMBER] =
        Value::String("1".to_owned());
    bundle[DSSE_ENVELOPE_MEMBER][PAYLOAD_MEMBER] = Value::String(BASE64.encode("{"));
    let error = verify_release_bundle(
        bundle.to_string().as_bytes(),
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .expect_err("the bundle's conflicting indexes must be rejected before its payload");
    assert_eq!(error.code(), "tlog-index-mismatch");
}

#[test]
fn message_signature_without_a_dsse_envelope_is_content_unsupported() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    let object = bundle.as_object_mut().unwrap();
    let content = object.remove(DSSE_ENVELOPE_MEMBER).unwrap();
    object.insert(MESSAGE_SIGNATURE_MEMBER.to_owned(), content);
    let error = verify_release_bundle(
        bundle.to_string().as_bytes(),
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .expect_err("message signatures are not release statements");
    assert_eq!(error.code(), "content-unsupported");
}

#[test]
fn signed_statement_tampering_is_rejected_before_policy_can_authorize_it() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    let mut payload = decoded_payload(DEVELOPMENT_BUNDLE);
    payload[PREDICATE_MEMBER][ENVIRONMENT_MEMBER] = Value::String("production".to_owned());
    bundle[DSSE_ENVELOPE_MEMBER][PAYLOAD_MEMBER] =
        Value::String(BASE64.encode(serde_json::to_vec(&payload).unwrap()));
    let error = verify_release_bundle(
        serde_json::to_string(&bundle).unwrap().as_bytes(),
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Production, measurements()),
    )
    .unwrap_err();
    assert_eq!(error.code(), "dsse-signature-invalid");
}

#[test]
fn bad_signature_precedes_unsupported_statement_content() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    let mut payload = decoded_payload(DEVELOPMENT_BUNDLE);
    payload[STATEMENT_TYPE_MEMBER] =
        Value::String("https://example.invalid/unsupported".to_owned());
    bundle[DSSE_ENVELOPE_MEMBER][PAYLOAD_MEMBER] =
        Value::String(BASE64.encode(serde_json::to_vec(&payload).unwrap()));
    let error = verify_release_bundle(
        serde_json::to_string(&bundle).unwrap().as_bytes(),
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .unwrap_err();
    assert_eq!(error.code(), "dsse-signature-invalid");
}

#[test]
fn source_build_and_workflow_are_not_authorization_identity() {
    let mut payload = decoded_payload(DEVELOPMENT_BUNDLE);
    payload[PREDICATE_MEMBER][SOURCE_MEMBER][REPOSITORY_MEMBER] =
        Value::String("example/attacker-controlled-fork".to_owned());
    payload[PREDICATE_MEMBER][SOURCE_MEMBER][WORKFLOW_MEMBER] =
        Value::String(".github/workflows/untrusted.yml".to_owned());
    payload[PREDICATE_MEMBER][BUILD_MEMBER][BUILDER_MEMBER] =
        Value::String("other-builder".to_owned());
    payload[PREDICATE_MEMBER][BUILD_MEMBER][RUN_ID_MEMBER] = Value::String("1".to_owned());
    let encoded = BASE64.encode(serde_json::to_vec(&payload).unwrap());
    let carrier = unsigned_statement_carrier(encoded);
    let (_, statement) = decode_release_statement(carrier.as_bytes()).unwrap();
    statement
        .validate(ReleasePolicy::new(
            Pcr0Environment::Development,
            measurements(),
        ))
        .unwrap();
}

#[test]
fn release_statement_rejects_an_empty_repository() {
    let error = real_statement_mutation_error(|statement| {
        statement[PREDICATE_MEMBER][SOURCE_MEMBER][REPOSITORY_MEMBER] =
            Value::String(String::new());
    });
    assert_eq!(error.code(), "statement-malformed");
}

#[test]
fn release_statement_rejects_a_short_commit() {
    let error = real_statement_mutation_error(|statement| {
        statement[PREDICATE_MEMBER][SOURCE_MEMBER][COMMIT_MEMBER] =
            Value::String("bcf6e844".to_owned());
    });
    assert_eq!(error.code(), "statement-malformed");
}

#[test]
fn release_statement_rejects_a_missing_build() {
    let error = real_statement_mutation_error(|statement| {
        statement[PREDICATE_MEMBER]
            .as_object_mut()
            .unwrap()
            .remove(BUILD_MEMBER);
    });
    assert_eq!(error.code(), "statement-malformed");
}

#[test]
fn release_statement_rejects_a_non_numeric_run_id() {
    let error = real_statement_mutation_error(|statement| {
        statement[PREDICATE_MEMBER][BUILD_MEMBER][RUN_ID_MEMBER] =
            Value::String("not-a-run-id".to_owned());
    });
    assert_eq!(error.code(), "statement-malformed");
}

#[test]
fn release_statement_rejects_a_zero_run_attempt() {
    let error = real_statement_mutation_error(|statement| {
        statement[PREDICATE_MEMBER][BUILD_MEMBER][RUN_ATTEMPT_MEMBER] = Value::from(0);
    });
    assert_eq!(error.code(), "statement-malformed");
}

#[test]
fn duplicate_statement_members_are_rejected() {
    let payload = decoded_payload(DEVELOPMENT_BUNDLE);
    let original_predicate = format!("{PREDICATE_MEMBER:?}:{{");
    let duplicate_predicate =
        format!("{PREDICATE_MEMBER:?}:{{{ENVIRONMENT_MEMBER:?}:\"production\",");
    let duplicate = serde_json::to_string(&payload).unwrap().replacen(
        &original_predicate,
        &duplicate_predicate,
        1,
    );
    let carrier = unsigned_statement_carrier(BASE64.encode(duplicate));
    let error = decode_release_statement(carrier.as_bytes()).err().unwrap();
    assert_eq!(error.code(), "duplicate-json-key");
}

#[test]
fn payload_type_does_not_replace_a_missing_statement_type() {
    let mut statement = decoded_payload(DEVELOPMENT_BUNDLE);
    statement
        .as_object_mut()
        .unwrap()
        .remove(STATEMENT_TYPE_MEMBER);
    statement[UNSUPPORTED_STATEMENT_TYPE_ALIAS_MEMBER] =
        Value::String("https://in-toto.io/Statement/v1".to_owned());
    let encoded = BASE64.encode(serde_json::to_vec(&statement).unwrap());
    let carrier = unsigned_statement_carrier(encoded);
    let error = decode_release_statement(carrier.as_bytes()).err().unwrap();
    assert_eq!(error.code(), "statement-unsupported");
}

#[test]
fn real_bundle_without_a_timestamp_is_rejected() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    bundle[VERIFICATION_MATERIAL_MEMBER][TIMESTAMP_VERIFICATION_DATA_MEMBER]
        [RFC3161_TIMESTAMPS_MEMBER] = serde_json::json!([]);
    let error = verify_release_bundle(
        bundle.to_string().as_bytes(),
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .unwrap_err();
    assert_eq!(error.code(), "timestamp-count");
}

#[test]
fn certificate_material_beside_the_managed_key_is_rejected() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    bundle[VERIFICATION_MATERIAL_MEMBER][CERTIFICATE_MEMBER] =
        serde_json::json!({ (RAW_BYTES_MEMBER): "AA==" });
    let error = verify_release_bundle(
        bundle.to_string().as_bytes(),
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .unwrap_err();
    assert_eq!(error.code(), "verification-material-unsupported");
}

#[test]
fn message_signature_beside_the_dsse_envelope_is_rejected() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    bundle[MESSAGE_SIGNATURE_MEMBER] = serde_json::json!({ (SIGNATURE_MEMBER): "AA==" });
    let error = verify_release_bundle(
        bundle.to_string().as_bytes(),
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .unwrap_err();
    assert_eq!(error.code(), "conflicting-oneof");
}

#[tokio::test]
async fn embedded_bundle_verifies_and_then_uses_verified_cache() {
    let verifier = embedded_verifier();
    let document = embedded_document(Pcr0Environment::Development);
    let first = verifier.observe(&document).await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(first.source, ReleaseBundleSource::Embedded);
    assert!(first.tlog_verified());
    assert_eq!(
        first.identity.as_ref().map(|identity| identity.environment),
        Some(Pcr0Environment::Development)
    );
    assert_eq!(verifier.cache_len(), 1);

    let second = verifier.observe(&document).await;
    assert_eq!(second.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(second.source, ReleaseBundleSource::Cache);
    assert_eq!(verifier.cache_len(), 1);
}

#[tokio::test]
async fn unembedded_bundle_is_fetched_once_then_served_from_cache() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/{DEVELOPMENT_PCR0}.json")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(DEVELOPMENT_BUNDLE))
        .expect(1)
        .mount(&server)
        .await;
    let (root_refresher, refresh_calls) = StubRootRefresher::good_root();
    let verifier = remote_verifier(
        Pcr0Environment::Development,
        Url::parse(&server.uri()).unwrap(),
        root_refresher,
    );

    let first = verifier.observe(&document()).await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(first.source, ReleaseBundleSource::Remote);
    assert!(first.tlog_verified());
    let second = verifier.observe(&document()).await;
    assert_eq!(second.source, ReleaseBundleSource::Cache);
    assert_eq!(second.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn production_cannot_accept_development_bundle_or_use_another_policy_cache() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(DEVELOPMENT_BUNDLE))
        .expect(1)
        .mount(&server)
        .await;
    let (root_refresher, production_refresh_calls) = StubRootRefresher::good_root();
    let production = remote_verifier(
        Pcr0Environment::Production,
        Url::parse(&server.uri()).unwrap(),
        root_refresher,
    );
    let development = embedded_verifier();
    let embedded = embedded_document(Pcr0Environment::Development);
    assert_eq!(
        development.observe(&embedded).await.outcome,
        ReleaseVerificationOutcome::Verified
    );
    assert_eq!(development.cache_len(), 1);
    assert_eq!(production.cache_len(), 0);
    let result = production.observe(&document()).await;
    assert_eq!(result.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(result.category, "statement-environment-mismatch");
    assert_eq!(production.cache_len(), 0);
    assert_eq!(production_refresh_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn measurement_mismatch_is_not_cached_as_verified() {
    let verifier = embedded_verifier();
    let mut document = embedded_document(Pcr0Environment::Development);
    document.pcrs.get_mut(&1).unwrap()[0] ^= 1;
    let first = verifier.observe(&document).await;
    assert_eq!(first.category, "statement-measurement-mismatch");
    assert_eq!(verifier.cache_len(), 0);
    let second = verifier.observe(&document).await;
    assert_eq!(second.source, ReleaseBundleSource::Embedded);
    assert_eq!(second.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(verifier.cache_len(), 0);
}

#[tokio::test]
async fn missing_authenticated_pcr_tuple_is_a_policy_mismatch() {
    let verifier = embedded_verifier();
    let mut document = embedded_document(Pcr0Environment::Development);
    document.pcrs.remove(&2);
    let result = verifier.observe(&document).await;
    assert_eq!(result.category, "statement-measurement-mismatch");
    assert_eq!(result.source, ReleaseBundleSource::Unavailable);
    assert_eq!(verifier.cache_len(), 0);
}

#[tokio::test]
async fn bundle_not_found_is_observable_without_caching() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&server)
        .await;
    let (root_refresher, _) = StubRootRefresher::good_root();
    let verifier = remote_verifier(
        Pcr0Environment::Development,
        Url::parse(&server.uri()).unwrap(),
        root_refresher,
    );
    assert_eq!(
        verifier.observe(&document()).await.category,
        "bundle-not-found"
    );
    assert_eq!(verifier.cache_len(), 0);
}

#[tokio::test]
async fn bundle_fetch_timeout_is_observable_without_caching() {
    let slow_server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_millis(200)))
        .mount(&slow_server)
        .await;
    let (root_refresher, _) = StubRootRefresher::good_root();
    let verifier = remote_verifier(
        Pcr0Environment::Development,
        Url::parse(&slow_server.uri()).unwrap(),
        root_refresher,
    )
    .with_timeouts(ObservationTimeouts {
        bundle_fetch: Duration::from_millis(25),
        root_refresh: Duration::from_millis(25),
        overall: Duration::from_secs(1),
    });
    let started = Instant::now();
    assert_eq!(
        verifier.observe(&document()).await.category,
        "bundle-timeout"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(verifier.cache_len(), 0);
}

#[tokio::test]
async fn overall_observation_deadline_cancels_slow_network_work() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(2)))
        .mount(&server)
        .await;
    let (root_refresher, _) = StubRootRefresher::good_root();
    let verifier = remote_verifier(
        Pcr0Environment::Development,
        Url::parse(&server.uri()).unwrap(),
        root_refresher,
    )
    .with_timeouts(ObservationTimeouts {
        bundle_fetch: Duration::from_secs(5),
        root_refresh: Duration::from_secs(5),
        overall: Duration::from_millis(25),
    });
    let started = Instant::now();
    assert_eq!(
        verifier.observe(&document()).await.category,
        "observation-timeout"
    );
    assert!(started.elapsed() < Duration::from_secs(1));
    assert_eq!(verifier.cache_len(), 0);
}

#[tokio::test]
async fn chunked_bundle_body_is_capped_before_json_parsing() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 4096];
        let _ = socket.read(&mut request).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let chunk = vec![b'x'; 64 * 1024];
        for _ in 0..17 {
            let chunk_size_write_failed = socket
                .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
                .await
                .is_err();
            if chunk_size_write_failed {
                return;
            }
            let chunk_write_failed = socket.write_all(&chunk).await.is_err();
            if chunk_write_failed {
                return;
            }
            let terminator_write_failed = socket.write_all(b"\r\n").await.is_err();
            if terminator_write_failed {
                return;
            }
        }
        let _ = socket.write_all(b"0\r\n\r\n").await;
    });
    let (root_refresher, _) = StubRootRefresher::good_root();
    let verifier = remote_verifier(
        Pcr0Environment::Development,
        Url::parse(&format!("http://{address}")).unwrap(),
        root_refresher,
    );
    let result = verifier.observe(&document()).await;
    assert_eq!(result.category, "bundle-too-large");
    assert_eq!(verifier.cache_len(), 0);
    tokio::time::timeout(Duration::from_secs(1), server)
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn declared_oversized_bundle_is_rejected_before_body_reading() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'x'; MAX_BUNDLE_BYTES + 1]))
        .mount(&server)
        .await;
    let (root_refresher, _) = StubRootRefresher::good_root();
    let verifier = remote_verifier(
        Pcr0Environment::Development,
        Url::parse(&server.uri()).unwrap(),
        root_refresher,
    );
    assert_eq!(
        verifier.observe(&document()).await.category,
        "bundle-too-large"
    );
    assert_eq!(verifier.cache_len(), 0);
}

/// The real Development bundle followed by spaces, which JSON allows, to
/// exactly `length` bytes.
fn padded_development_bundle(length: usize) -> Vec<u8> {
    let mut bundle = DEVELOPMENT_BUNDLE.to_vec();
    bundle.resize(length, b' ');
    bundle
}

async fn observe_served_bundle(bundle: Vec<u8>) -> ReleaseVerificationResult {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/{DEVELOPMENT_PCR0}.json")))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(bundle))
        .mount(&server)
        .await;
    let (root_refresher, _) = StubRootRefresher::good_root();
    let verifier = remote_verifier(
        Pcr0Environment::Development,
        Url::parse(&server.uri()).unwrap(),
        root_refresher,
    );
    verifier.observe(&document()).await
}

#[test]
fn bundle_cap_is_256_kib_as_in_the_typescript_sdk() {
    assert_eq!(MAX_BUNDLE_BYTES, 256 * 1024);
}

#[tokio::test]
async fn fetched_bundle_of_exactly_the_cap_verifies() {
    let result = observe_served_bundle(padded_development_bundle(MAX_BUNDLE_BYTES)).await;
    assert_eq!(result.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(result.source, ReleaseBundleSource::Remote);
    assert_development_identity(&result);
}

#[tokio::test]
async fn fetched_bundle_one_byte_over_the_cap_is_too_large() {
    let result = observe_served_bundle(padded_development_bundle(MAX_BUNDLE_BYTES + 1)).await;
    assert_eq!(result.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(result.category, "bundle-too-large");
}

#[tokio::test]
async fn fetched_bundle_with_300_kib_of_padding_is_too_large() {
    let length = DEVELOPMENT_BUNDLE.len() + 300 * 1024;
    let result = observe_served_bundle(padded_development_bundle(length)).await;
    assert_eq!(result.category, "bundle-too-large");
}

#[test]
fn verifier_caps_bundles_that_did_not_come_from_a_fetch() {
    // Embedded bundles reach the verifier without the fetch's streaming cap.
    let verify = |bundle: &[u8]| {
        verify_release_bundle(
            bundle,
            &development_key(),
            &embedded_trusted_root().unwrap(),
            ReleasePolicy::new(Pcr0Environment::Development, measurements()),
        )
    };
    let at_cap = padded_development_bundle(MAX_BUNDLE_BYTES);
    let evidence = verify(&at_cap).expect("a bundle of exactly the cap is accepted");
    assert!(evidence.tlog_verified);

    let over_cap = padded_development_bundle(MAX_BUNDLE_BYTES + 1);
    let error = verify(&over_cap).expect_err("a bundle over the cap is rejected");
    assert_eq!(error.code(), "bundle-too-large");
}

#[tokio::test]
async fn non_root_failures_do_not_refresh_the_trusted_root() {
    let (root_refresher, refresh_control) =
        StubRootRefresher::changing_result(Ok(embedded_trusted_root().unwrap()));
    let verifier = ReleaseVerifier::for_test(
        Pcr0Environment::Development,
        development_key(),
        unused_host(),
        embedded_trusted_root().unwrap(),
        root_refresher,
    );
    let production_key = approval_key(Pcr0Environment::Production).unwrap();
    let wrong_key = verify_candidate_bytes(
        &verifier,
        DEVELOPMENT_BUNDLE,
        &production_key,
        measurements(),
    )
    .await;
    assert_eq!(wrong_key.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(wrong_key.category, "dsse-signature-invalid");
    assert_eq!(wrong_key.refresh_error, None);

    let malformed =
        verify_candidate_bytes(&verifier, b"{", &development_key(), measurements()).await;
    assert_eq!(malformed.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(malformed.category, "json-syntax-error");
    assert_eq!(malformed.refresh_error, None);

    let mut other_measurements = measurements();
    other_measurements.pcr1[0] ^= 1;
    let wrong_measurements = verify_candidate_bytes(
        &verifier,
        DEVELOPMENT_BUNDLE,
        &development_key(),
        other_measurements,
    )
    .await;
    assert_eq!(
        wrong_measurements.outcome,
        ReleaseVerificationOutcome::Rejected
    );
    assert_eq!(
        wrong_measurements.category,
        "statement-measurement-mismatch"
    );
    assert_eq!(wrong_measurements.refresh_error, None);

    let mut development: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    let production: Value = serde_json::from_slice(PRODUCTION_BUNDLE).unwrap();
    let other_timestamp = production[VERIFICATION_MATERIAL_MEMBER]
        [TIMESTAMP_VERIFICATION_DATA_MEMBER][RFC3161_TIMESTAMPS_MEMBER][0][SIGNED_TIMESTAMP_MEMBER]
        .clone();
    development[VERIFICATION_MATERIAL_MEMBER][TIMESTAMP_VERIFICATION_DATA_MEMBER]
        [RFC3161_TIMESTAMPS_MEMBER][0][SIGNED_TIMESTAMP_MEMBER] = other_timestamp;
    let mismatched_timestamp_bytes = serde_json::to_vec(&development).unwrap();
    let mismatched_timestamp = verify_candidate_bytes(
        &verifier,
        &mismatched_timestamp_bytes,
        &development_key(),
        measurements(),
    )
    .await;
    assert_eq!(
        mismatched_timestamp.outcome,
        ReleaseVerificationOutcome::Rejected
    );
    assert_eq!(mismatched_timestamp.category, "timestamp-message-mismatch");
    assert_eq!(mismatched_timestamp.refresh_error, None);
    assert_eq!(refresh_control.calls(), 0);
}

#[tokio::test]
async fn unknown_log_keys_and_merkle_proof_damage_have_distinct_refresh_behavior() {
    let unknown_log_bytes = development_bundle_with_unknown_log();
    let unknown_log_error = verify_release_bundle(
        &unknown_log_bytes,
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .unwrap_err();
    assert_eq!(unknown_log_error.code(), "checkpoint-signature-invalid");
    assert!(unknown_log_error.refreshable());

    let mut damaged_proof: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    let proof_hash = damaged_proof[VERIFICATION_MATERIAL_MEMBER][TLOG_ENTRIES_MEMBER][0]
        [INCLUSION_PROOF_MEMBER][HASHES_MEMBER][0]
        .as_str()
        .unwrap();
    let mut proof_hash = BASE64.decode(proof_hash).unwrap();
    proof_hash[0] ^= 1;
    damaged_proof[VERIFICATION_MATERIAL_MEMBER][TLOG_ENTRIES_MEMBER][0][INCLUSION_PROOF_MEMBER]
        [HASHES_MEMBER][0] = Value::String(BASE64.encode(proof_hash));
    let damaged_proof_bytes = serde_json::to_vec(&damaged_proof).unwrap();
    let damaged_proof_error = verify_release_bundle(
        &damaged_proof_bytes,
        &development_key(),
        &embedded_trusted_root().unwrap(),
        ReleasePolicy::new(Pcr0Environment::Development, measurements()),
    )
    .unwrap_err();
    assert_eq!(damaged_proof_error.code(), "inclusion-proof-invalid");
    assert!(!damaged_proof_error.refreshable());
    assert_development_failure_does_not_refresh(&damaged_proof_bytes, "inclusion-proof-invalid")
        .await;
}

#[tokio::test]
async fn missing_and_not_yet_valid_rekor_keys_are_restored_by_refresh() {
    let key_id = development_log_id();
    let mut missing_key = embedded_trusted_root().unwrap();
    missing_key
        .tlogs
        .retain(|log| log.log_id.key_id.as_bytes() != key_id.as_slice());
    assert_root_refresh_recovers(missing_key, "checkpoint-signature-invalid").await;

    let mut not_yet_valid = embedded_trusted_root().unwrap();
    let log_index = development_log_position(&not_yet_valid);
    not_yet_valid.tlogs[log_index].public_key.valid_for =
        serde_json::from_value(serde_json::json!({ "start": "9999-01-01T00:00:00Z" })).unwrap();
    assert_root_refresh_recovers(not_yet_valid, "checkpoint-signature-invalid").await;
}

#[tokio::test]
async fn missing_checkpoint_origin_metadata_recovers() {
    let mut stale_root = embedded_trusted_root().unwrap();
    let log_index = development_log_position(&stale_root);
    stale_root.tlogs[log_index].base_url = "not an absolute URL".to_owned();
    assert_root_refresh_recovers(stale_root, "checkpoint-signature-invalid").await;
}

#[tokio::test]
async fn checkpoint_origin_text_cannot_impersonate_missing_root_metadata() {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    let envelope = &mut bundle[VERIFICATION_MATERIAL_MEMBER][TLOG_ENTRIES_MEMBER][0]
        [INCLUSION_PROOF_MEMBER][CHECKPOINT_MEMBER][ENVELOPE_MEMBER];
    let checkpoint = envelope.as_str().unwrap();
    let mut lines = checkpoint.lines().map(str::to_owned).collect::<Vec<_>>();
    // Origin text comes from the bundle, not from trusted-root diagnostics.
    *lines.first_mut().expect("a checkpoint has an origin") =
        "trusted root has no valid base URL for the entry's log".to_owned();
    *envelope = Value::String(lines.join("\n") + "\n");
    let bundle = serde_json::to_vec(&bundle).unwrap();

    assert_development_failure_does_not_refresh(&bundle, "checkpoint-origin-mismatch").await;
}

#[tokio::test]
async fn checkpoint_origin_mismatches_do_not_refresh() {
    // Even stale baseUrl metadata cannot safely distinguish this from a valid
    // signature for a different log, so the unchanged real bundle is rejected.
    let mut stale_root = embedded_trusted_root().unwrap();
    let log_index = development_log_position(&stale_root);
    stale_root.tlogs[log_index].base_url = "https://stale.rekor.example".to_owned();
    assert_failure_does_not_refresh(
        DEVELOPMENT_BUNDLE,
        stale_root,
        development_key(),
        "checkpoint-origin-mismatch",
    )
    .await;

    // This checked-in vector has origin B but a valid checkpoint signature
    // line naming log A. No trusted baseUrl change can make those agree.
    let bytes = include_bytes!(
        "../../tests/fixtures/managed-key/vectors/p384-checkpoint-origin-other-log/bundle.sigstore.json"
    );
    let root = TrustedRoot::from_json(include_str!(
        "../../tests/fixtures/managed-key/roots/test.json"
    ))
    .unwrap();
    let approval_key =
        DerPublicKey::from_pem(include_str!("../../tests/fixtures/managed-key/keys/r1.pub"))
            .unwrap();
    assert_failure_does_not_refresh(bytes, root, approval_key, "checkpoint-origin-mismatch").await;
}

#[tokio::test]
async fn corrected_tsa_authority_window_recovers_the_unchanged_token() {
    let mut stale_window = embedded_trusted_root().unwrap();
    let validity = stale_window.timestamp_authorities[0]
        .valid_for
        .as_mut()
        .unwrap();
    validity.end =
        Some(serde_json::from_value(Value::String("2025-07-04T00:00:00Z".to_owned())).unwrap());
    // The existing reason string is deliberately retained for this typed
    // TimestampError::OutsideAuthorityValidity cause.
    assert_root_refresh_recovers(stale_window, "verifier-failed").await;
}

#[tokio::test]
async fn reachable_tsa_trust_diagnostics_recover() {
    let mut no_authorities = embedded_trusted_root().unwrap();
    no_authorities.timestamp_authorities.clear();
    assert_upstream_timestamp_trust_failure(
        &no_authorities,
        "no timestamp authorities configured in trusted root",
    );
    assert_root_refresh_recovers(no_authorities, "timestamp-signature-invalid").await;

    let staging_root = staging_tsa_root();
    let staging_certificate = staging_root
        .timestamp_authorities
        .last()
        .unwrap()
        .cert_chain
        .certificates
        .last()
        .unwrap()
        .raw_bytes
        .clone();
    let mut broken_chain = embedded_trusted_root().unwrap();
    broken_chain.timestamp_authorities[0]
        .cert_chain
        .certificates
        .last_mut()
        .unwrap()
        .raw_bytes = staging_certificate.clone();
    // The signer still matches the trusted leaf, so this reaches the actual
    // WebPKI UnknownIssuer diagnostic rather than the untrusted-signer cause.
    assert_upstream_timestamp_trust_failure(
        &broken_chain,
        "TSA certificate chain validation failed: UnknownIssuer",
    );
    assert_root_refresh_recovers(broken_chain, "timestamp-signature-invalid").await;

    let mut unmatched_signer = embedded_trusted_root().unwrap();
    unmatched_signer.timestamp_authorities[0]
        .cert_chain
        .certificates
        .first_mut()
        .unwrap()
        .raw_bytes = staging_certificate;
    assert_upstream_timestamp_trust_failure(
        &unmatched_signer,
        "CMS signer does not match any trusted TSA certificate",
    );
    assert_root_refresh_recovers(unmatched_signer, "timestamp-untrusted-authority").await;
}

#[test]
fn leaf_expiry_and_eku_diagnostics_do_not_match_chain_refresh() {
    // WebPKI's Display output distinguishes these from the UnknownIssuer
    // chain-repair case even though sigstore-tsa erases its own error type.
    for message in [
        "TSA certificate chain validation failed: CertExpired { time: 1, not_after: 0 }",
        "TSA certificate chain validation failed: CertNotValidYet { time: 0, not_before: 1 }",
        "TSA certificate chain validation failed: RequiredEkuNotFoundContext { .. }",
    ] {
        assert!(!super::bundle::timestamp_trust_failure(message));
    }
}

fn real_bundle_with_timestamp_mutation(mutate: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut bundle: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    let signed_timestamp = &mut bundle[VERIFICATION_MATERIAL_MEMBER]
        [TIMESTAMP_VERIFICATION_DATA_MEMBER][RFC3161_TIMESTAMPS_MEMBER][0][SIGNED_TIMESTAMP_MEMBER];
    let mut token = BASE64.decode(signed_timestamp.as_str().unwrap()).unwrap();
    mutate(&mut token);
    *signed_timestamp = Value::String(BASE64.encode(token));
    serde_json::to_vec(&bundle).unwrap()
}

#[tokio::test]
async fn malformed_tokens_and_bad_timestamp_signatures_do_not_refresh() {
    let bad_signature = real_bundle_with_timestamp_mutation(|token| {
        *token.last_mut().unwrap() ^= 1;
    });
    let malformed_token = real_bundle_with_timestamp_mutation(|token| {
        token.pop();
    });
    for damaged_bundle in [bad_signature, malformed_token] {
        assert_development_failure_does_not_refresh(&damaged_bundle, "timestamp-signature-invalid")
            .await;
    }
}

#[tokio::test]
async fn last_tsa_error_makes_ambiguous_refresh_order_dependent_but_bounded() {
    // The pinned verifier exposes only the last authority's error. Keep this
    // false-positive refresh, which still rejects the damaged token, bounded
    // by the normal cooldown rather than reconstructing authority outcomes.
    let damaged = real_bundle_with_timestamp_mutation(|token| {
        *token.last_mut().unwrap() ^= 1;
    });
    let staging_root = staging_tsa_root();
    let unrelated_authority = staging_root.timestamp_authorities.last().unwrap().clone();
    let mut matching_leaf_first = embedded_trusted_root().unwrap();
    matching_leaf_first
        .timestamp_authorities
        .push(unrelated_authority);
    let mut matching_leaf_last = matching_leaf_first.clone();
    matching_leaf_last.timestamp_authorities.reverse();
    let cases = [
        (
            "matching leaf first",
            matching_leaf_first,
            "timestamp-untrusted-authority",
            1,
        ),
        (
            "matching leaf last",
            matching_leaf_last,
            "timestamp-signature-invalid",
            0,
        ),
    ];

    for (case, root, first_code, expected_refreshes) in cases {
        let first_error = verify_development_bundle(&damaged, &root).unwrap_err();
        assert_eq!(first_error.code(), first_code, "{case}");
        assert_eq!(first_error.refreshable(), expected_refreshes == 1, "{case}");

        let (root_refresher, refresh_calls) = StubRootRefresher::good_root();
        let clock = TestClock::new();
        let verifier =
            development_verifier(root, root_refresher).with_root_refresh_clock(clock.source());
        let result =
            verify_candidate_bytes(&verifier, &damaged, &development_key(), measurements()).await;
        assert_eq!(result.outcome, ReleaseVerificationOutcome::Rejected);
        assert_eq!(result.category, "timestamp-signature-invalid");
        assert_eq!(result.refresh_error, None);
        assert_eq!(
            refresh_calls.load(Ordering::SeqCst),
            expected_refreshes,
            "{case}"
        );

        clock.advance(DEFAULT_ROOT_REFRESH_COOLDOWN - Duration::from_nanos(1));
        let second =
            verify_candidate_bytes(&verifier, &damaged, &development_key(), measurements()).await;
        assert_eq!(second.outcome, ReleaseVerificationOutcome::Rejected);
        assert_eq!(second.category, "timestamp-signature-invalid");
        assert_eq!(second.refresh_error, None);
        assert_eq!(
            refresh_calls.load(Ordering::SeqCst),
            expected_refreshes,
            "second observation: {case}"
        );
    }
}

#[tokio::test]
async fn checkpoint_signature_damage_does_not_refresh() {
    let mut damaged: Value = serde_json::from_slice(DEVELOPMENT_BUNDLE).unwrap();
    let envelope = &mut damaged[VERIFICATION_MATERIAL_MEMBER][TLOG_ENTRIES_MEMBER][0]
        [INCLUSION_PROOF_MEMBER][CHECKPOINT_MEMBER][ENVELOPE_MEMBER];
    let checkpoint = envelope.as_str().unwrap();
    let mut lines = checkpoint.lines().map(str::to_owned).collect::<Vec<_>>();
    let signature_line = lines
        .iter_mut()
        .find(|line| line.starts_with("— log2025-1.rekor.sigstore.dev "))
        .expect("the real checkpoint has its log's signature");
    let signature_start = signature_line.rfind(' ').unwrap() + 1;
    let mut signature = BASE64.decode(&signature_line[signature_start..]).unwrap();
    *signature.last_mut().unwrap() ^= 1;
    signature_line.replace_range(signature_start.., &BASE64.encode(signature));
    *envelope = Value::String(lines.join("\n") + "\n");
    let damaged = serde_json::to_vec(&damaged).unwrap();

    assert_development_failure_does_not_refresh(&damaged, "checkpoint-signature-invalid").await;
}

fn root_with_duplicate_development_log() -> TrustedRoot {
    let mut root = embedded_trusted_root().unwrap();
    let log_index = development_log_position(&root);
    let duplicate = root.tlogs[log_index].clone();
    root.tlogs.push(duplicate);
    root
}

#[tokio::test]
async fn invalid_fetched_root_is_not_installed_and_does_not_advance_generation() {
    let invalid_root = root_with_duplicate_development_log();
    let starting_root = staging_tsa_root();
    let installed_before = serde_json::to_value(&starting_root).unwrap();
    let (root_refresher, refresh_control) = StubRootRefresher::changing_result(Ok(invalid_root));
    let verifier = development_verifier(starting_root, root_refresher);
    let generation_before = verifier.state.root_generation.load(Ordering::Acquire);

    let first = verify_candidate_bytes(
        &verifier,
        DEVELOPMENT_BUNDLE,
        &development_key(),
        measurements(),
    )
    .await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(first.category, "timestamp-untrusted-authority");
    assert_eq!(first.refresh_error, Some("trust-refresh-failed"));
    assert_eq!(refresh_control.calls(), 1);
    assert_eq!(
        verifier.state.root_generation.load(Ordering::Acquire),
        generation_before
    );
    let installed_after =
        serde_json::to_value(&*verifier.state.trusted_root.read().unwrap()).unwrap();
    assert_eq!(installed_after, installed_before);

    let second = verify_candidate_bytes(
        &verifier,
        DEVELOPMENT_BUNDLE,
        &development_key(),
        measurements(),
    )
    .await;
    assert_eq!(second.category, "timestamp-untrusted-authority");
    assert_eq!(second.refresh_error, None);
    assert_eq!(refresh_control.calls(), 1);
}

#[tokio::test]
async fn installed_root_construction_failure_is_not_a_verification_refresh() {
    let invalid_root = root_with_duplicate_development_log();
    let (root_refresher, refresh_control) =
        StubRootRefresher::changing_result(Ok(embedded_trusted_root().unwrap()));
    let verifier = development_verifier(invalid_root, root_refresher);
    let result = verify_candidate_bytes(
        &verifier,
        DEVELOPMENT_BUNDLE,
        &development_key(),
        measurements(),
    )
    .await;
    assert_eq!(result.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(result.category, "verifier-failed");
    assert_eq!(result.refresh_error, None);
    assert_eq!(refresh_control.calls(), 0);
}

#[tokio::test]
async fn failed_refresh_is_throttled_until_the_cooldown_expires() {
    let (root_refresher, refresh_control) = StubRootRefresher::changing_result(Err(()));
    let clock = TestClock::new();
    let verifier = ReleaseVerifier::for_test(
        Pcr0Environment::Development,
        development_key(),
        unused_host(),
        staging_tsa_root(),
        root_refresher,
    )
    .with_root_refresh_clock(clock.source());
    let document = embedded_document(Pcr0Environment::Development);

    let first = verifier.observe(&document).await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(first.category, "timestamp-untrusted-authority");
    assert_eq!(first.refresh_error, Some("trust-refresh-failed"));
    assert_eq!(refresh_control.calls(), 1);
    assert_eq!(verifier.cache_len(), 0);

    refresh_control.set_result(Ok(embedded_trusted_root().unwrap()));
    let second = verifier.observe(&document).await;
    assert_eq!(second.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(second.category, "timestamp-untrusted-authority");
    assert_eq!(second.refresh_error, None);
    assert_eq!(second.source, ReleaseBundleSource::Embedded);
    assert_eq!(refresh_control.calls(), 1);
    assert_eq!(verifier.cache_len(), 0);

    clock.advance(DEFAULT_ROOT_REFRESH_COOLDOWN);
    let recovered = verifier.observe(&document).await;
    assert_eq!(recovered.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(recovered.refresh_error, None);
    assert_eq!(refresh_control.calls(), 2);
    assert_eq!(verifier.cache_len(), 1);

    let cached = verifier.observe(&document).await;
    assert_eq!(cached.source, ReleaseBundleSource::Cache);
    assert_eq!(refresh_control.calls(), 2);
}

#[tokio::test]
async fn refresh_cooldown_is_strict_and_resets_from_each_attempt() {
    let bytes = development_bundle_with_unknown_log();
    let (root_refresher, refresh_control) =
        StubRootRefresher::changing_result(Ok(embedded_trusted_root().unwrap()));
    let clock = TestClock::new();
    let verifier = development_verifier(staging_tsa_root(), root_refresher)
        .with_root_refresh_clock(clock.source());

    let first = verify_candidate_bytes(&verifier, &bytes, &development_key(), measurements()).await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(first.category, "checkpoint-signature-invalid");
    assert_eq!(first.refresh_error, None);
    assert_eq!(refresh_control.calls(), 1);

    clock.advance(DEFAULT_ROOT_REFRESH_COOLDOWN - Duration::from_nanos(1));
    let just_before_expiry =
        verify_candidate_bytes(&verifier, &bytes, &development_key(), measurements()).await;
    assert_eq!(just_before_expiry.category, "checkpoint-signature-invalid");
    assert_eq!(just_before_expiry.refresh_error, None);
    assert_eq!(refresh_control.calls(), 1);

    clock.advance(Duration::from_nanos(1));
    let at_expiry =
        verify_candidate_bytes(&verifier, &bytes, &development_key(), measurements()).await;
    assert_eq!(at_expiry.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(at_expiry.category, "checkpoint-signature-invalid");
    assert_eq!(at_expiry.refresh_error, None);
    assert_eq!(refresh_control.calls(), 2);

    clock.advance(DEFAULT_ROOT_REFRESH_COOLDOWN - Duration::from_nanos(1));
    let before_second_expiry =
        verify_candidate_bytes(&verifier, &bytes, &development_key(), measurements()).await;
    assert_eq!(
        before_second_expiry.category,
        "checkpoint-signature-invalid"
    );
    assert_eq!(before_second_expiry.refresh_error, None);
    assert_eq!(refresh_control.calls(), 2);

    clock.advance(Duration::from_nanos(1));
    let at_second_expiry =
        verify_candidate_bytes(&verifier, &bytes, &development_key(), measurements()).await;
    assert_eq!(at_second_expiry.category, "checkpoint-signature-invalid");
    assert_eq!(at_second_expiry.refresh_error, None);
    assert_eq!(refresh_control.calls(), 3);
}

#[tokio::test]
async fn timed_out_refresh_is_recorded_and_throttled() {
    let (root_refresher, refresh_control) = StubRootRefresher::pausable(Err(()));
    let timeouts = ObservationTimeouts {
        root_refresh: Duration::ZERO,
        ..ObservationTimeouts::default()
    };
    let clock = TestClock::new();
    let verifier = ReleaseVerifier::for_test(
        Pcr0Environment::Development,
        development_key(),
        unused_host(),
        staging_tsa_root(),
        root_refresher,
    )
    .with_timeouts(timeouts)
    .with_root_refresh_clock(clock.source());

    let first = verify_candidate_bytes(
        &verifier,
        DEVELOPMENT_BUNDLE,
        &development_key(),
        measurements(),
    )
    .await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(first.category, "timestamp-untrusted-authority");
    assert_eq!(first.refresh_error, Some("trust-refresh-failed"));
    assert_eq!(refresh_control.calls(), 1);

    let second = verify_candidate_bytes(
        &verifier,
        DEVELOPMENT_BUNDLE,
        &development_key(),
        measurements(),
    )
    .await;
    assert_eq!(second.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(second.category, "timestamp-untrusted-authority");
    assert_eq!(second.refresh_error, None);
    assert_eq!(refresh_control.calls(), 1);
}

#[tokio::test]
async fn successful_refresh_is_throttled_when_the_bundle_still_fails() {
    let (root_refresher, refresh_control) =
        StubRootRefresher::changing_result(Ok(staging_tsa_root()));
    let clock = TestClock::new();
    let verifier = ReleaseVerifier::for_test(
        Pcr0Environment::Development,
        development_key(),
        unused_host(),
        staging_tsa_root(),
        root_refresher,
    )
    .with_root_refresh_clock(clock.source());
    let document = embedded_document(Pcr0Environment::Development);

    let first = verifier.observe(&document).await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(first.category, "timestamp-untrusted-authority");
    assert_eq!(first.refresh_error, None);
    assert_eq!(refresh_control.calls(), 1);
    assert_eq!(verifier.cache_len(), 0);

    let second = verifier.observe(&document).await;
    assert_eq!(second.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(second.category, "timestamp-untrusted-authority");
    assert_eq!(second.refresh_error, None);
    assert_eq!(second.source, ReleaseBundleSource::Embedded);
    assert_eq!(refresh_control.calls(), 1);
    assert_eq!(verifier.cache_len(), 0);
}

#[tokio::test]
async fn concurrent_waiters_respect_cooldown_after_a_failed_refresh() {
    let (root_refresher, refresh_control) = StubRootRefresher::pausable(Err(()));
    let worker_starts = Arc::new(AtomicUsize::new(0));
    let refresh_waiters = Arc::new(AtomicUsize::new(0));
    let clock = TestClock::new();
    let verifier =
        concurrent_development_verifier(root_refresher, &worker_starts, &refresh_waiters, &clock);

    let first = spawn_development_verification(&verifier);
    refresh_control.wait_until_started().await;
    let second = spawn_development_verification(&verifier);
    wait_for_counter(&worker_starts, 2, "the second verification worker").await;
    wait_for_counter(&refresh_waiters, 2, "the second refresh-lock waiter").await;
    refresh_control.finish_refresh();

    let first = await_observation(first).await;
    let second = await_observation(second).await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(first.refresh_error, Some("trust-refresh-failed"));
    assert_eq!(second.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(second.category, "timestamp-untrusted-authority");
    assert_eq!(second.refresh_error, None);
    assert_eq!(refresh_control.calls(), 1);
}

#[tokio::test]
async fn failed_verification_refreshes_tuf_root_once_then_retries() {
    let staging_tsa = staging_tsa_root();
    let first_error = verify_development_bundle(DEVELOPMENT_BUNDLE, &staging_tsa).unwrap_err();
    assert_eq!(first_error.code(), "timestamp-untrusted-authority");
    assert!(first_error.refreshable());
    let (root_refresher, calls) = StubRootRefresher::good_root();
    let verifier = development_verifier(staging_tsa, root_refresher);
    let document = embedded_document(Pcr0Environment::Development);
    let result = verifier.observe(&document).await;
    assert_eq!(result.outcome, ReleaseVerificationOutcome::Verified);
    assert!(result.tlog_verified());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let cached = verifier.observe(&document).await;
    assert_eq!(cached.source, ReleaseBundleSource::Cache);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn concurrent_verifiers_share_one_successful_refresh_and_both_retry() {
    let (root_refresher, refresh_control) =
        StubRootRefresher::pausable(Ok(embedded_trusted_root().unwrap()));
    let worker_starts = Arc::new(AtomicUsize::new(0));
    let refresh_waiters = Arc::new(AtomicUsize::new(0));
    let clock = TestClock::new();
    let verifier =
        concurrent_development_verifier(root_refresher, &worker_starts, &refresh_waiters, &clock);

    let first = spawn_development_verification(&verifier);
    refresh_control.wait_until_started().await;
    let second = spawn_development_verification(&verifier);
    wait_for_counter(&worker_starts, 2, "the second verification worker").await;
    wait_for_counter(&refresh_waiters, 2, "the second refresh-lock waiter").await;
    refresh_control.finish_refresh();

    let first = await_observation(first).await;
    let second = await_observation(second).await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(first.refresh_error, None);
    assert_eq!(second.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(second.refresh_error, None);
    assert_eq!(refresh_control.calls(), 1);
}

#[tokio::test]
async fn dropped_refresh_waiter_does_not_consume_an_attempt() {
    let (root_refresher, refresh_control) = StubRootRefresher::pausable(Err(()));
    let refresh_waiters = Arc::new(AtomicUsize::new(0));
    let clock = TestClock::new();
    let verifier = development_verifier(staging_tsa_root(), root_refresher)
        .with_refresh_wait_counter(Arc::clone(&refresh_waiters))
        .with_root_refresh_clock(clock.source());

    let first = spawn_development_verification(&verifier);
    refresh_control.wait_until_started().await;
    let second = spawn_development_verification(&verifier);
    wait_for_counter(&refresh_waiters, 2, "the second refresh-lock waiter").await;

    // The first task still owns the refresh lock, so the second task has not
    // recorded an attempt of its own when it is dropped.
    second.abort();
    let cancellation = tokio::time::timeout(TEST_WAIT_TIMEOUT, second)
        .await
        .expect("the queued waiter was cancelled")
        .expect_err("the queued waiter did not complete");
    assert!(cancellation.is_cancelled());
    refresh_control.finish_refresh();
    let first = await_observation(first).await;
    assert_eq!(first.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(first.refresh_error, Some("trust-refresh-failed"));
    assert_eq!(refresh_control.calls(), 1);

    let document = embedded_document(Pcr0Environment::Development);
    refresh_control.set_result(Ok(embedded_trusted_root().unwrap()));
    let throttled = verifier.observe(&document).await;
    assert_eq!(throttled.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(throttled.refresh_error, None);
    assert_eq!(refresh_control.calls(), 1);

    clock.advance(DEFAULT_ROOT_REFRESH_COOLDOWN);
    let recovered = verifier.observe(&document).await;
    assert_eq!(recovered.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(refresh_control.calls(), 2);
}

#[tokio::test]
async fn dropped_observation_throttles_its_in_flight_refresh() {
    let (root_refresher, refresh_control) = StubRootRefresher::pausable(Err(()));
    let clock = TestClock::new();
    let verifier = development_verifier(staging_tsa_root(), root_refresher)
        .with_root_refresh_clock(clock.source());

    let document = embedded_document(Pcr0Environment::Development);
    let spawned = document.clone();
    let first_verifier = verifier.clone();
    let observation = tokio::spawn(async move { first_verifier.observe(&spawned).await });
    refresh_control.wait_until_started().await;
    observation.abort();
    let cancellation = tokio::time::timeout(TEST_WAIT_TIMEOUT, observation)
        .await
        .expect("the in-flight observation was cancelled")
        .expect_err("the in-flight observation did not complete");
    assert!(cancellation.is_cancelled());

    let throttled = verifier.observe(&document).await;
    assert_eq!(throttled.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(throttled.category, "timestamp-untrusted-authority");
    assert_eq!(throttled.refresh_error, None);
    assert_eq!(refresh_control.calls(), 1);
}

#[test]
fn cancelled_observation_never_starts_queued_verification() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            ready_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        ready_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the sole blocking worker is occupied");

        let worker_starts = Arc::new(AtomicUsize::new(0));
        let verifier = embedded_verifier().with_worker_start_counter(Arc::clone(&worker_starts));
        let document = embedded_document(Pcr0Environment::Development);
        let mut observation = Box::pin(verifier.observe(&document));
        let observation_cancelled =
            tokio::time::timeout(Duration::from_millis(25), &mut observation)
                .await
                .is_err();
        assert!(observation_cancelled);
        drop(observation);
        release_tx.send(()).unwrap();
        blocker.await.unwrap();
        tokio::time::sleep(Duration::from_millis(25)).await;
        let starts_after_cancellation = worker_starts.load(Ordering::SeqCst);
        assert_eq!(starts_after_cancellation, 0);
        println!("verification starts after cancellation: {starts_after_cancellation}");

        let completed = verifier.observe(&document).await;
        assert_eq!(completed.outcome, ReleaseVerificationOutcome::Verified);
        assert_eq!(worker_starts.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn dropping_every_waiter_cancels_the_shared_observation() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || {
            ready_tx.send(()).unwrap();
            release_rx.recv().unwrap();
        });
        ready_rx
            .recv_timeout(TEST_WAIT_TIMEOUT)
            .expect("the sole blocking worker is occupied");

        let worker_starts = Arc::new(AtomicUsize::new(0));
        let verifier = embedded_verifier().with_worker_start_counter(Arc::clone(&worker_starts));
        let other_client_verifier = verifier.clone();
        let document = embedded_document(Pcr0Environment::Development);
        let mut first = Box::pin(verifier.observe(&document));
        let mut second = Box::pin(other_client_verifier.observe(&document));
        assert!(futures_util::poll!(first.as_mut()).is_pending());
        assert!(futures_util::poll!(second.as_mut()).is_pending());
        assert_eq!(verifier.flight_waiters(&document), 2);

        drop(first);
        assert_eq!(verifier.flight_waiters(&document), 1);
        drop(second);
        assert!(!verifier.has_flight_entries());

        release_tx.send(()).unwrap();
        blocker.await.unwrap();
        // The single blocking worker runs queued work in order, so once this
        // runs, the cancelled verification has had its chance to start.
        tokio::task::spawn_blocking(|| ()).await.unwrap();
        assert_eq!(worker_starts.load(Ordering::SeqCst), 0);

        let completed = verifier.observe(&document).await;
        assert_eq!(completed.outcome, ReleaseVerificationOutcome::Verified);
        assert_eq!(worker_starts.load(Ordering::SeqCst), 1);
    });
}

#[tokio::test]
async fn failed_observation_is_not_shared_with_a_later_flight() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404))
        .expect(2)
        .mount(&server)
        .await;
    let (root_refresher, _) = StubRootRefresher::good_root();
    let verifier = remote_verifier(
        Pcr0Environment::Development,
        Url::parse(&server.uri()).unwrap(),
        root_refresher,
    );
    let other_client_verifier = verifier.clone();

    let first = verifier.observe(&document()).await;
    assert_eq!(first.category, "bundle-not-found");
    assert!(!verifier.has_flight_entries());
    let second = other_client_verifier.observe(&document()).await;
    assert_eq!(second.category, "bundle-not-found");
    assert_eq!(server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn clones_share_a_refreshed_trusted_root() {
    let (root_refresher, refresh_calls) = StubRootRefresher::good_root();
    let verifier = development_verifier(staging_tsa_root(), root_refresher);
    let other_client_verifier = verifier.clone();

    let document = embedded_document(Pcr0Environment::Development);
    let refreshed = verifier.observe(&document).await;
    assert_eq!(refreshed.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);

    // Verify the bundle directly, past the cache, to show the other clone
    // already trusts the refreshed root.
    let reverified = verify_candidate_bytes(
        &other_client_verifier,
        DEVELOPMENT_BUNDLE,
        &development_key(),
        measurements(),
    )
    .await;
    assert_eq!(reverified.outcome, ReleaseVerificationOutcome::Verified);
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn clones_share_the_refresh_cooldown() {
    let (root_refresher, refresh_calls) = StubRootRefresher::with_result(Err(()));
    let clock = TestClock::new();
    let verifier = development_verifier(staging_tsa_root(), root_refresher)
        .with_root_refresh_clock(clock.source());
    let other_client_verifier = verifier.clone();

    let document = embedded_document(Pcr0Environment::Development);
    let failed = verifier.observe(&document).await;
    assert_eq!(failed.refresh_error, Some("trust-refresh-failed"));
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);

    let throttled = other_client_verifier.observe(&document).await;
    assert_eq!(throttled.outcome, ReleaseVerificationOutcome::Rejected);
    assert_eq!(throttled.refresh_error, None);
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
}

/// The Development measurements with PCR2 replaced, so each `index` names a
/// distinct release.
fn distinct_measurements(index: u8) -> MeasurementTuple {
    let mut measurements = measurements();
    measurements.pcr2 = [index; 48];
    measurements
}

#[tokio::test]
async fn verified_cache_keeps_the_newest_32_passes() {
    let verifier = embedded_verifier();
    let embedded = test_support::embedded_bundle_measurements(Pcr0Environment::Development);
    let pass = verifier
        .observe(&embedded_document(Pcr0Environment::Development))
        .await;
    assert_eq!(pass.outcome, ReleaseVerificationOutcome::Verified);
    let cache_before_filling = verifier.cache_len();
    assert_eq!(cache_before_filling, 1);

    for index in 0..32 {
        verifier
            .state
            .cache_verified(distinct_measurements(index), pass.clone());
    }
    assert_eq!(verifier.cache_len(), 32);
    // The original Development tuple was the oldest entry and is gone.
    assert!(verifier.state.cached_result(&embedded).is_none());
    assert!(verifier
        .state
        .cached_result(&distinct_measurements(0))
        .is_some());
    assert!(verifier
        .state
        .cached_result(&distinct_measurements(31))
        .is_some());
}

#[test]
fn verifier_debug_names_only_its_environment() {
    let verifier = ReleaseVerifier::new(Pcr0Environment::Development).unwrap();
    assert_eq!(
        format!("{verifier:?}"),
        "ReleaseVerifier { environment: Development, .. }"
    );
}

#[test]
fn embedded_trust_inputs_construct_the_selected_verifier() {
    approval_key(Pcr0Environment::Development).unwrap();
    approval_key(Pcr0Environment::Production).unwrap();
    embedded_trusted_root().unwrap();
    ReleaseVerifier::new(Pcr0Environment::Development).unwrap();
}

#[test]
fn json_syntax_errors_are_distinct_from_duplicate_members() {
    let syntax = parse_without_duplicate_keys(r#"{"mediaType":true,}"#).unwrap_err();
    assert_eq!(syntax.code(), "json-syntax-error");
    let incomplete = parse_without_duplicate_keys("{").unwrap_err();
    assert_eq!(incomplete.code(), "json-syntax-error");

    let duplicate =
        parse_without_duplicate_keys(r#"{"mediaType":"one","mediaType":"two"}"#).unwrap_err();
    assert_eq!(duplicate.code(), "duplicate-json-key");
}

#[test]
fn json_syntax_precedes_duplicates_in_bundle_and_statement_text() {
    let bundle =
        parse_without_duplicate_keys(r#"{"mediaType":"one","mediaType":"two",}"#).unwrap_err();
    assert_eq!(bundle.code(), "json-syntax-error");

    let payload = serde_json::to_string(&decoded_payload(DEVELOPMENT_BUNDLE)).unwrap();
    let original = format!("{PREDICATE_MEMBER:?}:{{");
    let duplicate = format!("{PREDICATE_MEMBER:?}:{{{ENVIRONMENT_MEMBER:?}:\"production\",");
    let mut payload = payload.replacen(&original, &duplicate, 1);
    payload.pop();
    let carrier = unsigned_statement_carrier(BASE64.encode(payload));
    let statement = decode_release_statement(carrier.as_bytes()).err().unwrap();
    assert_eq!(statement.code(), "json-syntax-error");
}

#[test]
fn nested_json_syntax_errors_do_not_look_like_duplicate_members() {
    let nested = parse_without_duplicate_keys(r#"{"outer":{"inner":[1,]}}"#).unwrap_err();
    assert_eq!(nested.code(), "json-syntax-error");
    let duplicate = parse_without_duplicate_keys(r#"{"outer":{"inner":1,"inner":2}}"#).unwrap_err();
    assert_eq!(duplicate.code(), "duplicate-json-key");
}

const PRODUCTION_BUNDLE: &[u8] =
    include_bytes!("../../tests/fixtures/release/production.sigstore.json");

fn production_measurements() -> MeasurementTuple {
    MeasurementTuple {
        pcr0: hex::decode("1441e85edceb363a853f1ced82ba9d4576ff4fa35651efd22619da6657769dab71cdacc3062a6327f948e7d39cb8da05").unwrap().try_into().unwrap(),
        pcr1: hex::decode("e83dc536d4cf82daf0e0821e7fdbddf25cd76090602cb67bef7c9d5ab2914417ee6a94bd0c9c1e7ed15a3c3c3bfcc0a3").unwrap().try_into().unwrap(),
        pcr2: hex::decode("8ca95eee5f8da7a7d7f8bc806ec3ebc07a23b1aa16fea4074a2214b1a6cf75b07e547bc21a052f887bdd8ad963e33357").unwrap().try_into().unwrap(),
    }
}

#[test]
fn current_embedded_bundles_reject_the_other_approval_key() {
    let root = embedded_trusted_root().unwrap();
    for (environment, other) in [
        (Pcr0Environment::Development, Pcr0Environment::Production),
        (Pcr0Environment::Production, Pcr0Environment::Development),
    ] {
        let measurements = test_support::embedded_bundle_measurements(environment);
        let foreign_key = approval_key(other).unwrap();
        let result = verify_release_bundle(
            super::embedded::embedded_bundle_bytes(environment),
            &foreign_key,
            &root,
            ReleasePolicy::new(environment, measurements),
        );
        assert!(
            result.is_err(),
            "the {environment:?} bundle must not verify under the {other:?} approval key"
        );
    }
}

#[test]
fn real_bundles_verify_only_with_their_own_approval_keys() {
    let root = embedded_trusted_root().unwrap();
    let development = Pcr0Environment::Development;
    let production = Pcr0Environment::Production;
    let dev_key = approval_key(development).unwrap();
    let prod_key = approval_key(production).unwrap();
    let cases = [
        (
            DEVELOPMENT_BUNDLE,
            measurements(),
            development,
            &dev_key,
            true,
        ),
        (
            DEVELOPMENT_BUNDLE,
            measurements(),
            development,
            &prod_key,
            false,
        ),
        (
            PRODUCTION_BUNDLE,
            production_measurements(),
            production,
            &dev_key,
            false,
        ),
        (
            PRODUCTION_BUNDLE,
            production_measurements(),
            production,
            &prod_key,
            true,
        ),
    ];
    for (bytes, measurements, environment, key, expected) in cases {
        let result = super::verify_at(environment, bytes, key, &root, measurements);
        assert_eq!(result.is_ok(), expected, "{environment:?}: {result:?}");
    }
    let dev_in_prod = super::verify_at(
        production,
        DEVELOPMENT_BUNDLE,
        &dev_key,
        &root,
        measurements(),
    );
    assert_eq!(
        dev_in_prod.unwrap_err().code(),
        "statement-environment-mismatch"
    );
    let prod_in_dev = super::verify_at(
        development,
        PRODUCTION_BUNDLE,
        &prod_key,
        &root,
        production_measurements(),
    );
    assert_eq!(
        prod_in_dev.unwrap_err().code(),
        "statement-environment-mismatch"
    );
}

#[tokio::test]
async fn real_embedded_bundles_are_environment_scoped_and_cached_without_fetching() {
    for (environment, measurements) in [
        (
            Pcr0Environment::Development,
            test_support::embedded_bundle_measurements(Pcr0Environment::Development),
        ),
        (
            Pcr0Environment::Production,
            test_support::embedded_bundle_measurements(Pcr0Environment::Production),
        ),
    ] {
        let (refresher, refresh_calls) = StubRootRefresher::good_root();
        let verifier = ReleaseVerifier::for_test(
            environment,
            approval_key(environment).unwrap(),
            unused_host(),
            embedded_trusted_root().unwrap(),
            refresher,
        );
        let mut document = document();
        document.pcrs.insert(0, measurements.pcr0.to_vec());
        document.pcrs.insert(1, measurements.pcr1.to_vec());
        document.pcrs.insert(2, measurements.pcr2.to_vec());
        let first = verifier.observe(&document).await;
        assert_eq!(first.outcome, ReleaseVerificationOutcome::Verified);
        assert_eq!(first.source, ReleaseBundleSource::Embedded);
        let second = verifier.observe(&document).await;
        assert_eq!(second.source, ReleaseBundleSource::Cache);
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 0);
        let other_environment = match environment {
            Pcr0Environment::Development => Pcr0Environment::Production,
            Pcr0Environment::Production => Pcr0Environment::Development,
        };
        assert!(
            super::embedded::embedded_bundle(other_environment, &measurements.pcr0_hex()).is_none()
        );
    }
}

#[test]
fn embedded_bundles_match_their_pins_and_the_typescript_sdk() {
    use sha2::{Digest, Sha256};
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    for (environment, name) in [
        (Pcr0Environment::Development, "development"),
        (Pcr0Environment::Production, "production"),
    ] {
        let bytes = super::embedded::embedded_bundle_bytes(environment);
        let asset_dir = manifest.join("assets/release").join(name);
        let bundle_name = format!("{name}.sigstore.json");
        let pin = std::fs::read_to_string(asset_dir.join(format!("{bundle_name}.sha256")))
            .expect("the .sha256 pin is committed");
        let pinned = pin.split_whitespace().next().expect("the pin names a hash");
        assert_eq!(hex::encode(Sha256::digest(bytes)), pinned, "{name} pin");
        let pinned_file = pin.split_whitespace().nth(1);
        assert_eq!(
            pinned_file,
            Some(bundle_name.as_str()),
            "{name} pin names the bundle file"
        );
        let sidecar = std::fs::read_to_string(asset_dir.join(format!("{name}.pcr0")))
            .expect("the .pcr0 sidecar is committed");
        let expected_pcr0 =
            hex::encode(test_support::embedded_bundle_measurements(environment).pcr0);
        assert_eq!(sidecar.trim(), expected_pcr0, "{name} .pcr0 sidecar");

        let published = manifest
            .join("../src/lib/releaseEvidence/published")
            .join(&bundle_name);
        let ts_bytes = std::fs::read(&published).expect("the TypeScript SDK ships the bundle");
        assert_eq!(
            bytes,
            ts_bytes.as_slice(),
            "{name} bundle differs between the SDKs"
        );
        let ts_pin =
            std::fs::read_to_string(published.with_file_name(format!("{bundle_name}.sha256")))
                .expect("the TypeScript SDK ships a .sha256 pin");
        assert_eq!(pin, ts_pin, "{name} pins differ between the SDKs");
        let ts_sidecar = std::fs::read_to_string(published.with_file_name(format!("{name}.pcr0")))
            .expect("the TypeScript SDK ships a .pcr0 sidecar");
        assert_eq!(
            sidecar, ts_sidecar,
            "{name} .pcr0 sidecars differ between the SDKs"
        );
    }
}

#[tokio::test]
async fn wrong_environment_bundles_do_not_refresh_or_share_verified_cache() {
    for (environment, bytes, measurements) in [
        (
            Pcr0Environment::Production,
            DEVELOPMENT_BUNDLE,
            measurements(),
        ),
        (
            Pcr0Environment::Development,
            PRODUCTION_BUNDLE,
            production_measurements(),
        ),
    ] {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(bytes))
            .expect(2)
            .mount(&server)
            .await;
        let (refresher, refresh_calls) = StubRootRefresher::good_root();
        let verifier = ReleaseVerifier::for_test(
            environment,
            approval_key(environment).unwrap(),
            Url::parse(&server.uri()).unwrap(),
            embedded_trusted_root().unwrap(),
            refresher,
        );
        let mut document = document();
        document.pcrs.insert(0, measurements.pcr0.to_vec());
        document.pcrs.insert(1, measurements.pcr1.to_vec());
        document.pcrs.insert(2, measurements.pcr2.to_vec());
        for _ in 0..2 {
            let result = verifier.observe(&document).await;
            assert_eq!(result.outcome, ReleaseVerificationOutcome::Rejected);
            assert_eq!(verifier.cache_len(), 0);
        }
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn release_verification_headers_match_wire_fixture() {
    use ReleaseBundleSource::{Cache, Embedded, Remote, Unavailable};

    let mut headers = Vec::new();
    for source in [Embedded, Cache, Remote] {
        let result = ReleaseVerificationResult {
            outcome: ReleaseVerificationOutcome::Verified,
            category: "verified",
            source,
            tlog_verified: true,
            refresh_error: None,
            identity: None,
        };
        for app in [
            Some(ClientApp::Chat),
            Some(ClientApp::Work),
            Some(ClientApp::Proxy),
            None,
        ] {
            headers.push(format_release_verification_header(&result, app));
        }
    }

    let failures = [
        ("bundle-fetch-failed", Remote),
        ("bundle-timeout", Remote),
        ("bundle-not-found", Remote),
        ("bundle-too-large", Remote),
        ("observation-timeout", Unavailable),
        ("json-syntax-error", Remote),
        ("tlog-index-mismatch", Remote),
        ("tlog-unknown-log", Remote),
        ("timestamp-untrusted-authority", Remote),
        ("dsse-signature-invalid", Remote),
        ("checkpoint-origin-mismatch", Remote),
        ("statement-malformed", Remote),
        ("statement-unsupported", Remote),
        ("statement-environment-mismatch", Remote),
        ("statement-measurement-mismatch", Unavailable),
        (super::VERIFIER_FAILED_REASON, Remote),
    ];
    for (category, source) in failures {
        let result = ReleaseVerificationResult::rejected(category, source);
        headers.push(format_release_verification_header(
            &result,
            Some(ClientApp::Work),
        ));
    }

    let mut refresh_failure = ReleaseVerificationResult::rejected("tlog-unknown-log", Embedded);
    refresh_failure.refresh_error = Some(super::TRUST_REFRESH_FAILED_REASON);
    headers.push(format_release_verification_header(
        &refresh_failure,
        Some(ClientApp::Work),
    ));

    // Regenerate after an intentional format change with
    // UPDATE_RELEASE_VERIFICATION_HEADERS=1 (see sdk/README.md).
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/release-verification-headers.json");
    let actual =
        serde_json::json!({ "name": super::RELEASE_VERIFICATION_HEADER, "headers": headers });
    if std::env::var("UPDATE_RELEASE_VERIFICATION_HEADERS").as_deref() == Ok("1") {
        let json = serde_json::to_string_pretty(&actual).unwrap();
        std::fs::write(&fixture, format!("{json}\n")).unwrap();
    }
    let expected = std::fs::read_to_string(&fixture)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", fixture.display()));
    assert_eq!(actual, serde_json::from_str::<Value>(&expected).unwrap());
}

#[test]
fn report_header_falls_back_when_tlog_is_not_verified() {
    let expected_sdk = format_sdk_label(env!("CARGO_PKG_VERSION"));
    let unverified_tlog = ReleaseVerificationResult {
        outcome: ReleaseVerificationOutcome::Verified,
        category: "verified",
        source: ReleaseBundleSource::Embedded,
        tlog_verified: false,
        refresh_error: None,
        identity: None,
    };
    assert_eq!(
        format_release_verification_header(&unverified_tlog, Some(ClientApp::Work)),
        format!(
            "outcome=fallback; source=embedded; reason=verifier-failed; sdk={expected_sdk}; app=work; platform=rust"
        )
    );
}

#[test]
fn sdk_version_label_buckets_major_and_minor_only() {
    assert_eq!(format_sdk_label("5.1.0"), "rust/5.1");
    assert_eq!(format_sdk_label("5.1.0-rc.1"), "rust/5.1");
    assert_eq!(format_sdk_label("5.12-beta+build.9"), "rust/5.12");
    assert_eq!(format_sdk_label("123.456.789"), "rust/123.456");
    assert_eq!(format_sdk_label("1000.1.0"), "rust/other");
    assert_eq!(format_sdk_label("invalid"), "rust/other");
    assert_eq!(format_sdk_label(""), "rust/other");
}
