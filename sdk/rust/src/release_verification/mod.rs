mod bundle;
mod embedded;
mod trust;
#[cfg(test)]
pub(crate) use trust::tuf_http_client;

use crate::attestation::AttestationDocument;
use crate::client_app::ClientApp;
use crate::error::Error;
use crate::pcr::Pcr0Environment;
use bundle::{
    verify_release_bundle, MeasurementTuple, ReleasePolicy, ReleaseVerificationEvidence,
    VerificationFailure, MAX_BUNDLE_BYTES,
};
use futures_util::future::{BoxFuture, Shared, WeakShared};
use futures_util::{FutureExt, StreamExt};
use reqwest::{Client, StatusCode, Url};
use sigstore_trust_root::TrustedRoot;
use sigstore_types::DerPublicKey;
use sigstore_verify::Verifier;
use std::collections::{HashMap, VecDeque};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex as AsyncMutex;

const DEFAULT_BUNDLE_FETCH_TIMEOUT: Duration = Duration::from_secs(3);
pub(super) const DEFAULT_ROOT_REFRESH_TIMEOUT: Duration = Duration::from_secs(4);
pub(super) const DEFAULT_ROOT_REFRESH_COOLDOWN: Duration = Duration::from_secs(15 * 60);
const DEFAULT_OBSERVATION_TIMEOUT: Duration = Duration::from_secs(8);
/// A client meets one release per environment between updates, plus the
/// occasional rollback. This matches the TypeScript SDK's cache size.
const MAX_VERIFIED_CACHE_ENTRIES: usize = 32;
pub(crate) const RELEASE_VERIFICATION_HEADER: &str = "x-maple-release-verification";
const TRUST_REFRESH_FAILED_REASON: &str = "trust-refresh-failed";
const VERIFIER_FAILED_REASON: &str = "verifier-failed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseVerificationOutcome {
    Verified,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseBundleSource {
    Embedded,
    Cache,
    Remote,
    Unavailable,
}

/// Signed source, build and transparency-log data from a verified release,
/// with the environment and authenticated PCR0 the statement was checked
/// against. These values are diagnostics, never authorization policy inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseVerificationIdentity {
    pub environment: Pcr0Environment,
    /// Lowercase hex, 96 characters.
    pub pcr0: String,
    pub repository: String,
    pub commit: String,
    pub build_run_id: String,
    pub build_run_attempt: u64,
    pub log_index: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseVerificationResult {
    pub outcome: ReleaseVerificationOutcome,
    pub category: &'static str,
    pub source: ReleaseBundleSource,
    pub tlog_verified: bool,
    pub refresh_error: Option<&'static str>,
    pub identity: Option<ReleaseVerificationIdentity>,
}

impl ReleaseVerificationResult {
    fn verified(source: ReleaseBundleSource, evidence: ReleaseVerificationEvidence) -> Self {
        let identity = ReleaseVerificationIdentity {
            environment: evidence.environment,
            pcr0: hex::encode(evidence.pcr0),
            repository: evidence.repository,
            commit: evidence.commit,
            build_run_id: evidence.build_run_id,
            build_run_attempt: evidence.build_run_attempt,
            log_index: evidence.log_index,
        };
        Self {
            outcome: ReleaseVerificationOutcome::Verified,
            category: "verified",
            source,
            tlog_verified: true,
            refresh_error: None,
            identity: Some(identity),
        }
    }

    fn rejected(category: &'static str, source: ReleaseBundleSource) -> Self {
        Self {
            outcome: ReleaseVerificationOutcome::Rejected,
            category,
            source,
            tlog_verified: false,
            refresh_error: None,
            identity: None,
        }
    }

    fn clone_for_cache(&self) -> Self {
        Self {
            source: ReleaseBundleSource::Cache,
            ..self.clone()
        }
    }

    pub(crate) fn is_verified_pass(&self) -> bool {
        self.outcome == ReleaseVerificationOutcome::Verified && self.tlog_verified
    }

