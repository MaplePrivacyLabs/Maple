//! Bounded route and outcome diagnostics for Transport V2.
//!
//! Each ordinary event uses the dedicated target in [`TARGET`] and a fixed set of
//! field names, so an operator can filter a narrow time window by stage, route
//! class and outcome without enabling broad `DEBUG` logging.
//!
//! The bounded vocabulary below is the whole surface for this target. The request
//! target is reduced to one of the allowlisted [`Route`] classes; the query
//! string, dynamic path segments, raw headers, bodies, credentials, provider
//! payloads, user identifiers, session identifiers and transport request IDs
//! are never recorded here. A separate account event is defined in
//! [`super::account`]. The optional `x-maple-release-verification` inner header
//! is reduced to fixed allowlisted tokens and a bounded SDK version label
//! before aggregation; its raw text is never logged. Before the envelope
//! decrypts there is no trustworthy route, so those events use [`Route::UNKNOWN`].
//!
//! There is deliberately no correlation key. The only identifiers on this path
//! (`X-Session-Id`, `X-OpenSecret-Routing-Key`, the client-chosen request ID)
//! are client-controlled, so joining an edge event to a gateway stage would
//! require trusting attacker-supplied input. See
//! `services/opensecret/docs/transport-v2-diagnostics.md`.

use std::{
    collections::{BTreeMap, HashMap},
    env,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::Instant,
};

use super::account::AccountDiagnostic;

/// Dedicated tracing target for Transport V2 diagnostics.
pub(crate) const TARGET: &str = "opensecret.transport_v2.diagnostics";

/// Inner logical header carrying one-shot Sigstore release-verification telemetry.
pub(crate) const RELEASE_VERIFICATION_HEADER: &str = "x-maple-release-verification";
const MAX_RELEASE_VERIFICATION_HEADER_BYTES: usize = 512;
const MAX_RELEASE_VERIFICATION_SDKS: usize = 32;
const MAX_SDK_VERSION_DIGITS: usize = 3;

/// Allowlisted route classes. Matching only inspects a fixed prefix of the
/// path; everything after it is discarded. Unmatched targets collapse to
/// [`Route::OTHER`], so a caller cannot inject arbitrary text into `route`.
const ROUTE_CLASSES: &[(&[&str], &str)] = &[
    (&["health-check"], "health_check"),
    (&["ok"], "ok"),
    (&["attestation"], "attestation"),
    (&["protected"], "protected"),
    (&["login"], "login"),
    (&["logout"], "login"),
    (&["register"], "login"),
    (&["refresh"], "login"),
    (&["verify-email"], "login"),
    (&["password-reset"], "login"),
    (&["auth"], "auth"),
    (&["oauth"], "oauth"),
    (&["recovery"], "recovery"),
    (&["platform"], "platform"),
    (&["api", "v1"], "api_v1"),
    (&["v1", "chat", "completions"], "v1_chat_completions"),
    (&["v1", "completions"], "v1_completions"),
    (&["v1", "responses"], "v1_responses"),
    (&["v1", "conversations"], "v1_conversations"),
    (&["v1", "conversation-projects"], "v1_conversation_projects"),
    (&["v1", "instructions"], "v1_instructions"),
    (&["v1", "models"], "v1_models"),
    (&["v1", "embeddings"], "v1_embeddings"),
    (&["v1", "audio"], "v1_audio"),
    (&["v1", "systemone"], "v1_systemone"),
    (&["v1", "decisions"], "v1_decisions"),
    (&["v1", "web"], "v1_web"),
    (&["v1", "admin"], "v1_admin"),
    (&["v1", "users"], "v1_users"),
    (&["v1", "remote"], "v1_remote"),
];

const ROUTE_COUNT: usize = 2 + ROUTE_CLASSES.len();

/// A bounded route label: `unknown`, `other`, or an allowlisted class.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Route(usize);

impl Route {
    pub(crate) const UNKNOWN: Self = Self(0);
    pub(crate) const OTHER: Self = Self(1);

    pub(crate) fn name(self) -> &'static str {
        if self.0 == Self::UNKNOWN.0 {
            "unknown"
        } else if self.0 == Self::OTHER.0 {
            "other"
        } else {
            ROUTE_CLASSES[self.0 - 2].1
        }
    }

    const fn index(self) -> usize {
        self.0
    }
}

/// Reduce a validated logical target to an allowlisted route class.
pub(crate) fn classify_target(target: &str) -> Route {
    let path = target.split('?').next().unwrap_or_default();
    let mut segments = ["", "", ""];
    let mut count = 0;
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        if count == segments.len() {
            break;
        }
        segments[count] = segment;
        count += 1;
    }
    for (index, (prefix, _)) in ROUTE_CLASSES.iter().enumerate() {
        if prefix.len() <= count
            && prefix
                .iter()
                .zip(segments.iter())
                .all(|(expected, actual)| expected == actual)
        {
            return Route(index + 2);
        }
    }
    Route::OTHER
}

/// Allowlisted method label; unknown tokens collapse to `other`.
pub(crate) fn classify_method(method: &str) -> &'static str {
    match method {
        "GET" => "GET",
        "POST" => "POST",
        "PUT" => "PUT",
        "PATCH" => "PATCH",
        "DELETE" => "DELETE",
        "HEAD" => "HEAD",
        "OPTIONS" => "OPTIONS",
        _ => "other",
    }
}

const STAGE_COUNT: usize = 6;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Stage {
    Admission,
    EnvelopeDecode,
    InnerDispatch,
    LogicalResponse,
    EncryptedResponse,
    StreamTerminal,
}

impl Stage {
    pub(crate) const ALL: [Stage; STAGE_COUNT] = [
        Stage::Admission,
        Stage::EnvelopeDecode,
        Stage::InnerDispatch,
        Stage::LogicalResponse,
        Stage::EncryptedResponse,
        Stage::StreamTerminal,
    ];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Stage::Admission => "admission",
            Stage::EnvelopeDecode => "envelope_decode",
            Stage::InnerDispatch => "inner_dispatch",
            Stage::LogicalResponse => "logical_response",
            Stage::EncryptedResponse => "encrypted_response",
            Stage::StreamTerminal => "stream_terminal",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }
}

const OUTCOME_COUNT: usize = 13;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Outcome {
    Admitted,
    Rejected,
    Decoded,
    Dispatched,
    Success,
    ClientError,
    ServerError,
    Fallback,
    Started,
    StartFailed,
    Ended,
    Failed,
    Disconnected,
}

impl Outcome {
    pub(crate) const ALL: [Outcome; OUTCOME_COUNT] = [
        Outcome::Admitted,
        Outcome::Rejected,
        Outcome::Decoded,
        Outcome::Dispatched,
        Outcome::Success,
        Outcome::ClientError,
        Outcome::ServerError,
        Outcome::Fallback,
        Outcome::Started,
        Outcome::StartFailed,
        Outcome::Ended,
        Outcome::Failed,
        Outcome::Disconnected,
    ];

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Outcome::Admitted => "admitted",
            Outcome::Rejected => "rejected",
            Outcome::Decoded => "decoded",
            Outcome::Dispatched => "dispatched",
            Outcome::Success => "success",
            Outcome::ClientError => "client_error",
            Outcome::ServerError => "server_error",
            Outcome::Fallback => "fallback",
            Outcome::Started => "started",
            Outcome::StartFailed => "start_failed",
            Outcome::Ended => "ended",
            Outcome::Failed => "failed",
            Outcome::Disconnected => "disconnected",
        }
    }

    const fn index(self) -> usize {
        self as usize
    }

    /// Class of an application status at `logical_response`. Only 4xx and 5xx
    /// are errors; informational and redirect statuses are not failures.
    pub(crate) const fn from_inner_status(status: u16) -> Self {
        match status {
            400..=499 => Outcome::ClientError,
            500..=599 => Outcome::ServerError,
            _ => Outcome::Success,
        }
    }

    /// Exceptional outcomes are always candidates for a log line, bounded by
    /// the volume budget. Everything else is a per-request success event and is
    /// sampled.
    const fn is_exceptional(self) -> bool {
        matches!(
            self,
            Outcome::Rejected
                | Outcome::ClientError
                | Outcome::ServerError
                | Outcome::Fallback
                | Outcome::StartFailed
                | Outcome::Failed
                | Outcome::Disconnected
        )
    }

    const fn level(self) -> tracing::Level {
        match self {
            Outcome::ServerError
            | Outcome::Fallback
            | Outcome::StartFailed
            | Outcome::Failed
            | Outcome::Disconnected => tracing::Level::WARN,
            _ => tracing::Level::INFO,
        }
    }
}

const CELLS: usize = STAGE_COUNT * ROUTE_COUNT * OUTCOME_COUNT;

fn cell(stage: Stage, route: Route, outcome: Outcome) -> usize {
    (stage.index() * ROUTE_COUNT + route.index()) * OUTCOME_COUNT + outcome.index()
}

struct Counters {
    cells: Box<[AtomicU64]>,
}

impl Counters {
    fn new() -> Self {
        Self {
            cells: (0..CELLS).map(|_| AtomicU64::new(0)).collect(),
        }
    }

    fn add(&self, index: usize) {
        self.cells[index].fetch_add(1, Ordering::Relaxed);
    }

    fn take(&self, index: usize) -> u64 {
        self.cells[index].swap(0, Ordering::Relaxed)
    }

    fn get(&self, index: usize) -> u64 {
        self.cells[index].load(Ordering::Relaxed)
    }
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

#[derive(Clone, Copy, Debug)]
struct Volume {
    sample_permille: u64,
    exceptional_burst: f64,
    exceptional_per_minute: f64,
}

impl Volume {
    fn from_env() -> Self {
        let sample_permille = env_u64("TRANSPORT_V2_DIAGNOSTICS_SAMPLE_PERMILLE", 10).min(1000);
        let exceptional_burst =
            env_u64("TRANSPORT_V2_DIAGNOSTICS_EXCEPTIONAL_BURST", 20).min(10_000) as f64;
        let exceptional_per_minute =
            env_u64("TRANSPORT_V2_DIAGNOSTICS_EXCEPTIONAL_PER_MINUTE", 60).min(60_000) as f64;
        Self {
            sample_permille,
            exceptional_burst,
            exceptional_per_minute,
        }
    }
}

fn env_u64(name: &str, default: u64) -> u64 {
    env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(default)
}

/// Per-request diagnostic context once a route is known.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RequestDiagnostics {
    route: Route,
    account_route: &'static str,
    method: &'static str,
    inner_status: Option<u16>,
}

impl RequestDiagnostics {
    pub(crate) const fn unknown() -> Self {
        Self {
            route: Route::UNKNOWN,
            account_route: "unknown",
            method: "other",
            inner_status: None,
        }
    }

    pub(crate) fn from_envelope(method: &str, target: &str) -> Self {
        let route = classify_target(target);
        // Distinguish account operations without changing the existing
        // aggregate buckets or logging a path, key name or provider.
        let account_route = match target.split('?').next().unwrap_or_default() {
            "/register" => "register",
            "/refresh" => "refresh",
            "/logout" => "logout",
            "/password-reset/v2/complete" => "password_reset",
            "/auth/managed-host/refresh" => "managed_refresh",
            "/auth/managed-host/logout" => "managed_logout",
            "/protected/api-keys" => "api_keys",
            path if path.starts_with("/protected/api-keys/") => "api_keys",
            _ => route.name(),
        };
        Self {
            route,
            account_route,
            method: classify_method(method),
            inner_status: None,
        }
    }

    pub(crate) const fn with_inner_status(mut self, status: u16) -> Self {
        self.inner_status = Some(status);
        self
    }

    pub(crate) const fn route(self) -> Route {
        self.route
    }

    pub(super) const fn account_route(self) -> &'static str {
        self.account_route
    }

    pub(crate) const fn method(self) -> &'static str {
        self.method
    }

    pub(crate) const fn inner_status(self) -> Option<u16> {
        self.inner_status
    }
}

/// Bounded allowlisted outcome for `x-maple-release-verification`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ReleaseVerificationOutcome {
    Pass,
    Fallback,
    Other,
}

impl ReleaseVerificationOutcome {
    fn parse(raw: &str) -> Self {
        match raw {
            "pass" => Self::Pass,
            "fallback" => Self::Fallback,
            _ => Self::Other,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fallback => "fallback",
            Self::Other => "other",
        }
    }
}

/// Bounded allowlisted bundle source for `x-maple-release-verification`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ReleaseVerificationSource {
    Embedded,
    Fetched,
    Cache,
    None,
    Other,
}

impl ReleaseVerificationSource {
    fn parse(raw: &str) -> Self {
        match raw {
            "embedded" => Self::Embedded,
            "fetched" => Self::Fetched,
            "cache" => Self::Cache,
            "none" => Self::None,
            _ => Self::Other,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Embedded => "embedded",
            Self::Fetched => "fetched",
            Self::Cache => "cache",
            Self::None => "none",
            Self::Other => "other",
        }
    }
}

/// Bounded allowlisted verification failure category for `x-maple-release-verification`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ReleaseVerificationReason {
    None,
    TrustRefreshFailed,
    BundleFetchFailed,
    BundleTimeout,
    BundleNotFound,
    BundleTooLarge,
    ObservationTimeout,
    JsonSyntaxError,
    TlogIndexMismatch,
    TlogUnknownLog,
    TimestampUntrustedAuthority,
    DsseSignatureInvalid,
    CheckpointOriginMismatch,
    StatementMalformed,
    StatementUnsupported,
    StatementEnvironmentMismatch,
    StatementMeasurementMismatch,
    VerifierFailed,
    Other,
}

impl ReleaseVerificationReason {
    fn parse(raw: &str) -> Self {
        match raw {
            "none" => Self::None,
            "trust-refresh-failed" => Self::TrustRefreshFailed,
            "bundle-fetch-failed" => Self::BundleFetchFailed,
            "bundle-timeout" => Self::BundleTimeout,
            "bundle-not-found" => Self::BundleNotFound,
            "bundle-too-large" => Self::BundleTooLarge,
            "observation-timeout" => Self::ObservationTimeout,
            "json-syntax-error" => Self::JsonSyntaxError,
            "tlog-index-mismatch" => Self::TlogIndexMismatch,
            "tlog-unknown-log" => Self::TlogUnknownLog,
            "timestamp-untrusted-authority" => Self::TimestampUntrustedAuthority,
            "dsse-signature-invalid" => Self::DsseSignatureInvalid,
            "checkpoint-origin-mismatch" => Self::CheckpointOriginMismatch,
            "statement-malformed" => Self::StatementMalformed,
            "statement-unsupported" => Self::StatementUnsupported,
            "statement-environment-mismatch" => Self::StatementEnvironmentMismatch,
            "statement-measurement-mismatch" => Self::StatementMeasurementMismatch,
            "verifier-failed" => Self::VerifierFailed,
            _ => Self::Other,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::TrustRefreshFailed => "trust-refresh-failed",
            Self::BundleFetchFailed => "bundle-fetch-failed",
            Self::BundleTimeout => "bundle-timeout",
            Self::BundleNotFound => "bundle-not-found",
            Self::BundleTooLarge => "bundle-too-large",
            Self::ObservationTimeout => "observation-timeout",
            Self::JsonSyntaxError => "json-syntax-error",
            Self::TlogIndexMismatch => "tlog-index-mismatch",
            Self::TlogUnknownLog => "tlog-unknown-log",
            Self::TimestampUntrustedAuthority => "timestamp-untrusted-authority",
            Self::DsseSignatureInvalid => "dsse-signature-invalid",
            Self::CheckpointOriginMismatch => "checkpoint-origin-mismatch",
            Self::StatementMalformed => "statement-malformed",
            Self::StatementUnsupported => "statement-unsupported",
            Self::StatementEnvironmentMismatch => "statement-environment-mismatch",
            Self::StatementMeasurementMismatch => "statement-measurement-mismatch",
            Self::VerifierFailed => "verifier-failed",
            Self::Other => "other",
        }
    }
}

/// Bounded allowlisted app token for `x-maple-release-verification`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ReleaseVerificationApp {
    Chat,
    Work,
    Proxy,
    Other,
}