    pub(crate) fn failure_reason(&self) -> &'static str {
        if self.refresh_error == Some(TRUST_REFRESH_FAILED_REASON) {
            return TRUST_REFRESH_FAILED_REASON;
        }
        if self.outcome == ReleaseVerificationOutcome::Verified {
            return VERIFIER_FAILED_REASON;
        }
        self.category
    }

    #[cfg(test)]
    pub(crate) fn tlog_verified(&self) -> bool {
        self.tlog_verified
    }
}

/// Format the inner `x-maple-release-verification` diagnostic header value.
///
/// The wire shape matches the TypeScript SDK so OpenSecret's gateway parses
/// both SDKs identically: six semicolon-separated fields (`outcome`,
/// `source`, `reason`, `sdk`, `app`, `platform`), with `trust-refresh-failed`
/// folded into `reason` and no separate `refresh` key. Every Rust SDK client
/// reports `platform=rust`; `app` already separates Work, the proxy and
/// Research native.
///
/// `outcome` is `pass` when the Sigstore check passed, or `fallback` when it
/// did not and the legacy PCR0 check decided the session. A session that
/// fails both checks never opens, so `fail` is never written.
pub(crate) fn format_release_verification_header(
    result: &ReleaseVerificationResult,
    client_app: Option<ClientApp>,
) -> String {
    let is_pass = result.is_verified_pass();
    let outcome = if is_pass { "pass" } else { "fallback" };
    let source = match result.source {
        ReleaseBundleSource::Embedded => "embedded",
        ReleaseBundleSource::Cache => "cache",
        ReleaseBundleSource::Remote => "fetched",
        ReleaseBundleSource::Unavailable => "none",
    };
    let reason = if is_pass {
        "none"
    } else {
        result.failure_reason()
    };
    let sdk = format_sdk_label(env!("CARGO_PKG_VERSION"));
    let app = client_app.map_or("other", ClientApp::as_str);
    format!(
        "outcome={outcome}; source={source}; reason={reason}; sdk={sdk}; app={app}; platform=rust"
    )
}

fn format_sdk_label(version: &str) -> String {
    let mut parts = version.split('.');
    let major = parts.next().unwrap_or_default();
    let minor = parts
        .next()
        .and_then(|part| part.split(['-', '+']).next())
        .unwrap_or_default();
    let valid_major =
        !major.is_empty() && major.len() <= 3 && major.bytes().all(|byte| byte.is_ascii_digit());
    let valid_minor =
        !minor.is_empty() && minor.len() <= 3 && minor.bytes().all(|byte| byte.is_ascii_digit());
    if valid_major && valid_minor {
        format!("rust/{major}.{minor}")
    } else {
        "rust/other".to_owned()
    }
}

#[derive(Clone, Copy)]
struct ObservationTimeouts {
    bundle_fetch: Duration,
    root_refresh: Duration,
    overall: Duration,
}

impl Default for ObservationTimeouts {
    fn default() -> Self {
        Self {
            bundle_fetch: DEFAULT_BUNDLE_FETCH_TIMEOUT,
            root_refresh: DEFAULT_ROOT_REFRESH_TIMEOUT,
            overall: DEFAULT_OBSERVATION_TIMEOUT,
        }
    }
}

#[derive(Default)]
struct RootRefreshState {
    last_attempt: Option<Instant>,
}

/// Dropping an observation flight, which happens once its last waiter is
/// gone, prevents queued cryptographic work from starting. Work that already
/// started may finish; its result is discarded with the cancelled flight
/// rather than becoming a later observation result.
struct CancelObservation(Arc<AtomicBool>);