impl ReleaseVerificationApp {
    fn parse(raw: &str) -> Self {
        match raw {
            "chat" => Self::Chat,
            "work" => Self::Work,
            "proxy" => Self::Proxy,
            _ => Self::Other,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Work => "work",
            Self::Proxy => "proxy",
            Self::Other => "other",
        }
    }
}

/// Bounded allowlisted platform token for `x-maple-release-verification`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum ReleaseVerificationPlatform {
    WebChromium,
    WebSafari,
    WebFirefox,
    Desktop,
    Ios,
    Android,
    Rust,
    Other,
}

impl ReleaseVerificationPlatform {
    fn parse(raw: &str) -> Self {
        match raw {
            "web-chromium" => Self::WebChromium,
            "web-safari" => Self::WebSafari,
            "web-firefox" => Self::WebFirefox,
            "desktop" => Self::Desktop,
            "ios" => Self::Ios,
            "android" => Self::Android,
            "rust" => Self::Rust,
            _ => Self::Other,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::WebChromium => "web-chromium",
            Self::WebSafari => "web-safari",
            Self::WebFirefox => "web-firefox",
            Self::Desktop => "desktop",
            Self::Ios => "ios",
            Self::Android => "android",
            Self::Rust => "rust",
            Self::Other => "other",
        }
    }
}

/// Bounded SDK label (`ts/<major>.<minor>`, `rust/<major>.<minor>`, or `other`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ReleaseVerificationSdk {
    Tracked(String),
    Other,
}

impl ReleaseVerificationSdk {
    fn parse(raw: &str) -> Self {
        let Some((family, version)) = raw.split_once('/') else {
            return Self::Other;
        };
        let is_known_family = matches!(family, "ts" | "rust");
        if !is_known_family {
            return Self::Other;
        }
        let Some((major, minor)) = version.split_once('.') else {
            return Self::Other;
        };
        if !is_sdk_version_component(major) || !is_sdk_version_component(minor) {
            return Self::Other;
        }
        Self::Tracked(format!("{family}/{major}.{minor}"))
    }
}

fn is_sdk_version_component(part: &str) -> bool {
    let valid_len = (1..=MAX_SDK_VERSION_DIGITS).contains(&part.len());
    valid_len && part.bytes().all(|byte| byte.is_ascii_digit())
}

/// Parsed, allowlisted release-verification diagnostic report.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ReleaseVerificationReport {
    pub(crate) outcome: ReleaseVerificationOutcome,
    pub(crate) source: ReleaseVerificationSource,
    pub(crate) reason: ReleaseVerificationReason,
    pub(crate) sdk: ReleaseVerificationSdk,
    pub(crate) app: ReleaseVerificationApp,
    pub(crate) platform: ReleaseVerificationPlatform,
}

enum FieldSlot<T> {
    Unset,
    Set(T),
    Duplicate,
}

impl<T> FieldSlot<T> {
    fn set(&mut self, value: T) {
        *self = match self {
            Self::Unset => Self::Set(value),
            Self::Set(_) | Self::Duplicate => Self::Duplicate,
        };
    }

    fn into_or(self, fallback: T) -> T {
        match self {
            Self::Set(value) => value,
            Self::Unset | Self::Duplicate => fallback,
        }
    }
}

impl ReleaseVerificationReport {
    pub(crate) const fn other() -> Self {
        Self {
            outcome: ReleaseVerificationOutcome::Other,
            source: ReleaseVerificationSource::Other,
            reason: ReleaseVerificationReason::Other,
            sdk: ReleaseVerificationSdk::Other,
            app: ReleaseVerificationApp::Other,
            platform: ReleaseVerificationPlatform::Other,
        }
    }

    /// Parse semicolon-separated `key=value` pairs through fixed allowlists.
    /// Oversized, control-character, or syntactically invalid headers collapse
    /// completely to `other`; unknown keys are ignored; duplicate known keys
    /// collapse that field to `other`.
    pub(crate) fn parse(raw: &str) -> Self {
        let is_empty_or_oversized =
            raw.is_empty() || raw.len() > MAX_RELEASE_VERIFICATION_HEADER_BYTES;
        if is_empty_or_oversized {
            return Self::other();
        }
        let has_control_byte = raw.bytes().any(|byte| byte.is_ascii_control());
        if has_control_byte {
            return Self::other();
        }

        let mut outcome = FieldSlot::Unset;
        let mut source = FieldSlot::Unset;
        let mut reason = FieldSlot::Unset;
        let mut sdk = FieldSlot::Unset;
        let mut app = FieldSlot::Unset;
        let mut platform = FieldSlot::Unset;

        for segment in raw.split(';') {
            let trimmed = segment.trim_matches(' ');
            if trimmed.is_empty() {
                continue;
            }
            let Some((key, value)) = trimmed.split_once('=') else {
                return Self::other();
            };
            match key {
                "outcome" => outcome.set(ReleaseVerificationOutcome::parse(value)),
                "source" => source.set(ReleaseVerificationSource::parse(value)),
                "reason" => reason.set(ReleaseVerificationReason::parse(value)),
                "sdk" => sdk.set(ReleaseVerificationSdk::parse(value)),
                "app" => app.set(ReleaseVerificationApp::parse(value)),
                "platform" => platform.set(ReleaseVerificationPlatform::parse(value)),
                _ => {}
            }
        }

        Self {
            outcome: outcome.into_or(ReleaseVerificationOutcome::Other),
            source: source.into_or(ReleaseVerificationSource::Other),
            reason: reason.into_or(ReleaseVerificationReason::Other),
            sdk: sdk.into_or(ReleaseVerificationSdk::Other),
            app: app.into_or(ReleaseVerificationApp::Other),
            platform: platform.into_or(ReleaseVerificationPlatform::Other),
        }
    }
}

/// Interned SDK label: 0 is the shared `other` bucket, any other value a
/// 1-based index into `ReleaseVerificationStore::tracked_sdks`.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct SdkSlot(u8);

impl SdkSlot {
    const OTHER: Self = Self(0);
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct ReleaseVerificationKey {
    outcome: ReleaseVerificationOutcome,
    source: ReleaseVerificationSource,
    reason: ReleaseVerificationReason,
    sdk: SdkSlot,
    app: ReleaseVerificationApp,
    platform: ReleaseVerificationPlatform,
}

#[derive(Clone, Copy, Debug, Default)]
struct ReleaseVerificationCounts {
    window: u64,
    total: u64,
}

struct ReleaseVerificationAggregateRow {
    outcome: ReleaseVerificationOutcome,
    source: ReleaseVerificationSource,
    reason: ReleaseVerificationReason,
    sdk: String,
    app: ReleaseVerificationApp,
    platform: ReleaseVerificationPlatform,
    window: u64,
    total: u64,
}

#[derive(Default)]
struct ReleaseVerificationStore {
    tracked_sdks: Vec<String>,
    counts: BTreeMap<ReleaseVerificationKey, ReleaseVerificationCounts>,
}

impl ReleaseVerificationStore {
    fn intern_sdk(&mut self, sdk: &ReleaseVerificationSdk) -> SdkSlot {
        let ReleaseVerificationSdk::Tracked(label) = sdk else {
            return SdkSlot::OTHER;
        };
        if let Some(position) = self
            .tracked_sdks
            .iter()
            .position(|existing| existing == label)
        {
            return SdkSlot((position + 1) as u8);
        }
        if self.tracked_sdks.len() >= MAX_RELEASE_VERIFICATION_SDKS {
            return SdkSlot::OTHER;
        }
        self.tracked_sdks.push(label.clone());
        SdkSlot(self.tracked_sdks.len() as u8)
    }

    fn record(&mut self, report: &ReleaseVerificationReport) {
        let sdk = self.intern_sdk(&report.sdk);
        let key = ReleaseVerificationKey {
            outcome: report.outcome,
            source: report.source,
            reason: report.reason,
            sdk,
            app: report.app,
            platform: report.platform,
        };
        let counts = self.counts.entry(key).or_default();
        counts.window += 1;
        counts.total += 1;
    }

    fn take_window_rows(&mut self) -> Vec<ReleaseVerificationAggregateRow> {
        let tracked_sdks = &self.tracked_sdks;
        let mut rows = Vec::new();
        for (&key, counts) in &mut self.counts {
            let window = std::mem::take(&mut counts.window);
            if window == 0 {
                continue;
            }
            let sdk = if key.sdk == SdkSlot::OTHER {
                "other".to_string()
            } else {
                tracked_sdks[usize::from(key.sdk.0) - 1].clone()
            };
            rows.push(ReleaseVerificationAggregateRow {
                outcome: key.outcome,
                source: key.source,
                reason: key.reason,
                sdk,
                app: key.app,
                platform: key.platform,
                window,
                total: counts.total,
            });
        }
        rows
    }

    #[cfg(test)]
    fn lookup_sdk(&self, sdk: &ReleaseVerificationSdk) -> Option<SdkSlot> {
        match sdk {
            ReleaseVerificationSdk::Other => Some(SdkSlot::OTHER),
            ReleaseVerificationSdk::Tracked(label) => self
                .tracked_sdks
                .iter()
                .position(|existing| existing == label)
                .map(|position| SdkSlot((position + 1) as u8)),
        }
    }

    #[cfg(test)]
    fn total(&self, report: &ReleaseVerificationReport) -> u64 {
        let Some(sdk) = self.lookup_sdk(&report.sdk) else {
            return 0;
        };
        let key = ReleaseVerificationKey {
            outcome: report.outcome,
            source: report.source,
            reason: report.reason,
            sdk,
            app: report.app,
            platform: report.platform,
        };
        self.counts.get(&key).map_or(0, |counts| counts.total)
    }
}

/// Bounded, sampling diagnostics for one gateway instance.
pub(crate) struct Diagnostics {
    volume: Volume,
    sampled: AtomicU64,
    window: Counters,
    total: Counters,
    suppressed: Counters,
    buckets: Mutex<HashMap<usize, Bucket>>,
    release_verification: Mutex<ReleaseVerificationStore>,
}

impl Diagnostics {
    pub(crate) fn from_env() -> Self {
        Self::with_volume(Volume::from_env())
    }

    #[cfg(test)]
    pub(crate) fn for_test() -> Self {
        Self::with_volume(Volume {
            sample_permille: 1000,
            exceptional_burst: 1000.0,
            exceptional_per_minute: 1000.0,
        })
    }

    fn with_volume(volume: Volume) -> Self {
        Self {
            volume,
            sampled: AtomicU64::new(0),
            window: Counters::new(),
            total: Counters::new(),
            suppressed: Counters::new(),
            buckets: Mutex::new(HashMap::new()),
            release_verification: Mutex::new(ReleaseVerificationStore::default()),
        }
    }

    /// Record one bounded stage outcome.
    ///
    /// Aggregate counts advance for every event. A per-request line is written
    /// only when the outcome survives its volume policy: exceptional outcomes
    /// pass a per-key token bucket, success outcomes are sampled. Suppressed
    /// events stay visible in the aggregate counts.
    pub(crate) fn record(
        &self,
        stage: Stage,
        request: RequestDiagnostics,
        outcome: Outcome,
        reason: Option<&'static str>,
        outer_status: Option<u16>,
    ) {
        let index = cell(stage, request.route, outcome);
        self.window.add(index);
        self.total.add(index);

        let emit = if outcome.is_exceptional() {
            self.allow_exceptional(index)
        } else {
            self.should_sample()
        };
        if !emit {
            self.suppressed.add(index);
            return;
        }

        emit_event(
            outcome.level(),
            stage,
            request,
            outcome,
            reason,
            outer_status,
        );
    }

    fn should_sample(&self) -> bool {
        if self.volume.sample_permille == 0 {
            return false;
        }
        let position = self.sampled.fetch_add(1, Ordering::Relaxed);
        position % 1000 < self.volume.sample_permille
    }

    fn allow_exceptional(&self, index: usize) -> bool {
        if self.volume.exceptional_burst < 1.0 {
            return false;
        }
        let refill_per_second = self.volume.exceptional_per_minute / 60.0;
        let mut buckets = self
            .buckets
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let now = Instant::now();
        let bucket = buckets.entry(index).or_insert(Bucket {
            tokens: self.volume.exceptional_burst,
            last: now,
        });
        let elapsed = now.duration_since(bucket.last).as_secs_f64();
        bucket.tokens =
            (bucket.tokens + elapsed * refill_per_second).min(self.volume.exceptional_burst);
        bucket.last = now;
        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Record one bounded release-verification report for aggregate emission.
    pub(crate) fn record_release_verification(&self, report: &ReleaseVerificationReport) {
        let mut store = self
            .release_verification
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.record(report);
    }

    /// Emit the bounded window of aggregate counts, one line per non-zero
    /// `(stage, route, outcome)` cell, followed by any non-zero
    /// release-verification aggregates. Cardinality is fixed by the allowlists
    /// and the 32-bucket SDK cap, so nothing is dropped.
    pub(crate) fn emit_aggregate(&self) {
        for stage in Stage::ALL {
            for route_index in 0..ROUTE_COUNT {
                let route = Route(route_index);
                for outcome in Outcome::ALL {
                    let index = cell(stage, route, outcome);
                    let window = self.window.take(index);
                    let suppressed = self.suppressed.take(index);
                    if window == 0 && suppressed == 0 {
                        continue;
                    }
                    tracing::info!(
                        target: TARGET,
                        kind = "aggregate",
                        stage = stage.as_str(),
                        route = route.name(),
                        outcome = outcome.as_str(),
                        window,
                        total = self.total.get(index),
                        suppressed,
                        "transport-v2 diagnostics aggregate"
                    );
                }
            }
        }
        self.emit_release_verification_aggregate();
    }

    fn emit_release_verification_aggregate(&self) {
        let rows = {
            let mut store = self
                .release_verification
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            store.take_window_rows()
        };
        for row in rows {
            tracing::info!(
                target: TARGET,
                kind = "release_verification_aggregate",
                outcome = row.outcome.as_str(),
                source = row.source.as_str(),
                reason = row.reason.as_str(),
                sdk = row.sdk.as_str(),
                app = row.app.as_str(),
                platform = row.platform.as_str(),
                window = row.window,
                total = row.total,
                "transport-v2 release verification aggregate"
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn release_verification_total(&self, report: &ReleaseVerificationReport) -> u64 {
        let store = self
            .release_verification
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        store.total(report)
    }

    #[cfg(test)]
    pub(crate) fn count(&self, stage: Stage, route: Route, outcome: Outcome) -> u64 {
        self.total.get(cell(stage, route, outcome))
    }

    #[cfg(test)]
    pub(crate) fn suppressed(&self, stage: Stage, route: Route, outcome: Outcome) -> u64 {
        self.suppressed.get(cell(stage, route, outcome))
    }
}

fn emit_event(
    level: tracing::Level,
    stage: Stage,
    request: RequestDiagnostics,
    outcome: Outcome,
    reason: Option<&'static str>,
    outer_status: Option<u16>,
) {
    if level == tracing::Level::WARN {
        tracing::warn!(
            target: TARGET,
            kind = "request",
            stage = stage.as_str(),
            route = request.route.name(),
            method = request.method,
            outcome = outcome.as_str(),
            reason = reason,
            inner_status = request.inner_status,
            outer_status = outer_status,
            "transport-v2 request diagnostic"
        );
    } else {
        tracing::info!(
            target: TARGET,
            kind = "request",
            stage = stage.as_str(),
            route = request.route.name(),
            method = request.method,
            outcome = outcome.as_str(),
            reason = reason,
            inner_status = request.inner_status,
            outer_status = outer_status,
            "transport-v2 request diagnostic"
        );
    }
}

/// Reports a logical request that never produced a response. The application
/// future is dropped when the outer connection closes while the handler is
/// still running (an edge timeout, a proxy reset, a client that went away), and
/// that request would otherwise leave only a sampled `dispatched` event.
///
/// `disconnected` here means the gateway stopped waiting; it does not say which
/// hop closed the connection. A handler panic unwinds through the same drop and
/// is reported as `failed` instead.
pub(crate) struct DispatchGuard {
    diagnostics: std::sync::Arc<Diagnostics>,
    request: RequestDiagnostics,
    account: AccountDiagnostic,
    completed: bool,
}

impl DispatchGuard {
    pub(crate) fn new(
        diagnostics: std::sync::Arc<Diagnostics>,
        request: RequestDiagnostics,
        extensions: &mut axum::http::Extensions,
    ) -> Self {
        Self {
            diagnostics,
            request,
            account: AccountDiagnostic::install(extensions),
            completed: false,
        }
    }

    /// Report the status selected by the application, before encryption.
    pub(crate) fn complete(mut self, status: u16, headers: &axum::http::HeaderMap) {
        self.completed = true;
        self.account.emit(
            self.request.with_inner_status(status),
            Stage::LogicalResponse,
            Outcome::from_inner_status(status),
            Some(headers),
        );
    }
}

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        if self.completed {
            return;
        }
        let (outcome, reason) = if std::thread::panicking() {
            (Outcome::Failed, "handler_panicked")
        } else {
            (Outcome::Disconnected, "request_future_dropped")
        };
        self.account
            .emit(self.request, Stage::InnerDispatch, outcome, None);
        self.diagnostics.record(
            Stage::InnerDispatch,
            self.request,
            outcome,
            Some(reason),
            None,
        );
    }
}

/// Emits a terminal stream outcome exactly once. If the response body stream is
/// dropped before its terminal record, the drop reports `disconnected`. That
/// means a downstream hop stopped reading (edge, proxy or client); it does not
/// by itself prove the end user disconnected.
pub(crate) struct TerminalGuard {
    diagnostics: std::sync::Arc<Diagnostics>,
    request: RequestDiagnostics,
    finished: bool,
}

impl TerminalGuard {
    pub(crate) fn new(
        diagnostics: std::sync::Arc<Diagnostics>,
        request: RequestDiagnostics,
    ) -> Self {
        Self {
            diagnostics,
            request,
            finished: false,
        }
    }

    pub(crate) fn finish(&mut self, outcome: Outcome, reason: Option<&'static str>) {
        self.diagnostics
            .record(Stage::StreamTerminal, self.request, outcome, reason, None);
        self.finished = true;
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.diagnostics.record(
                Stage::StreamTerminal,
                self.request,
                Outcome::Disconnected,
                Some("response_stream_dropped"),
                None,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use tracing::field::{Field, Visit};
    use tracing_subscriber::{layer::Context, prelude::*, Layer};

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<BTreeMap<String, String>>>>);

    impl<S: tracing::Subscriber> Layer<S> for Captured {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            if !matches!(
                event.metadata().target(),
                TARGET | crate::transport_v2::account::TARGET
            ) {
                return;
            }
            let mut visitor = Fields::default();
            event.record(&mut visitor);
            self.0
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(visitor.values);
        }
    }

    #[derive(Default)]
    struct Fields {
        values: BTreeMap<String, String>,
    }

    impl Visit for Fields {
        fn record_str(&mut self, field: &Field, value: &str) {
            self.values
                .insert(field.name().to_string(), value.to_string());
        }

        fn record_u64(&mut self, field: &Field, value: u64) {
            self.values
                .insert(field.name().to_string(), value.to_string());
        }

        fn record_i64(&mut self, field: &Field, value: i64) {
            self.values
                .insert(field.name().to_string(), value.to_string());
        }

        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.values
                .insert(field.name().to_string(), format!("{value:?}"));
        }
    }

    fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
        let captured = Captured::default();
        let subscriber = tracing_subscriber::registry().with(captured.clone());
        let guard = tracing::subscriber::set_default(subscriber);
        (captured, guard)
    }