impl Drop for CancelObservation {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

type ObservationFuture = BoxFuture<'static, ReleaseVerificationResult>;

/// Observations currently running, one per measurement tuple. Entries hold
/// weak handles so that the flight is dropped, and its queued work cancelled,
/// once its last waiter goes away.
#[derive(Default)]
struct InFlightObservations {
    next_id: u64,
    flights: HashMap<MeasurementTuple, InFlightEntry>,
}

struct InFlightEntry {
    id: u64,
    flight: WeakShared<ObservationFuture>,
}

/// Removes a flight's entry when the flight completes or is dropped. The id
/// keeps a cancelled flight from removing a newer one for the same tuple.
struct FlightRegistration {
    state: Arc<ReleaseVerifierState>,
    measurements: MeasurementTuple,
    id: u64,
}

impl Drop for FlightRegistration {
    fn drop(&mut self) {
        let mut in_flight = self
            .state
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let is_this_flight = in_flight
            .flights
            .get(&self.measurements)
            .is_some_and(|entry| entry.id == self.id);
        if is_this_flight {
            in_flight.flights.remove(&self.measurements);
        }
    }
}

/// Checks the signed Maple release statement for each attested enclave and
/// keeps verified passes for reuse.
///
/// Clones share one verified-pass cache, one Sigstore trusted root and its
/// refresh cooldown, one HTTP connection pool, and one in-flight observation
/// per measurement tuple. Construct one per environment and pass a clone to
/// every [`crate::OpenSecretClient`] that talks to that environment.
#[derive(Clone)]
pub struct ReleaseVerifier {
    state: Arc<ReleaseVerifierState>,
}

impl std::fmt::Debug for ReleaseVerifier {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ReleaseVerifier")
            .field("environment", &self.state.environment)
            .finish_non_exhaustive()
    }
}

impl ReleaseVerifier {
    /// Construct a verifier for one official OpenSecret environment.
    pub fn new(environment: Pcr0Environment) -> crate::Result<Self> {
        let state = ReleaseVerifierState::new(environment).map_err(Error::Configuration)?;
        Ok(Self {
            state: Arc::new(state),
        })
    }

    /// Return the environment whose release statements this verifier checks.
    pub fn environment(&self) -> Pcr0Environment {
        self.state.environment
    }