    fn volume(sample_permille: u64, burst: f64, per_minute: f64) -> Volume {
        Volume {
            sample_permille,
            exceptional_burst: burst,
            exceptional_per_minute: per_minute,
        }
    }

    #[test]
    fn classification_drops_query_and_dynamic_segments() {
        let route = classify_target("/v1/conversations/secret-id/items/another?token=leak");
        assert_eq!(route.name(), "v1_conversations");
        let request = RequestDiagnostics::from_envelope("POST", "/protected/user/deadbeef");
        assert_eq!(request.route().name(), "protected");
        assert_eq!(request.method(), "POST");
    }

    #[test]
    fn unknown_targets_are_other_and_methods_are_bounded() {
        assert_eq!(classify_target("/nonsense/path").name(), "other");
        assert_eq!(classify_target("/v1/chat").name(), "other");
        assert_eq!(classify_method("TRACE"), "other");
        assert_eq!(classify_method("get"), "other");
        assert_eq!(Route::UNKNOWN.name(), "unknown");
    }

    #[test]
    fn malformed_and_unauthenticated_events_keep_unknown_route() {
        let (captured, _guard) = capture();
        let diagnostics = Diagnostics::with_volume(volume(1000, 20.0, 60.0));
        diagnostics.record(
            Stage::Admission,
            RequestDiagnostics::unknown(),
            Outcome::Rejected,
            Some("request_decryption_failed"),
            Some(400),
        );
        let events = captured.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["route"], "unknown");
        assert_eq!(events[0]["stage"], "admission");
        assert_eq!(events[0]["outer_status"], "400");
        assert!(!events[0].contains_key("inner_status"));
    }

    #[test]
    fn dynamic_segments_never_reach_event_fields() {
        let (captured, _guard) = capture();
        let diagnostics = Diagnostics::with_volume(volume(1000, 20.0, 60.0));
        let request =
            RequestDiagnostics::from_envelope("POST", "/v1/conversations/private-id?q=secret");
        diagnostics.record(
            Stage::InnerDispatch,
            request,
            Outcome::Dispatched,
            None,
            None,
        );
        let events = captured.0.lock().unwrap();
        let serialized = format!("{:?}", events[0]);
        assert!(!serialized.contains("private-id"));
        assert!(!serialized.contains("secret"));
        assert_eq!(events[0]["route"], "v1_conversations");
        assert_eq!(events[0]["method"], "POST");
    }