    /// Return whether `other` is a clone of this verifier, sharing its cache
    /// and trusted root.
    pub fn shares_state_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }

    pub(crate) async fn observe(
        &self,
        document: &AttestationDocument,
    ) -> ReleaseVerificationResult {
        let Some(measurements) = measurement_tuple(document) else {
            return ReleaseVerificationResult::rejected(
                "statement-measurement-mismatch",
                ReleaseBundleSource::Unavailable,
            );
        };
        let (flight, joined_running_flight) = self.join_or_start_flight(measurements);
        // Each waiter keeps its own deadline. Timing out drops only this
        // waiter's handle; the flight continues while another waiter remains.
        let result = match tokio::time::timeout(self.state.timeouts.overall, flight).await {
            Ok(result) => result,
            Err(_) => {
                return ReleaseVerificationResult::rejected(
                    "observation-timeout",
                    ReleaseBundleSource::Unavailable,
                )
            }
        };
        // A waiter that joined another caller's flight did not load the
        // bundle itself, just as if it had found the pass in the cache.
        let is_verified = result.outcome == ReleaseVerificationOutcome::Verified;
        if joined_running_flight && is_verified {
            return result.clone_for_cache();
        }
        result
    }

    /// Return the running flight for `measurements`, or start one. The flag is
    /// `true` when the caller joined a flight another caller started.
    fn join_or_start_flight(
        &self,
        measurements: MeasurementTuple,
    ) -> (Shared<ObservationFuture>, bool) {
        let mut in_flight = self
            .state
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let running = in_flight
            .flights
            .get(&measurements)
            .and_then(|entry| entry.flight.upgrade());
        if let Some(flight) = running {
            return (flight, true);
        }

        let id = in_flight.next_id;
        in_flight.next_id = id.wrapping_add(1);
        let registration = FlightRegistration {
            state: Arc::clone(&self.state),
            measurements,
            id,
        };
        let state = Arc::clone(&self.state);
        let flight = async move {
            let _registration = registration;
            state.observe_measurements(measurements).await
        }
        .boxed()
        .shared();
        if let Some(weak_flight) = flight.downgrade() {
            let entry = InFlightEntry {
                id,
                flight: weak_flight,
            };
            in_flight.flights.insert(measurements, entry);
        }
        (flight, false)
    }

    #[cfg(test)]
    fn state_mut(&mut self) -> &mut ReleaseVerifierState {
        Arc::get_mut(&mut self.state).expect("test verifiers are configured before sharing")
    }

    #[cfg(test)]
    fn for_test(
        environment: Pcr0Environment,
        approval_key: DerPublicKey,
        bundle_host: Url,
        trusted_root: TrustedRoot,
        root_refresher: Box<dyn trust::RootRefresher>,
    ) -> Self {
        let mut verifier =
            Self::new(Pcr0Environment::Development).expect("embedded test dependencies are valid");
        let state = verifier.state_mut();
        state.environment = environment;
        state.approval_key = approval_key;
        state.bundle_host = bundle_host;
        state.trusted_root = RwLock::new(trusted_root);
        state.root_refresher = root_refresher;
        verifier
    }

    #[cfg(test)]
    pub(crate) fn fetching_for_test(bundle_host: Url) -> Self {
        let mut verifier =
            Self::new(Pcr0Environment::Development).expect("embedded test dependencies are valid");
        let state = verifier.state_mut();
        state.bundle_host = bundle_host;
        state.use_embedded_bundle = false;
        verifier
    }

    #[cfg(test)]
    fn with_timeouts(mut self, timeouts: ObservationTimeouts) -> Self {
        self.state_mut().timeouts = timeouts;
        self
    }

    #[cfg(test)]
    fn with_root_refresh_clock(
        mut self,
        clock: impl Fn() -> Instant + Send + Sync + 'static,
    ) -> Self {
        self.state_mut().root_refresh_clock = Arc::new(clock);
        self
    }

    #[cfg(test)]
    fn without_embedded_bundle(mut self) -> Self {
        self.state_mut().use_embedded_bundle = false;
        self
    }

    #[cfg(test)]
    pub(crate) fn with_worker_start_counter(mut self, counter: Arc<AtomicUsize>) -> Self {
        self.state_mut().worker_start_counter = Some(counter);
        self
    }

    #[cfg(test)]
    fn with_refresh_wait_counter(mut self, counter: Arc<AtomicUsize>) -> Self {
        self.state_mut().refresh_wait_counter = Some(counter);
        self
    }

    #[cfg(test)]
    fn cache_len(&self) -> usize {
        self.state
            .verified_cache
            .lock()
            .map_or(0, |cache| cache.len())
    }

    /// Return how many observations are waiting on the running flight for
    /// `document`, or zero when none is running.
    #[cfg(test)]
    pub(crate) fn flight_waiters(&self, document: &AttestationDocument) -> usize {
        let Some(measurements) = measurement_tuple(document) else {
            return 0;
        };
        let running = {
            let in_flight = self
                .state
                .in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = in_flight.flights.get(&measurements);
            entry.and_then(|entry| entry.flight.upgrade())
        };
        // Release the lock first: if this were the last strong handle, its
        // drop would run FlightRegistration::drop, which takes the lock.
        // The upgraded handle counts itself.
        running
            .and_then(|flight| flight.strong_count())
            .map_or(0, |count| count - 1)
    }

    #[cfg(test)]
    fn has_flight_entries(&self) -> bool {
        let in_flight = self
            .state
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        !in_flight.flights.is_empty()
    }
}

struct ReleaseVerifierState {
    environment: Pcr0Environment,
    approval_key: DerPublicKey,
    bundle_host: Url,
    http: Client,
    trusted_root: RwLock<TrustedRoot>,
    root_generation: AtomicU64,
    root_refresher: Box<dyn trust::RootRefresher>,
    refresh_lock: AsyncMutex<RootRefreshState>,
    root_refresh_clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    /// Verified passes, oldest first.
    verified_cache: Mutex<VecDeque<(MeasurementTuple, ReleaseVerificationResult)>>,
    in_flight: Mutex<InFlightObservations>,
    timeouts: ObservationTimeouts,
    #[cfg(test)]
    use_embedded_bundle: bool,
    #[cfg(test)]
    worker_start_counter: Option<Arc<AtomicUsize>>,
    #[cfg(test)]
    refresh_wait_counter: Option<Arc<AtomicUsize>>,
}

impl ReleaseVerifierState {
    fn new(environment: Pcr0Environment) -> Result<Self, String> {
        let http = Client::builder()
            .tls_backend_preconfigured(crate::tls::http2_client_config())
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| "cannot construct release verification HTTP client".to_owned())?;
        Ok(Self {
            environment,
            approval_key: trust::approval_key(environment)?,
            bundle_host: trust::bundle_host(environment),
            http,
            trusted_root: RwLock::new(trust::embedded_trusted_root()?),
            root_generation: AtomicU64::new(0),
            root_refresher: Box::new(trust::SigstoreTufRefresher),
            refresh_lock: AsyncMutex::new(RootRefreshState::default()),
            root_refresh_clock: Arc::new(Instant::now),
            verified_cache: Mutex::new(VecDeque::new()),
            in_flight: Mutex::new(InFlightObservations::default()),
            timeouts: ObservationTimeouts::default(),
            #[cfg(test)]
            use_embedded_bundle: true,
            #[cfg(test)]
            worker_start_counter: None,
            #[cfg(test)]
            refresh_wait_counter: None,
        })
    }

    async fn observe_measurements(
        &self,
        measurements: MeasurementTuple,
    ) -> ReleaseVerificationResult {
        let cancelled = Arc::new(AtomicBool::new(false));
        let _cancel_on_drop = CancelObservation(Arc::clone(&cancelled));
        let approval_key = self.approval_key.clone();
        let cached_result = self.cached_result(&measurements);
        if let Some(result) = cached_result {
            return result.clone_for_cache();
        }

        let candidate = self.load_bundle_candidate(&measurements).await;
        let (bytes, source) = match candidate {
            Ok(candidate) => candidate,
            Err(result) => return result,
        };
        let result = self
            .verify_candidate(bytes, source, &approval_key, &measurements, &cancelled)
            .await;
        let is_verified = result.outcome == ReleaseVerificationOutcome::Verified;
        if is_verified {
            self.cache_verified(measurements, result.clone());
        }
        result
    }

    fn cached_result(&self, measurements: &MeasurementTuple) -> Option<ReleaseVerificationResult> {
        let cache = self.verified_cache.lock().ok()?;
        let entry = cache.iter().find(|(cached, _)| cached == measurements);
        entry.map(|(_, result)| result.clone())
    }

    fn cache_verified(&self, measurements: MeasurementTuple, result: ReleaseVerificationResult) {
        let has_verified_tlog = result.tlog_verified;
        if !has_verified_tlog {
            return;
        }
        let Ok(mut cache) = self.verified_cache.lock() else {
            return;
        };
        let is_full = cache.len() >= MAX_VERIFIED_CACHE_ENTRIES;
        if is_full {
            cache.pop_front();
        }
        cache.push_back((measurements, result));
    }

    fn embedded_bundle(&self, measurements: &MeasurementTuple) -> Option<&'static [u8]> {
        #[cfg(test)]
        let use_embedded_bundle = self.use_embedded_bundle;
        #[cfg(test)]
        if !use_embedded_bundle {
            return None;
        }
        embedded::embedded_bundle(self.environment, &measurements.pcr0_hex())
    }

    async fn load_bundle_candidate(
        &self,
        measurements: &MeasurementTuple,
    ) -> Result<(Vec<u8>, ReleaseBundleSource), ReleaseVerificationResult> {
        if let Some(bytes) = self.embedded_bundle(measurements) {
            return Ok((bytes.to_vec(), ReleaseBundleSource::Embedded));
        }
        let bytes = self.fetch_bundle(measurements).await.map_err(|error| {
            ReleaseVerificationResult::rejected(error.code(), ReleaseBundleSource::Remote)
        })?;
        Ok((bytes, ReleaseBundleSource::Remote))
    }

    async fn fetch_bundle(
        &self,
        measurements: &MeasurementTuple,
    ) -> Result<Vec<u8>, VerificationFailure> {
        let path = format!("{}.json", measurements.pcr0_hex());
        let url = self
            .bundle_host
            .join(&path)
            .map_err(|_| VerificationFailure::fetch("bundle-fetch-failed"))?;
        let response = self
            .http
            .get(url)
            .timeout(self.timeouts.bundle_fetch)
            .send()
            .await
            .map_err(|error| VerificationFailure::fetch(fetch_error_code(&error)))?;
        let is_not_found = response.status() == StatusCode::NOT_FOUND;
        if is_not_found {
            return Err(VerificationFailure::fetch("bundle-not-found"));
        }
        let is_success = response.status().is_success();
        if !is_success {
            return Err(VerificationFailure::fetch("bundle-fetch-failed"));
        }
        let declared_body_exceeds_limit = response
            .content_length()
            .is_some_and(|length| length > MAX_BUNDLE_BYTES as u64);
        if declared_body_exceeds_limit {
            return Err(VerificationFailure::fetch("bundle-too-large"));
        }

        let mut bytes = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk =
                chunk.map_err(|error| VerificationFailure::fetch(fetch_error_code(&error)))?;
            let streamed_body_exceeds_limit =
                bytes.len().saturating_add(chunk.len()) > MAX_BUNDLE_BYTES;
            if streamed_body_exceeds_limit {
                return Err(VerificationFailure::fetch("bundle-too-large"));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    async fn verify_candidate(
        &self,
        bytes: Vec<u8>,
        source: ReleaseBundleSource,
        approval_key: &DerPublicKey,
        measurements: &MeasurementTuple,
        cancelled: &Arc<AtomicBool>,
    ) -> ReleaseVerificationResult {
        let generation = self.root_generation.load(Ordering::Acquire);
        let first_result = self
            .verify_once(
                bytes.clone(),
                approval_key.clone(),
                *measurements,
                cancelled,
            )
            .await;
        let first_error = match first_result {
            Ok(evidence) => return ReleaseVerificationResult::verified(source, evidence),
            Err(error) => error,
        };
        let is_refreshable = first_error.refreshable();
        if !is_refreshable {
            return ReleaseVerificationResult::rejected(first_error.code(), source);
        }

        let should_retry = match self.prepare_root_retry(generation).await {
            Ok(should_retry) => should_retry,
            Err(refresh_error) => {
                let mut result = ReleaseVerificationResult::rejected(first_error.code(), source);
                result.refresh_error = Some(refresh_error.code());
                return result;
            }
        };
        if !should_retry {
            return ReleaseVerificationResult::rejected(first_error.code(), source);
        }

        // At most one retry, either with this task's refreshed root or with
        // the root another concurrent verifier just refreshed.
        match self
            .verify_once(bytes, approval_key.clone(), *measurements, cancelled)
            .await
        {
            Ok(evidence) => ReleaseVerificationResult::verified(source, evidence),
            Err(error) => ReleaseVerificationResult::rejected(error.code(), source),
        }
    }

    /// Return whether to retry against a newly installed root. `Ok(false)`
    /// skips an attempt during cooldown; `Err` records a failed attempt.
    async fn prepare_root_retry(&self, generation: u64) -> Result<bool, VerificationFailure> {
        #[cfg(test)]
        if let Some(counter) = &self.refresh_wait_counter {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        let mut refresh_state = self.refresh_lock.lock().await;
        let root_changed = self.root_generation.load(Ordering::Acquire) != generation;
        if root_changed {
            return Ok(true);
        }

        let now = (self.root_refresh_clock)();
        let cooldown_active = refresh_state.last_attempt.is_some_and(|last_attempt| {
            now.saturating_duration_since(last_attempt) < DEFAULT_ROOT_REFRESH_COOLDOWN
        });
        if cooldown_active {
            return Ok(false);
        }

        self.attempt_root_refresh(&mut refresh_state).await?;
        Ok(true)
    }

    async fn attempt_root_refresh(
        &self,
        refresh_state: &mut RootRefreshState,
    ) -> Result<(), VerificationFailure> {
        // Record the start before awaiting the network so errors, timeouts and
        // cancellation all throttle the next attempt.
        refresh_state.last_attempt = Some((self.root_refresh_clock)());
        let refreshed_root =
            match tokio::time::timeout(self.timeouts.root_refresh, self.root_refresher.refresh())
                .await
            {
                Ok(Ok(refreshed_root)) => refreshed_root,
                Ok(Err(())) | Err(_) => return Err(VerificationFailure::refresh()),
            };

        // Do not publish a root that cannot build the verifier. The installed
        // root and its generation change together only after this succeeds.
        if Verifier::new(&refreshed_root).is_err() {
            return Err(VerificationFailure::refresh());
        }
        let mut installed_root = match self.trusted_root.write() {
            Ok(root) => root,
            Err(_) => return Err(VerificationFailure::refresh()),
        };
        *installed_root = refreshed_root;
        self.root_generation.fetch_add(1, Ordering::AcqRel);
        Ok(())
    }

    async fn verify_once(
        &self,
        bytes: Vec<u8>,
        approval_key: DerPublicKey,
        measurements: MeasurementTuple,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<ReleaseVerificationEvidence, VerificationFailure> {
        let trusted_root = {
            let trusted_root = self
                .trusted_root
                .read()
                .map_err(|_| VerificationFailure::policy("verifier-failed"))?;
            trusted_root.clone()
        };
        let environment = self.environment;
        let cancelled = Arc::clone(cancelled);
        #[cfg(test)]
        let worker_start_counter = self.worker_start_counter.clone();
        tokio::task::spawn_blocking(move || {
            // Do not begin queued cryptographic work after cancellation. If this
            // check passes, already-running work may finish without interruption.
            let is_cancelled = cancelled.load(Ordering::Acquire);
            if is_cancelled {
                return Err(VerificationFailure::policy("verifier-failed"));
            }
            #[cfg(test)]
            if let Some(counter) = worker_start_counter {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            verify_at(
                environment,
                &bytes,
                &approval_key,
                &trusted_root,
                measurements,
            )
            .inspect(|evidence| {
                debug_assert!(evidence.tlog_verified);
            })
        })
        .await
        .map_err(|_| VerificationFailure::policy("verifier-failed"))?
    }
}

fn verify_at(
    environment: Pcr0Environment,
    bytes: &[u8],
    approval_key: &DerPublicKey,
    trusted_root: &TrustedRoot,
    measurements: MeasurementTuple,
) -> Result<ReleaseVerificationEvidence, VerificationFailure> {
    verify_release_bundle(
        bytes,
        approval_key,
        trusted_root,
        ReleasePolicy::new(environment, measurements),
    )
}

fn fetch_error_code(error: &reqwest::Error) -> &'static str {
    let is_timeout = error.is_timeout();
    if is_timeout {
        "bundle-timeout"
    } else {
        "bundle-fetch-failed"
    }
}

impl VerificationFailure {
    fn fetch(code: &'static str) -> Self {
        Self::policy(code)
    }

    fn refresh() -> Self {
        Self::policy(TRUST_REFRESH_FAILED_REASON)
    }
}

fn measurement_tuple(document: &AttestationDocument) -> Option<MeasurementTuple> {
    Some(MeasurementTuple {
        pcr0: authenticated_pcr(document, 0)?,
        pcr1: authenticated_pcr(document, 1)?,
        pcr2: authenticated_pcr(document, 2)?,
    })
}

fn authenticated_pcr(document: &AttestationDocument, index: usize) -> Option<[u8; 48]> {
    document.pcrs.get(&index)?.as_slice().try_into().ok()
}

#[cfg(test)]
mod corpus_tests;
#[cfg(test)]
mod statement_tests;
#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
mod tests;