    #[test]
    fn logical_and_outer_failures_are_distinct() {
        let (captured, _guard) = capture();
        let diagnostics = Diagnostics::with_volume(volume(1000, 20.0, 60.0));
        let request = RequestDiagnostics::from_envelope("GET", "/v1/models").with_inner_status(502);
        diagnostics.record(
            Stage::LogicalResponse,
            request,
            Outcome::ServerError,
            None,
            None,
        );
        diagnostics.record(
            Stage::Admission,
            RequestDiagnostics::unknown(),
            Outcome::Rejected,
            Some("unavailable"),
            Some(503),
        );
        let events = captured.0.lock().unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[0]["stage"], "logical_response");
        assert_eq!(events[0]["inner_status"], "502");
        assert!(!events[0].contains_key("outer_status"));
        assert_eq!(events[1]["stage"], "admission");
        assert_eq!(events[1]["outer_status"], "503");
        assert!(!events[1].contains_key("inner_status"));
    }

    #[test]
    fn success_events_are_sampled_and_suppression_is_counted() {
        let (captured, _guard) = capture();
        let diagnostics = Diagnostics::with_volume(volume(0, 20.0, 60.0));
        let request = RequestDiagnostics::from_envelope("GET", "/v1/models");
        for _ in 0..5 {
            diagnostics.record(
                Stage::LogicalResponse,
                request,
                Outcome::Success,
                None,
                None,
            );
        }
        assert!(captured.0.lock().unwrap().is_empty());
        let route = classify_target("/v1/models");
        assert_eq!(
            diagnostics.suppressed(Stage::LogicalResponse, route, Outcome::Success),
            5
        );
        assert_eq!(
            diagnostics.count(Stage::LogicalResponse, route, Outcome::Success),
            5
        );
    }

    #[test]
    fn exceptional_events_pass_a_token_bucket_and_count_suppression() {
        let (captured, _guard) = capture();
        let diagnostics = Diagnostics::with_volume(volume(1000, 2.0, 0.0));
        let request = RequestDiagnostics::unknown();
        for _ in 0..5 {
            diagnostics.record(
                Stage::Admission,
                request,
                Outcome::Rejected,
                Some("bad_request"),
                Some(400),
            );
        }
        assert_eq!(captured.0.lock().unwrap().len(), 2);
        assert_eq!(
            diagnostics.suppressed(Stage::Admission, Route::UNKNOWN, Outcome::Rejected),
            3
        );
    }

    #[test]
    fn aggregate_emits_counts_and_keeps_totals() {
        let (captured, _guard) = capture();
        let diagnostics = Diagnostics::with_volume(volume(0, 20.0, 60.0));
        let request = RequestDiagnostics::from_envelope("GET", "/v1/models");
        diagnostics.record(
            Stage::LogicalResponse,
            request,
            Outcome::Success,
            None,
            None,
        );
        diagnostics.emit_aggregate();
        let events = captured.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["kind"], "aggregate");
        assert_eq!(events[0]["window"], "1");
        assert_eq!(events[0]["total"], "1");
        assert_eq!(events[0]["suppressed"], "1");
    }

    #[test]
    fn only_4xx_and_5xx_are_error_classes() {
        assert_eq!(Outcome::from_inner_status(200), Outcome::Success);
        assert_eq!(Outcome::from_inner_status(101), Outcome::Success);
        assert_eq!(Outcome::from_inner_status(307), Outcome::Success);
        assert_eq!(Outcome::from_inner_status(404), Outcome::ClientError);
        assert_eq!(Outcome::from_inner_status(502), Outcome::ServerError);
    }

    fn synthetic_user() -> crate::User {
        serde_json::from_value(serde_json::json!({
            "id": 1, "uuid": uuid::Uuid::new_v4(), "project_id": 1,
            "name": "private-marker", "email": "private-marker@example.test",
            "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
        }))
        .unwrap()
    }

    #[test]
    fn default_filters_include_account_events_in_every_app_mode() {
        use crate::{default_log_filter, transport_v2::account::AccountAuth, AppMode};

        let user = synthetic_user();
        let request = RequestDiagnostics::from_envelope("GET", "/v1/models");
        for mode in [
            AppMode::Local,
            AppMode::Dev,
            AppMode::Preview,
            AppMode::Prod,
            AppMode::Custom("test".into()),
        ] {
            let captured = Captured::default();
            let filter = tracing_subscriber::EnvFilter::new(default_log_filter(&mode));
            let subscriber = tracing_subscriber::registry()
                .with(filter)
                .with(captured.clone());
            tracing::subscriber::with_default(subscriber, || {
                let mut extensions = axum::http::Extensions::new();
                let guard =
                    DispatchGuard::new(Arc::new(Diagnostics::from_env()), request, &mut extensions);
                AccountDiagnostic::from_extensions(&extensions)
                    .authenticated(&user, AccountAuth::Jwt);
                guard.complete(200, &Default::default());
            });
            let events = captured.0.lock().unwrap();
            assert_eq!(events.len(), 1, "{mode}");
            assert_eq!(events[0]["user_uuid"], user.uuid.to_string(), "{mode}");
        }
    }

    #[test]
    fn account_event_requires_authentication_on_each_dispatch() {
        use crate::transport_v2::account::AccountAuth;
        let (captured, _guard) = capture();
        let diagnostics = Arc::new(Diagnostics::from_env());
        let request = RequestDiagnostics::from_envelope("POST", "/login");
        let mut extensions = axum::http::Extensions::new();
        let user = synthetic_user();
        let guard = DispatchGuard::new(Arc::clone(&diagnostics), request, &mut extensions);
        AccountDiagnostic::from_extensions(&extensions).authenticated(&user, AccountAuth::Password);
        guard.complete(200, &Default::default());

        // Even reusing the extensions must not carry a prior identity forward.
        for status in [401, 200] {
            DispatchGuard::new(Arc::clone(&diagnostics), request, &mut extensions)
                .complete(status, &Default::default());
        }
        let events = captured.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["kind"], "authenticated_operation");
        assert_eq!(events[0]["auth"], "password");
        assert_eq!(events[0]["user_uuid"], user.uuid.to_string());
    }

    #[test]
    fn account_events_are_per_operation_and_never_aggregate_dimensions() {
        use crate::transport_v2::account::AccountAuth;
        let (captured, _guard) = capture();
        let diagnostics = Arc::new(Diagnostics::with_volume(volume(0, 0.0, 0.0)));
        let request = RequestDiagnostics::from_envelope(
            "DELETE",
            "/protected/api-keys/private-marker?key=secret",
        );
        let alice = synthetic_user();
        let bob = synthetic_user();
        let start = |user: &crate::User| {
            let mut extensions = axum::http::Extensions::new();
            let guard = DispatchGuard::new(Arc::clone(&diagnostics), request, &mut extensions);
            AccountDiagnostic::from_extensions(&extensions).authenticated(user, AccountAuth::Jwt);
            guard
        };

        let first = start(&alice);
        let second = start(&bob);
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            crate::ERROR_CODE_HEADER,
            "rate_limit_exceeded".parse().unwrap(),
        );
        second.complete(429, &headers);
        headers.insert(crate::ERROR_CODE_HEADER, "private-marker".parse().unwrap());
        first.complete(200, &headers);
        headers.insert(
            crate::ERROR_CODE_HEADER,
            "usage_limit_reached".parse().unwrap(),
        );
        start(&alice).complete(403, &headers);
        drop(start(&alice));
        diagnostics.emit_aggregate();

        let events = captured.0.lock().unwrap();
        let accounts: Vec<_> = events
            .iter()
            .filter(|e| e["kind"] == "authenticated_operation")
            .collect();
        assert_eq!(accounts.len(), 4);
        assert_eq!(accounts[0]["user_uuid"], bob.uuid.to_string());
        assert_eq!(accounts[0]["inner_status"], "429");
        assert_eq!(accounts[0]["outcome"], "client_error");
        assert_eq!(accounts[1]["user_uuid"], alice.uuid.to_string());
        assert_eq!(accounts[1]["inner_status"], "200");
        assert_eq!(accounts[0]["reason"], "rate_limit_exceeded");
        assert!(!accounts[1].contains_key("reason"));
        assert_eq!(accounts[2]["reason"], "usage_limit_reached");
        assert_eq!(accounts[3]["stage"], "inner_dispatch");
        assert_eq!(accounts[3]["outcome"], "disconnected");
        assert!(!accounts[3].contains_key("inner_status"));
        for event in accounts {
            assert_eq!(event["route"], "api_keys");
            assert_eq!(event["method"], "DELETE");
            assert!(event.keys().all(|k| matches!(
                k.as_str(),
                "message"
                    | "kind"
                    | "stage"
                    | "route"
                    | "method"
                    | "outcome"
                    | "inner_status"
                    | "reason"
                    | "auth"
                    | "user_uuid"
            )));
        }
        assert!(events.iter().any(|e| e["kind"] == "aggregate"));
        assert!(events
            .iter()
            .all(|e| e["kind"] == "authenticated_operation" || !e.contains_key("user_uuid")));
        let fields = format!("{events:?}");
        assert!(!fields.contains("private-marker") && !fields.contains("secret"));
    }

    #[test]
    fn dispatch_guard_reports_a_dropped_request_but_not_a_completed_one() {
        let (captured, _guard) = capture();
        let diagnostics = Arc::new(Diagnostics::with_volume(volume(1000, 20.0, 60.0)));
        let request = RequestDiagnostics::from_envelope("POST", "/v1/responses");
        let mut extensions = axum::http::Extensions::new();
        DispatchGuard::new(Arc::clone(&diagnostics), request, &mut extensions)
            .complete(200, &Default::default());
        assert!(captured.0.lock().unwrap().is_empty());
        drop(DispatchGuard::new(diagnostics, request, &mut extensions));
        let events = captured.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["stage"], "inner_dispatch");
        assert_eq!(events[0]["route"], "v1_responses");
        assert_eq!(events[0]["outcome"], "disconnected");
        assert_eq!(events[0]["reason"], "request_future_dropped");
    }

    #[test]
    fn terminal_guard_reports_disconnect_only_once() {
        let (captured, _guard) = capture();
        let diagnostics = Arc::new(Diagnostics::with_volume(volume(1000, 20.0, 60.0)));
        let request = RequestDiagnostics::from_envelope("GET", "/v1/models").with_inner_status(200);
        {
            let mut guard = TerminalGuard::new(Arc::clone(&diagnostics), request);
            guard.finish(Outcome::Ended, None);
        }
        assert_eq!(captured.0.lock().unwrap().len(), 1);
        drop(TerminalGuard::new(diagnostics, request));
        assert_eq!(captured.0.lock().unwrap().len(), 2);
        assert_eq!(captured.0.lock().unwrap()[1]["outcome"], "disconnected");
    }

    #[test]
    fn release_verification_parser_accepts_canonical_pass_and_fallback_headers() {
        let pass = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios",
        );
        assert_eq!(
            pass,
            ReleaseVerificationReport {
                outcome: ReleaseVerificationOutcome::Pass,
                source: ReleaseVerificationSource::Embedded,
                reason: ReleaseVerificationReason::None,
                sdk: ReleaseVerificationSdk::Tracked("ts/4.4".to_string()),
                app: ReleaseVerificationApp::Chat,
                platform: ReleaseVerificationPlatform::Ios,
            }
        );

        let fallback = ReleaseVerificationReport::parse(
            "outcome=fallback; source=fetched; reason=bundle-fetch-failed; sdk=rust/5.1; app=work; platform=rust",
        );
        assert_eq!(
            fallback,
            ReleaseVerificationReport {
                outcome: ReleaseVerificationOutcome::Fallback,
                source: ReleaseVerificationSource::Fetched,
                reason: ReleaseVerificationReason::BundleFetchFailed,
                sdk: ReleaseVerificationSdk::Tracked("rust/5.1".to_string()),
                app: ReleaseVerificationApp::Work,
                platform: ReleaseVerificationPlatform::Rust,
            }
        );
    }

    #[test]
    fn release_verification_parser_round_trips_every_outcome_and_platform() {
        let outcomes = [
            ("pass", ReleaseVerificationOutcome::Pass),
            ("fallback", ReleaseVerificationOutcome::Fallback),
            ("other", ReleaseVerificationOutcome::Other),
        ];
        for (raw, expected) in outcomes {
            let header = format!(
                "outcome={raw}; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=desktop"
            );
            let report = ReleaseVerificationReport::parse(&header);
            assert_eq!(report.outcome, expected, "outcome {raw}");
            assert_eq!(report.outcome.as_str(), raw);
        }

        let platforms = [
            ("web-chromium", ReleaseVerificationPlatform::WebChromium),
            ("web-safari", ReleaseVerificationPlatform::WebSafari),
            ("web-firefox", ReleaseVerificationPlatform::WebFirefox),
            ("desktop", ReleaseVerificationPlatform::Desktop),
            ("ios", ReleaseVerificationPlatform::Ios),
            ("android", ReleaseVerificationPlatform::Android),
            ("rust", ReleaseVerificationPlatform::Rust),
            ("other", ReleaseVerificationPlatform::Other),
        ];
        for (raw, expected) in platforms {
            let header = format!(
                "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform={raw}"
            );
            let report = ReleaseVerificationReport::parse(&header);
            assert_eq!(report.platform, expected, "platform {raw}");
            assert_eq!(report.platform.as_str(), raw);
        }
    }

    #[test]
    fn release_verification_parser_maps_fail_outcome_to_other() {
        let report = ReleaseVerificationReport::parse(
            "outcome=fail; source=fetched; reason=bundle-fetch-failed; sdk=rust/5.1; app=work; platform=rust",
        );
        assert_eq!(
            report,
            ReleaseVerificationReport {
                outcome: ReleaseVerificationOutcome::Other,
                source: ReleaseVerificationSource::Fetched,
                reason: ReleaseVerificationReason::BundleFetchFailed,
                sdk: ReleaseVerificationSdk::Tracked("rust/5.1".to_string()),
                app: ReleaseVerificationApp::Work,
                platform: ReleaseVerificationPlatform::Rust,
            }
        );
    }

    #[test]
    fn release_verification_parser_collapses_missing_unknown_and_duplicate_platform() {
        let expected = ReleaseVerificationReport {
            outcome: ReleaseVerificationOutcome::Pass,
            source: ReleaseVerificationSource::Embedded,
            reason: ReleaseVerificationReason::None,
            sdk: ReleaseVerificationSdk::Tracked("ts/4.4".to_string()),
            app: ReleaseVerificationApp::Chat,
            platform: ReleaseVerificationPlatform::Other,
        };

        let missing = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat",
        );
        assert_eq!(missing, expected);

        let unknown = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=solaris",
        );
        assert_eq!(unknown, expected);

        let duplicate = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios; platform=desktop",
        );
        assert_eq!(duplicate, expected);
    }

    #[test]
    fn release_verification_parser_accepts_every_allowlisted_reason_source_and_app() {
        let reasons = [
            ("none", ReleaseVerificationReason::None),
            (
                "trust-refresh-failed",
                ReleaseVerificationReason::TrustRefreshFailed,
            ),
            (
                "bundle-fetch-failed",
                ReleaseVerificationReason::BundleFetchFailed,
            ),
            ("bundle-timeout", ReleaseVerificationReason::BundleTimeout),
            (
                "bundle-not-found",
                ReleaseVerificationReason::BundleNotFound,
            ),
            (
                "bundle-too-large",
                ReleaseVerificationReason::BundleTooLarge,
            ),
            (
                "observation-timeout",
                ReleaseVerificationReason::ObservationTimeout,
            ),
            (
                "json-syntax-error",
                ReleaseVerificationReason::JsonSyntaxError,
            ),
            (
                "tlog-index-mismatch",
                ReleaseVerificationReason::TlogIndexMismatch,
            ),
            (
                "tlog-unknown-log",
                ReleaseVerificationReason::TlogUnknownLog,
            ),
            (
                "timestamp-untrusted-authority",
                ReleaseVerificationReason::TimestampUntrustedAuthority,
            ),
            (
                "dsse-signature-invalid",
                ReleaseVerificationReason::DsseSignatureInvalid,
            ),
            (
                "checkpoint-origin-mismatch",
                ReleaseVerificationReason::CheckpointOriginMismatch,
            ),
            (
                "statement-malformed",
                ReleaseVerificationReason::StatementMalformed,
            ),
            (
                "statement-unsupported",
                ReleaseVerificationReason::StatementUnsupported,
            ),
            (
                "statement-environment-mismatch",
                ReleaseVerificationReason::StatementEnvironmentMismatch,
            ),
            (
                "statement-measurement-mismatch",
                ReleaseVerificationReason::StatementMeasurementMismatch,
            ),
            ("verifier-failed", ReleaseVerificationReason::VerifierFailed),
        ];
        for (raw, expected) in reasons {
            let header = format!(
                "outcome=fallback; source=cache; reason={raw}; sdk=ts/123.456; app=proxy; platform=desktop"
            );
            let report = ReleaseVerificationReport::parse(&header);
            assert_eq!(report.outcome, ReleaseVerificationOutcome::Fallback);
            assert_eq!(report.reason, expected, "reason {raw}");
            assert_eq!(report.reason.as_str(), raw);
            assert_eq!(report.source, ReleaseVerificationSource::Cache);
            assert_eq!(report.app, ReleaseVerificationApp::Proxy);
            assert_eq!(report.platform, ReleaseVerificationPlatform::Desktop);
            assert_eq!(
                report.sdk,
                ReleaseVerificationSdk::Tracked("ts/123.456".to_string())
            );
        }

        let none_source = ReleaseVerificationReport::parse(
            "outcome=fallback; source=none; reason=observation-timeout; sdk=rust/0.1; app=other; platform=rust",
        );
        assert_eq!(none_source.outcome, ReleaseVerificationOutcome::Fallback);
        assert_eq!(none_source.source, ReleaseVerificationSource::None);
        assert_eq!(none_source.app, ReleaseVerificationApp::Other);
        assert_eq!(none_source.platform, ReleaseVerificationPlatform::Rust);
    }

    #[test]
    fn release_verification_parser_collapses_unknown_malformed_oversized_and_injection_inputs() {
        let unknown_values = ReleaseVerificationReport::parse(
            "outcome=maybe; source=disk; reason=custom-error; sdk=go/1.0; app=cli; platform=solaris",
        );
        assert_eq!(unknown_values, ReleaseVerificationReport::other());

        let unknown_keys_only = ReleaseVerificationReport::parse("foo=bar; baz=qux");
        assert_eq!(unknown_keys_only, ReleaseVerificationReport::other());

        let unknown_key_ignored = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios; refresh=ok",
        );
        assert_eq!(
            unknown_key_ignored.outcome,
            ReleaseVerificationOutcome::Pass
        );
        assert_eq!(unknown_key_ignored.app, ReleaseVerificationApp::Chat);
        assert_eq!(
            unknown_key_ignored.platform,
            ReleaseVerificationPlatform::Ios
        );

        let duplicate_field = ReleaseVerificationReport::parse(
            "outcome=pass; outcome=fallback; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=desktop",
        );
        assert_eq!(duplicate_field.outcome, ReleaseVerificationOutcome::Other);
        assert_eq!(duplicate_field.source, ReleaseVerificationSource::Embedded);
        assert_eq!(
            duplicate_field.platform,
            ReleaseVerificationPlatform::Desktop
        );

        let oversized = format!(
            "outcome=pass; source=embedded; reason={}; sdk=ts/4.4; app=chat; platform=desktop",
            "a".repeat(MAX_RELEASE_VERIFICATION_HEADER_BYTES)
        );
        assert_eq!(
            ReleaseVerificationReport::parse(&oversized),
            ReleaseVerificationReport::other()
        );

        for hostile in [
            "",
            "garbage-without-equals",
            "outcome=pass; garbage",
            "outcome=pass\nkind=aggregate",
            "outcome=pass; source=embedded\r\napp=chat",
            "outcome=pass\0; source=embedded",
            "outcome=pass\t; source=embedded",
        ] {
            assert_eq!(
                ReleaseVerificationReport::parse(hostile),
                ReleaseVerificationReport::other(),
                "hostile input: {hostile:?}"
            );
        }

        for invalid_sdk in [
            "ts/1234.1",
            "ts/1.1234",
            "ts/1.2.3",
            "ts/.1",
            "ts/1.",
            "TS/4.4",
            "rust/4.4/extra",
            "other",
            "ts/4.4 injected=1",
        ] {
            let header = format!(
                "outcome=pass; source=embedded; reason=none; sdk={invalid_sdk}; app=chat; platform=desktop"
            );
            assert_eq!(
                ReleaseVerificationReport::parse(&header).sdk,
                ReleaseVerificationSdk::Other,
                "invalid sdk: {invalid_sdk:?}"
            );
        }
    }

    #[test]
    fn release_verification_aggregate_emits_counts_resets_window_and_caps_sdk_buckets() {
        let (captured, _guard) = capture();
        let diagnostics = Diagnostics::with_volume(volume(0, 20.0, 60.0));

        // Fill all 32 distinct SDK slots.
        for minor in 0..MAX_RELEASE_VERIFICATION_SDKS {
            let header = format!(
                "outcome=pass; source=embedded; reason=none; sdk=ts/1.{minor}; app=chat; platform=desktop"
            );
            diagnostics.record_release_verification(&ReleaseVerificationReport::parse(&header));
        }

        // Repeat an already-tracked SDK and add two overflow SDKs beyond 32.
        let tracked_again = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=ts/1.0; app=chat; platform=desktop",
        );
        diagnostics.record_release_verification(&tracked_again);

        let overflow_one = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=rust/9.1; app=chat; platform=desktop",
        );
        let overflow_two = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=rust/9.2; app=chat; platform=desktop",
        );
        diagnostics.record_release_verification(&overflow_one);
        diagnostics.record_release_verification(&overflow_two);

        assert_eq!(diagnostics.release_verification_total(&tracked_again), 2);
        assert_eq!(diagnostics.release_verification_total(&overflow_one), 0);
        assert_eq!(
            diagnostics.release_verification_total(&ReleaseVerificationReport {
                outcome: ReleaseVerificationOutcome::Pass,
                source: ReleaseVerificationSource::Embedded,
                reason: ReleaseVerificationReason::None,
                sdk: ReleaseVerificationSdk::Other,
                app: ReleaseVerificationApp::Chat,
                platform: ReleaseVerificationPlatform::Desktop,
            }),
            2
        );

        diagnostics.emit_aggregate();
        {
            let events = captured.0.lock().unwrap();
            // 32 tracked SDK buckets + 1 overflow ("other") bucket.
            assert_eq!(events.len(), MAX_RELEASE_VERIFICATION_SDKS + 1);
            let first = events
                .iter()
                .find(|event| event.get("sdk").map(String::as_str) == Some("ts/1.0"))
                .unwrap();
            assert_eq!(first["kind"], "release_verification_aggregate");
            assert_eq!(first["outcome"], "pass");
            assert_eq!(first["source"], "embedded");
            assert_eq!(first["reason"], "none");
            assert_eq!(first["app"], "chat");
            assert_eq!(first["platform"], "desktop");
            assert_eq!(first["window"], "2");
            assert_eq!(first["total"], "2");

            let overflow = events
                .iter()
                .find(|event| event.get("sdk").map(String::as_str) == Some("other"))
                .unwrap();
            assert_eq!(overflow["kind"], "release_verification_aggregate");
            assert_eq!(overflow["platform"], "desktop");
            assert_eq!(overflow["window"], "2");
            assert_eq!(overflow["total"], "2");

            // Overflow labels must never appear in emitted fields.
            let serialized = format!("{events:?}");
            assert!(!serialized.contains("rust/9.1"));
            assert!(!serialized.contains("rust/9.2"));
        }

        // Next empty window emits nothing; a follow-up report keeps total monotonic.
        captured.0.lock().unwrap().clear();
        diagnostics.emit_aggregate();
        assert!(captured.0.lock().unwrap().is_empty());

        diagnostics.record_release_verification(&tracked_again);
        diagnostics.emit_aggregate();
        let events = captured.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["sdk"], "ts/1.0");
        assert_eq!(events[0]["platform"], "desktop");
        assert_eq!(events[0]["window"], "1");
        assert_eq!(events[0]["total"], "3");
    }

    #[test]
    fn release_verification_aggregate_splits_counts_by_platform() {
        let (captured, _guard) = capture();
        let diagnostics = Diagnostics::with_volume(volume(0, 20.0, 60.0));

        let ios = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=ios",
        );
        let android = ReleaseVerificationReport::parse(
            "outcome=pass; source=embedded; reason=none; sdk=ts/4.4; app=chat; platform=android",
        );
        diagnostics.record_release_verification(&ios);
        diagnostics.record_release_verification(&android);
        diagnostics.emit_aggregate();

        let events = captured.0.lock().unwrap();
        assert_eq!(events.len(), 2);
        let mut platforms: Vec<&str> = events
            .iter()
            .map(|event| event["platform"].as_str())
            .collect();
        platforms.sort_unstable();
        assert_eq!(platforms, ["android", "ios"]);
        assert!(events.iter().all(|event| event["window"] == "1"));
    }

    #[test]
    fn release_verification_aggregate_formats_with_main_fmt_layer() {
        #[derive(Clone, Default)]
        struct Buffer(Arc<Mutex<Vec<u8>>>);

        impl std::io::Write for Buffer {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(bytes);
                Ok(bytes.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let buffer = Buffer::default();
        let writer = buffer.clone();
        // Match main.rs's tracing_subscriber setup (default EnvFilter + uncolored fmt layer).
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::EnvFilter::new("info,opensecret=debug"))
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || writer.clone()),
            );
        let _guard = tracing::subscriber::set_default(subscriber);

        let diagnostics = Diagnostics::with_volume(volume(0, 20.0, 60.0));
        let report = ReleaseVerificationReport::parse(
            "outcome=fallback; source=fetched; reason=bundle-fetch-failed; sdk=ts/4.4; app=chat; platform=web-safari",
        );
        diagnostics.record_release_verification(&report);
        diagnostics.emit_aggregate();

        let rendered = String::from_utf8(buffer.0.lock().unwrap().clone()).unwrap();
        assert!(
            rendered.contains("opensecret.transport_v2.diagnostics"),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                r#"kind="release_verification_aggregate" outcome="fallback" source="fetched" reason="bundle-fetch-failed" sdk="ts/4.4" app="chat" platform="web-safari" window=1 total=1"#
            ),
            "{rendered}"
        );
    }
}
