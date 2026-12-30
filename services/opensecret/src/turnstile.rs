//! Cloudflare Turnstile siteverify client and signup verification policy.

use crate::client_app::ClientApp;
use crate::db::{DBConnection, DBError};
use crate::http_client::{client_builder, read_body_limited};
use crate::models::signup_checks::{NewSignupCheck, SignupCheckError};
use crate::ApiError;
use serde::{Deserialize, Deserializer, Serialize};
use std::{fmt, str::FromStr, sync::Arc, time::Duration};
use tokio::sync::Semaphore;
use uuid::Uuid;
use zeroize::Zeroizing;

pub(crate) const DEFAULT_SITEVERIFY_URL: &str =
    "https://challenges.cloudflare.com/turnstile/v0/siteverify";
pub(crate) const ACTION_REGISTER: &str = "register";
pub(crate) const ACTION_OAUTH_CALLBACK: &str = "oauth_callback";
pub(crate) const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const DEFAULT_MAX_CONCURRENT_REQUESTS: usize = 16;
pub(crate) const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(2);
pub(crate) const MAX_RESPONSE_BYTES: usize = 16 * 1024;
pub(crate) const MAX_TOKEN_CHARS: usize = 2048;

const TOKEN_FAILURE_CODES: &[&str] = &[
    "invalid-input-response",
    "missing-input-response",
    "timeout-or-duplicate",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct InvalidTurnstileMode;

impl fmt::Display for InvalidTurnstileMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unrecognized Turnstile mode")
    }
}

impl std::error::Error for InvalidTurnstileMode {}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum TurnstileMode {
    #[default]
    Off,
    Watch,
    Block,
}

impl TurnstileMode {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Watch => "watch",
            Self::Block => "block",
        }
    }
}

impl fmt::Display for TurnstileMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TurnstileMode {
    type Err = InvalidTurnstileMode;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" => Ok(Self::Off),
            "watch" => Ok(Self::Watch),
            "block" => Ok(Self::Block),
            _ => Err(InvalidTurnstileMode),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnstileOutcome {
    Passed,
    Failed,
    Missing,
    Unavailable,
    Exempt,
}

impl TurnstileOutcome {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::Missing => "missing",
            Self::Unavailable => "unavailable",
            Self::Exempt => "exempt",
        }
    }
}

impl fmt::Display for TurnstileOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnstileVerification {
    pub(crate) outcome: TurnstileOutcome,
    pub(crate) hostname: Option<String>,
    pub(crate) error_codes: Vec<&'static str>,
}

/// Self-reported client widget status, normalized once into a closed set
/// before logging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClientStatus {
    Ok,
    NotConfigured,
    NativeWebview,
    ScriptError,
    WidgetError,
    Unsupported,
    Timeout,
    Other,
}

impl ClientStatus {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::NotConfigured => "not_configured",
            Self::NativeWebview => "native_webview",
            Self::ScriptError => "script_error",
            Self::WidgetError => "widget_error",
            Self::Unsupported => "unsupported",
            Self::Timeout => "timeout",
            Self::Other => "other",
        }
    }

    /// Normalizes a client-reported widget status once before logging.
    /// Recognized values keep their variant, unknown non-empty values map to
    /// `Other`, and absent or empty values map to `None`.
    pub(crate) fn normalize(raw: Option<&str>) -> Option<Self> {
        let value = raw?;
        if value.is_empty() {
            return None;
        }
        Some(match value {
            "ok" => Self::Ok,
            "not_configured" => Self::NotConfigured,
            "native_webview" => Self::NativeWebview,
            "script_error" => Self::ScriptError,
            "widget_error" => Self::WidgetError,
            "unsupported" => Self::Unsupported,
            "timeout" => Self::Timeout,
            _ => Self::Other,
        })
    }
}

/// Safe, normalized request context logged alongside a verification check.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct TurnstileCheckContext {
    pub(crate) client_status: Option<ClientStatus>,
    pub(crate) client_app: Option<ClientApp>,
}

impl TurnstileCheckContext {
    pub(crate) fn new(raw_client_status: Option<&str>, client_app: Option<ClientApp>) -> Self {
        Self {
            client_status: ClientStatus::normalize(raw_client_status),
            client_app,
        }
    }
}

impl TurnstileVerification {
    fn without_response(outcome: TurnstileOutcome) -> Self {
        Self {
            outcome,
            hostname: None,
            error_codes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TurnstilePolicy {
    pub(crate) allowed_hostnames: Vec<String>,
    pub(crate) allow_missing_action: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct TurnstileClientOptions {
    pub(crate) siteverify_url: String,
    pub(crate) connect_timeout: Duration,
    pub(crate) request_timeout: Duration,
    pub(crate) max_concurrent_requests: usize,
    pub(crate) acquire_timeout: Duration,
}

impl Default for TurnstileClientOptions {
    fn default() -> Self {
        Self {
            siteverify_url: DEFAULT_SITEVERIFY_URL.to_owned(),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            max_concurrent_requests: DEFAULT_MAX_CONCURRENT_REQUESTS,
            acquire_timeout: DEFAULT_ACQUIRE_TIMEOUT,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct TurnstileSettingNames {
    pub(crate) mode: &'static str,
    pub(crate) secret: &'static str,
}

pub(crate) const ENCLAVE_SETTINGS: TurnstileSettingNames = TurnstileSettingNames {
    mode: "turnstile_mode",
    secret: "turnstile_secret_key",
};

pub(crate) const LOCAL_ENV_SETTINGS: TurnstileSettingNames = TurnstileSettingNames {
    mode: "TURNSTILE_MODE",
    secret: "TURNSTILE_SECRET_KEY",
};

pub(crate) struct TurnstileVerifier {
    client: reqwest::Client,
    secret: Zeroizing<String>,
    siteverify_url: String,
    allowed_hostnames: Vec<String>,
    allow_missing_action: bool,
    semaphore: Arc<Semaphore>,
    acquire_timeout: Duration,
}

impl fmt::Debug for TurnstileVerifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TurnstileVerifier")
            .field("siteverify_url", &self.siteverify_url)
            .field("allowed_hostnames", &self.allowed_hostnames)
            .field("allow_missing_action", &self.allow_missing_action)
            .field("secret", &"[redacted]")
            .field("acquire_timeout", &self.acquire_timeout)
            .finish_non_exhaustive()
    }
}

#[derive(Serialize)]
struct SiteverifyRequest<'a> {
    secret: &'a str,
    response: &'a str,
}

#[derive(Deserialize)]
struct SiteverifyResponse {
    success: bool,
    #[serde(default)]
    hostname: Option<String>,
    #[serde(default)]
    action: Option<String>,
    #[serde(
        default,
        rename = "error-codes",
        deserialize_with = "deserialize_null_default"
    )]
    error_codes: Vec<String>,
}

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

fn documented_error_code(code: &str) -> Option<&'static str> {
    match code {
        "missing-input-secret" => Some("missing-input-secret"),
        "invalid-input-secret" => Some("invalid-input-secret"),
        "missing-input-response" => Some("missing-input-response"),
        "invalid-input-response" => Some("invalid-input-response"),
        "bad-request" => Some("bad-request"),
        "timeout-or-duplicate" => Some("timeout-or-duplicate"),
        "internal-error" => Some("internal-error"),
        _ => None,
    }
}

/// A 4xx siteverify answer's body. Only the error codes matter on that
/// path — the outcome is `unavailable` whatever the body says — so unlike a
/// 2xx answer's [`SiteverifyResponse`] it does not require `success`.
#[derive(Deserialize)]
struct SiteverifyErrorBody {
    #[serde(
        default,
        rename = "error-codes",
        deserialize_with = "deserialize_null_default"
    )]
    error_codes: Vec<String>,
}

/// Reads a 4xx answer's body and keeps its documented error codes, so an
/// operator with the wrong secret key sees `invalid-input-secret` in the log
/// instead of a line that looks like a Cloudflare outage. A body that cannot
/// be read or parsed yields no codes; the body itself is never logged.
async fn read_client_error_codes(response: reqwest::Response) -> Vec<&'static str> {
    let body = match read_body_limited(response, MAX_RESPONSE_BYTES).await {
        Ok(body) => body,
        Err(_) => return Vec::new(),
    };
    let parsed: SiteverifyErrorBody = match serde_json::from_slice(&body) {
        Ok(parsed) => parsed,
        Err(_) => return Vec::new(),
    };
    parsed
        .error_codes
        .iter()
        .filter_map(|code| documented_error_code(code))
        .collect()
}

impl TurnstileVerifier {
    pub(crate) fn new(
        secret: Zeroizing<String>,
        policy: TurnstilePolicy,
        options: TurnstileClientOptions,
    ) -> Result<Self, reqwest::Error> {
        let client = client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(options.connect_timeout)
            .timeout(options.request_timeout)
            .build()?;

        Ok(Self {
            client,
            secret,
            siteverify_url: options.siteverify_url,
            allowed_hostnames: policy.allowed_hostnames,
            allow_missing_action: policy.allow_missing_action,
            semaphore: Arc::new(Semaphore::new(options.max_concurrent_requests)),
            acquire_timeout: options.acquire_timeout,
        })
    }

    pub(crate) async fn verify(
        &self,
        token: Option<&str>,
        expected_action: &str,
    ) -> TurnstileVerification {
        let Some(token) = token else {
            return TurnstileVerification::without_response(TurnstileOutcome::Missing);
        };
        if token.is_empty() {
            return TurnstileVerification::without_response(TurnstileOutcome::Missing);
        }
        if token.chars().count() > MAX_TOKEN_CHARS {
            return TurnstileVerification::without_response(TurnstileOutcome::Failed);
        }

        let _permit =
            match tokio::time::timeout(self.acquire_timeout, self.semaphore.acquire()).await {
                Ok(Ok(permit)) => permit,
                Ok(Err(_)) | Err(_) => {
                    return TurnstileVerification::without_response(TurnstileOutcome::Unavailable);
                }
            };

        let request_body = SiteverifyRequest {
            secret: self.secret.as_str(),
            response: token,
        };
        let response = match self
            .client
            .post(&self.siteverify_url)
            .json(&request_body)
            .send()
            .await
        {
            Ok(response) => response,
            Err(_) => {
                return TurnstileVerification::without_response(TurnstileOutcome::Unavailable);
            }
        };

        if !response.status().is_success() {
            // Cloudflare answers a bad secret key with a 4xx and the reason
            // in the body's `error-codes`. Keeping those codes makes a
            // misconfiguration distinguishable from an outage in the log;
            // the outcome is `unavailable` either way, and every other
            // non-2xx status keeps today's no-codes path.
            let error_codes = if response.status().is_client_error() {
                read_client_error_codes(response).await
            } else {
                Vec::new()
            };
            return TurnstileVerification {
                outcome: TurnstileOutcome::Unavailable,
                hostname: None,
                error_codes,
            };
        }

        let body = match read_body_limited(response, MAX_RESPONSE_BYTES).await {
            Ok(body) => body,
            Err(_) => {
                return TurnstileVerification::without_response(TurnstileOutcome::Unavailable);
            }
        };

        let parsed: SiteverifyResponse = match serde_json::from_slice(&body) {
            Ok(parsed) => parsed,
            Err(_) => {
                return TurnstileVerification::without_response(TurnstileOutcome::Unavailable);
            }
        };

        self.classify_response(parsed, expected_action)
    }

    fn classify_response(
        &self,
        parsed: SiteverifyResponse,
        expected_action: &str,
    ) -> TurnstileVerification {
        let reported_hostname = parsed.hostname.filter(|hostname| !hostname.is_empty());
        let error_codes: Vec<&'static str> = parsed
            .error_codes
            .iter()
            .filter_map(|code| documented_error_code(code))
            .collect();

        let outcome = if parsed.success {
            let hostname_allowed = reported_hostname.as_deref().is_some_and(|reported| {
                self.allowed_hostnames
                    .iter()
                    .any(|allowed| allowed.eq_ignore_ascii_case(reported))
            });
            let reported_action = parsed.action.as_deref().filter(|action| !action.is_empty());
            let action_allowed = match reported_action {
                Some(action) => action == expected_action,
                None => self.allow_missing_action,
            };

            if hostname_allowed && action_allowed {
                TurnstileOutcome::Passed
            } else {
                TurnstileOutcome::Failed
            }
        } else {
            let has_codes = !parsed.error_codes.is_empty();
            let all_token_failures = parsed
                .error_codes
                .iter()
                .all(|code| TOKEN_FAILURE_CODES.contains(&code.as_str()));

            if has_codes && all_token_failures {
                TurnstileOutcome::Failed
            } else {
                TurnstileOutcome::Unavailable
            }
        };

        TurnstileVerification {
            outcome,
            hostname: reported_hostname,
            error_codes,
        }
    }
}

pub(crate) fn enforce_outcome(
    mode: TurnstileMode,
    outcome: TurnstileOutcome,
) -> Result<(), ApiError> {
    match mode {
        TurnstileMode::Off | TurnstileMode::Watch => Ok(()),
        TurnstileMode::Block => match outcome {
            TurnstileOutcome::Passed | TurnstileOutcome::Exempt => Ok(()),
            TurnstileOutcome::Failed | TurnstileOutcome::Missing => {
                Err(ApiError::SignupVerificationFailed)
            }
            TurnstileOutcome::Unavailable => Err(ApiError::SignupVerificationUnavailable),
        },
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct TurnstileCheck {
    mode: TurnstileMode,
    verifier: Option<Arc<TurnstileVerifier>>,
}

impl TurnstileCheck {
    pub(crate) fn off() -> Self {
        Self {
            mode: TurnstileMode::Off,
            verifier: None,
        }
    }

    pub(crate) fn mode(&self) -> TurnstileMode {
        self.mode
    }

    pub(crate) fn from_loaded_settings(
        raw_mode: Result<Option<String>, ()>,
        raw_secret: Result<Option<Zeroizing<String>>, ()>,
        settings: TurnstileSettingNames,
        policy: TurnstilePolicy,
        options: TurnstileClientOptions,
    ) -> Self {
        let check = Self::resolve_settings(raw_mode, raw_secret, settings, policy, options);
        tracing::info!(
            mode = %check.mode(),
            "Turnstile signup verification mode resolved"
        );
        check
    }

    pub(crate) fn from_settings(
        raw_mode: Option<String>,
        raw_secret: Option<String>,
        settings: TurnstileSettingNames,
        policy: TurnstilePolicy,
        options: TurnstileClientOptions,
    ) -> Self {
        Self::from_loaded_settings(
            Ok(raw_mode),
            Ok(raw_secret.map(Zeroizing::new)),
            settings,
            policy,
            options,
        )
    }

    fn resolve_settings(
        raw_mode: Result<Option<String>, ()>,
        raw_secret: Result<Option<Zeroizing<String>>, ()>,
        settings: TurnstileSettingNames,
        policy: TurnstilePolicy,
        options: TurnstileClientOptions,
    ) -> Self {
        let raw_mode = match raw_mode {
            Ok(Some(value)) => value,
            Ok(None) => return Self::off(),
            Err(()) => {
                tracing::error!(
                    setting = settings.mode,
                    "Failed to load Turnstile mode setting; disabling signup verification"
                );
                return Self::off();
            }
        };

        let trimmed_mode = raw_mode.trim();
        if trimmed_mode.is_empty() {
            return Self::off();
        }

        let mode = match trimmed_mode.parse::<TurnstileMode>() {
            Ok(TurnstileMode::Off) => return Self::off(),
            Ok(mode) => mode,
            Err(_) => {
                tracing::error!(
                    setting = settings.mode,
                    "Unrecognized Turnstile mode setting; disabling signup verification"
                );
                return Self::off();
            }
        };

        let raw_secret = match raw_secret {
            Ok(Some(value)) => value,
            Ok(None) => {
                tracing::error!(
                    setting = settings.secret,
                    mode = %mode,
                    "Turnstile secret setting is missing; disabling signup verification"
                );
                return Self::off();
            }
            Err(()) => {
                tracing::error!(
                    setting = settings.secret,
                    mode = %mode,
                    "Failed to load Turnstile secret setting; disabling signup verification"
                );
                return Self::off();
            }
        };

        let trimmed_secret = Zeroizing::new(raw_secret.trim().to_owned());
        if trimmed_secret.is_empty() || !trimmed_secret.bytes().all(|b| b.is_ascii_graphic()) {
            tracing::error!(
                setting = settings.secret,
                mode = %mode,
                "Turnstile secret setting is missing or invalid; disabling signup verification"
            );
            return Self::off();
        }

        match TurnstileVerifier::new(trimmed_secret, policy, options) {
            Ok(verifier) => Self {
                mode,
                verifier: Some(Arc::new(verifier)),
            },
            Err(_) => {
                tracing::error!(
                    "Failed to build Turnstile HTTP client; disabling signup verification"
                );
                Self::off()
            }
        }
    }

    pub(crate) async fn verify_and_enforce(
        &self,
        route: &str,
        token: Option<&str>,
        expected_action: &str,
        context: TurnstileCheckContext,
    ) -> Result<Option<TurnstileOutcome>, ApiError> {
        if self.mode == TurnstileMode::Off {
            return Ok(None);
        }
        let Some(verifier) = &self.verifier else {
            return Ok(None);
        };

        let verification = verifier.verify(token, expected_action).await;
        log_check(route, self.mode, &verification, context, None);
        enforce_outcome(self.mode, verification.outcome)?;
        Ok(Some(verification.outcome))
    }

    /// Records a signup on a route that is exempt from the check, such as
    /// native Apple sign-in, without calling Cloudflare.
    pub(crate) fn record_exempt(
        &self,
        route: &str,
        client_app: Option<ClientApp>,
        apple_real_user_status: Option<i32>,
    ) -> Option<TurnstileOutcome> {
        if self.mode == TurnstileMode::Off {
            return None;
        }
        let verification = TurnstileVerification::without_response(TurnstileOutcome::Exempt);
        let context = TurnstileCheckContext::new(None, client_app);
        log_check(
            route,
            self.mode,
            &verification,
            context,
            apple_real_user_status,
        );
        Some(TurnstileOutcome::Exempt)
    }
}

/// Saves the verification outcome for a newly created account. Failures are
/// logged without account identifiers so a missing migration or transient
/// database error never blocks signup.
pub(crate) fn save_signup_check_best_effort(
    db: &dyn DBConnection,
    user_id: Uuid,
    outcome: Option<TurnstileOutcome>,
) {
    let Some(outcome) = outcome else {
        return;
    };
    let row = NewSignupCheck::new(user_id, outcome.as_str());
    if let Err(err) = db.create_signup_check(row) {
        tracing::error!(
            outcome = %outcome,
            reason = signup_check_insert_error_reason(&err),
            "Failed to save signup verification outcome"
        );
    }
}

fn signup_check_insert_error_reason(err: &DBError) -> &'static str {
    match err {
        DBError::ConnectionError => "connection_error",
        DBError::SignupCheckError(SignupCheckError::DatabaseError(
            diesel::result::Error::DatabaseError(kind, _),
        )) => match kind {
            diesel::result::DatabaseErrorKind::UniqueViolation => "unique_violation",
            diesel::result::DatabaseErrorKind::ForeignKeyViolation => "foreign_key_violation",
            diesel::result::DatabaseErrorKind::CheckViolation => "check_violation",
            diesel::result::DatabaseErrorKind::NotNullViolation => "not_null_violation",
            _ => "database_error",
        },
        _ => "database_error",
    }
}

/// The one log line per check. It carries no token, email or account
/// identifier, because it is the only record of a signup refused in `block`
/// and has to be safe to keep.
fn log_check(
    route: &str,
    mode: TurnstileMode,
    verification: &TurnstileVerification,
    context: TurnstileCheckContext,
    apple_real_user_status: Option<i32>,
) {
    let error_codes = verification.error_codes.join(",");
    let hostname = verification.hostname.as_deref();
    let client_status = context.client_status.map(ClientStatus::as_str);
    let client_app = context.client_app.map(ClientApp::as_str);
    // Only `unavailable` usually means OpenSecret could not reach Cloudflare,
    // so it is the one outcome logged at WARN.
    if verification.outcome == TurnstileOutcome::Unavailable {
        tracing::warn!(
            route,
            mode = %mode,
            outcome = %verification.outcome,
            hostname,
            error_codes = %error_codes,
            client_status,
            client_app,
            apple_real_user_status,
            "Turnstile signup verification check completed"
        );
    } else {
        tracing::info!(
            route,
            mode = %mode,
            outcome = %verification.outcome,
            hostname,
            error_codes = %error_codes,
            client_status,
            client_app,
            apple_real_user_status,
            "Turnstile signup verification check completed"
        );
    }
}

/// Local stand-ins for Cloudflare's siteverify endpoint, shared by the route
/// tests that run the check end to end.
#[cfg(test)]
pub(crate) mod test_support {
    use super::{TurnstileCheck, TurnstileClientOptions, TurnstilePolicy, LOCAL_ENV_SETTINGS};
    use axum::{extract::State, routing::post, Json, Router};
    use serde_json::Value;
    use std::sync::{Arc, Mutex};
    use tokio::{net::TcpListener, sync::Notify, task::JoinHandle};

    /// Holds a siteverify request open until the test releases it, so a test
    /// can act while a signup is waiting on Cloudflare.
    #[derive(Default)]
    pub(crate) struct SiteverifyGate {
        arrived: Notify,
        release: Notify,
    }

    impl SiteverifyGate {
        pub(crate) async fn wait_for_request(&self) {
            self.arrived.notified().await;
        }

        pub(crate) fn release(&self) {
            self.release.notify_one();
        }
    }

    #[derive(Clone)]
    struct StubState {
        answer: Value,
        tokens: Arc<Mutex<Vec<String>>>,
        gate: Option<Arc<SiteverifyGate>>,
    }

    /// Answers every request with one JSON body and records each token sent.
    pub(crate) struct SiteverifyStub {
        pub(crate) url: String,
        tokens: Arc<Mutex<Vec<String>>>,
        server: JoinHandle<()>,
    }

    impl SiteverifyStub {
        pub(crate) async fn answering(answer: Value) -> Self {
            Self::spawn(answer, None).await
        }

        pub(crate) async fn gated(answer: Value) -> (Self, Arc<SiteverifyGate>) {
            let gate = Arc::new(SiteverifyGate::default());
            (Self::spawn(answer, Some(gate.clone())).await, gate)
        }

        async fn spawn(answer: Value, gate: Option<Arc<SiteverifyGate>>) -> Self {
            let tokens = Arc::new(Mutex::new(Vec::new()));
            let state = StubState {
                answer,
                tokens: tokens.clone(),
                gate,
            };
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let app = Router::new()
                .route("/turnstile/v0/siteverify", post(answer_siteverify))
                .with_state(state);
            let server = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            Self {
                url: format!("http://{address}/turnstile/v0/siteverify"),
                tokens,
                server,
            }
        }

        pub(crate) fn received_tokens(&self) -> Vec<String> {
            self.tokens.lock().unwrap().clone()
        }
    }

    impl Drop for SiteverifyStub {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    async fn answer_siteverify(
        State(state): State<StubState>,
        Json(request): Json<Value>,
    ) -> Json<Value> {
        let token = request["response"].as_str().unwrap_or_default().to_owned();
        state.tokens.lock().unwrap().push(token);
        if let Some(gate) = &state.gate {
            gate.arrived.notify_one();
            gate.release.notified().await;
        }
        Json(state.answer)
    }

    /// Log output collected by [`capture_info_logs`].
    #[derive(Clone, Default)]
    pub(crate) struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

    impl CapturedLogs {
        pub(crate) fn text(&self) -> String {
            String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
        }
    }

    impl std::io::Write for CapturedLogs {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Collects `INFO` and above on this thread until the guard drops.
    pub(crate) fn capture_info_logs() -> (CapturedLogs, tracing::subscriber::DefaultGuard) {
        let logs = CapturedLogs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .without_time()
            .with_max_level(tracing::Level::INFO)
            .with_writer(move || writer.clone())
            .finish();
        (logs, tracing::subscriber::set_default(subscriber))
    }

    /// A loopback URL with nothing listening on it.
    pub(crate) async fn unreachable_siteverify_url() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{address}/turnstile/v0/siteverify")
    }

    /// A check configured the way `Local` reads it, pointed at `siteverify_url`.
    pub(crate) fn local_check(mode: &str, siteverify_url: String) -> TurnstileCheck {
        TurnstileCheck::from_settings(
            Some(mode.to_owned()),
            Some("test-secret".to_owned()),
            LOCAL_ENV_SETTINGS,
            TurnstilePolicy {
                allowed_hostnames: vec!["localhost".to_owned(), "example.com".to_owned()],
                allow_missing_action: true,
            },
            TurnstileClientOptions {
                siteverify_url,
                ..TurnstileClientOptions::default()
            },
        )
    }

    /// Reads one `signup_checks` row directly for test assertions.
    pub(crate) fn signup_check_by_user_id(
        app_state: &crate::AppState,
        user_id: uuid::Uuid,
    ) -> Option<crate::models::signup_checks::SignupCheck> {
        use crate::models::schema::signup_checks;
        use diesel::{ExpressionMethods, OptionalExtension, QueryDsl, RunQueryDsl};

        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");
        signup_checks::table
            .filter(signup_checks::user_id.eq(user_id))
            .first::<crate::models::signup_checks::SignupCheck>(conn)
            .optional()
            .expect("signup_checks lookup should succeed")
    }

    /// Counts rows currently in `signup_checks` for test assertions.
    pub(crate) fn signup_checks_row_count(app_state: &crate::AppState) -> i64 {
        use crate::models::schema::signup_checks;
        use diesel::{QueryDsl, RunQueryDsl};

        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");
        signup_checks::table
            .count()
            .get_result::<i64>(conn)
            .expect("signup_checks count should succeed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        extract::State,
        http::{header, StatusCode},
        response::{IntoResponse, Response},
        routing::post,
        Json, Router,
    };
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::{net::TcpListener, sync::Notify};

    const CLOUDFLARE_TEST_ALWAYS_PASS_SECRET: &str = "1x0000000000000000000000000000000AA";
    const CLOUDFLARE_TEST_ALWAYS_FAIL_SECRET: &str = "2x0000000000000000000000000000000AA";
    const CLOUDFLARE_TEST_DUPLICATE_SECRET: &str = "3x0000000000000000000000000000000AA";
    const CLOUDFLARE_TEST_DUMMY_TOKEN: &str = "XXXX.DUMMY.TOKEN.XXXX";

    fn hosted_policy() -> TurnstilePolicy {
        TurnstilePolicy {
            allowed_hostnames: vec!["app.maple.ai".to_owned(), "auth.maple.ai".to_owned()],
            allow_missing_action: false,
        }
    }

    fn local_policy() -> TurnstilePolicy {
        TurnstilePolicy {
            allowed_hostnames: vec!["localhost".to_owned(), "example.com".to_owned()],
            allow_missing_action: true,
        }
    }

    #[derive(Clone)]
    struct StubState {
        hits: Arc<AtomicUsize>,
        response_status: StatusCode,
        response_body: String,
    }

    impl StubState {
        fn json(body: Value) -> Self {
            Self {
                hits: Arc::new(AtomicUsize::new(0)),
                response_status: StatusCode::OK,
                response_body: body.to_string(),
            }
        }

        fn raw(status: StatusCode, body: String) -> Self {
            Self {
                hits: Arc::new(AtomicUsize::new(0)),
                response_status: status,
                response_body: body,
            }
        }
    }

    async fn spawn_siteverify_server<S>(
        state: S,
        handler: axum::routing::MethodRouter<S>,
    ) -> (String, tokio::task::JoinHandle<()>)
    where
        S: Clone + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            axum::serve(
                listener,
                Router::new()
                    .route("/turnstile/v0/siteverify", handler)
                    .with_state(state),
            )
            .await
            .unwrap();
        });
        (format!("http://{address}/turnstile/v0/siteverify"), server)
    }

    async fn static_siteverify_handler(State(state): State<StubState>) -> Response {
        state.hits.fetch_add(1, Ordering::SeqCst);
        (state.response_status, state.response_body).into_response()
    }

    fn verifier_for_url(url: String, secret: &str, policy: TurnstilePolicy) -> TurnstileVerifier {
        TurnstileVerifier::new(
            Zeroizing::new(secret.to_owned()),
            policy,
            TurnstileClientOptions {
                siteverify_url: url,
                ..TurnstileClientOptions::default()
            },
        )
        .expect("test verifier should build")
    }

    #[test]
    fn mode_parser_trims_lowercases_and_rejects_unknown_values() {
        for (raw, expected) in [
            ("off", TurnstileMode::Off),
            ("  OFF \n", TurnstileMode::Off),
            ("watch", TurnstileMode::Watch),
            ("\tWaTcH\r\n", TurnstileMode::Watch),
            ("block", TurnstileMode::Block),
            (" BLOCK ", TurnstileMode::Block),
        ] {
            assert_eq!(raw.parse::<TurnstileMode>(), Ok(expected), "input={raw:?}");
        }

        for invalid in ["", "   ", "enforce", "enabled", "on", "true", "watch block"] {
            assert!(
                invalid.parse::<TurnstileMode>().is_err(),
                "expected parse error for {invalid:?}"
            );
        }
    }

    #[tokio::test]
    async fn settings_trim_mode_and_secret_and_fall_back_to_off_on_bad_values() {
        let seen_secret = Arc::new(tokio::sync::Mutex::new(None::<String>));
        let capture = seen_secret.clone();
        let (url, server) = spawn_siteverify_server(
            capture,
            post(
                |State(capture): State<Arc<tokio::sync::Mutex<Option<String>>>>,
                 Json(body): Json<Value>| async move {
                    *capture.lock().await = body
                        .get("secret")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    Json(json!({
                        "success": true,
                        "hostname": "app.maple.ai",
                        "action": "register",
                        "error-codes": []
                    }))
                },
            ),
        )
        .await;

        let check = TurnstileCheck::from_settings(
            Some("watch\n".to_owned()),
            Some("key\n".to_owned()),
            ENCLAVE_SETTINGS,
            hosted_policy(),
            TurnstileClientOptions {
                siteverify_url: url,
                ..TurnstileClientOptions::default()
            },
        );
        assert_eq!(check.mode(), TurnstileMode::Watch);
        let outcome = check
            .verify_and_enforce(
                "register_email",
                Some("tok"),
                ACTION_REGISTER,
                TurnstileCheckContext::default(),
            )
            .await
            .unwrap();
        assert_eq!(outcome, Some(TurnstileOutcome::Passed));
        assert_eq!(seen_secret.lock().await.as_deref(), Some("key"));
        server.abort();

        let (invalid_mode, invalid_logs) = crate::log_redaction::capture_info_logs(async {
            TurnstileCheck::from_settings(
                Some("secret-typo-value".to_owned()),
                Some("key".to_owned()),
                ENCLAVE_SETTINGS,
                hosted_policy(),
                TurnstileClientOptions::default(),
            )
        })
        .await;
        assert_eq!(invalid_mode.mode(), TurnstileMode::Off);
        assert!(invalid_logs.contains("turnstile_mode"));
        assert!(!invalid_logs.contains("secret-typo-value"));

        for mode in ["watch", "block"] {
            let (missing_secret, missing_logs) = crate::log_redaction::capture_info_logs(async {
                TurnstileCheck::from_settings(
                    Some(mode.to_owned()),
                    Some("  \n".to_owned()),
                    ENCLAVE_SETTINGS,
                    hosted_policy(),
                    TurnstileClientOptions::default(),
                )
            })
            .await;
            assert_eq!(missing_secret.mode(), TurnstileMode::Off);
            assert!(missing_logs.contains("turnstile_secret_key"));
        }

        for secret in ["fixture\nkey", "fixture key", "fixture\x01key", "fixtureé"] {
            let (check, logs) = crate::log_redaction::capture_info_logs(async {
                TurnstileCheck::from_settings(
                    Some("block".to_owned()),
                    Some(secret.to_owned()),
                    ENCLAVE_SETTINGS,
                    hosted_policy(),
                    TurnstileClientOptions::default(),
                )
            })
            .await;
            assert_eq!(check.mode(), TurnstileMode::Off);
            assert!(logs.contains("ERROR"));
            assert!(logs.contains("turnstile_secret_key"));
            assert!(!logs.contains("fixture"));
        }

        let off_without_secret = TurnstileCheck::from_settings(
            Some("off".to_owned()),
            None,
            ENCLAVE_SETTINGS,
            hosted_policy(),
            TurnstileClientOptions::default(),
        );
        assert_eq!(off_without_secret.mode(), TurnstileMode::Off);
    }

    #[test]
    fn enforce_outcome_matches_watch_and_block_policy() {
        for outcome in [
            TurnstileOutcome::Passed,
            TurnstileOutcome::Failed,
            TurnstileOutcome::Missing,
            TurnstileOutcome::Unavailable,
            TurnstileOutcome::Exempt,
        ] {
            assert!(enforce_outcome(TurnstileMode::Off, outcome).is_ok());
            assert!(enforce_outcome(TurnstileMode::Watch, outcome).is_ok());
        }

        assert!(enforce_outcome(TurnstileMode::Block, TurnstileOutcome::Passed).is_ok());
        assert!(enforce_outcome(TurnstileMode::Block, TurnstileOutcome::Exempt).is_ok());
        assert!(matches!(
            enforce_outcome(TurnstileMode::Block, TurnstileOutcome::Failed),
            Err(ApiError::SignupVerificationFailed)
        ));
        assert!(matches!(
            enforce_outcome(TurnstileMode::Block, TurnstileOutcome::Missing),
            Err(ApiError::SignupVerificationFailed)
        ));
        assert!(matches!(
            enforce_outcome(TurnstileMode::Block, TurnstileOutcome::Unavailable),
            Err(ApiError::SignupVerificationUnavailable)
        ));
    }

    #[test]
    fn verifier_debug_redacts_secret_key() {
        let secret = "turnstile-very-secret-value-12345";
        let verifier = verifier_for_url(DEFAULT_SITEVERIFY_URL.to_owned(), secret, hosted_policy());
        let debug = format!("{verifier:?}");
        assert!(!debug.contains(secret));
        assert!(debug.contains("[redacted]"));
    }

    #[tokio::test]
    async fn siteverify_passes_for_allowed_hostname_and_expected_action_and_sends_minimal_body() {
        let captured = Arc::new(tokio::sync::Mutex::new(None::<Value>));
        let (url, server) = spawn_siteverify_server(
            captured.clone(),
            post(
                |State(captured): State<Arc<tokio::sync::Mutex<Option<Value>>>>,
                 Json(body): Json<Value>| async move {
                    *captured.lock().await = Some(body);
                    Json(json!({
                        "success": true,
                        "hostname": "app.maple.ai",
                        "action": "register",
                        "error-codes": []
                    }))
                },
            ),
        )
        .await;

        let verifier = verifier_for_url(url, "test-secret", hosted_policy());
        let result = verifier.verify(Some("valid-token"), ACTION_REGISTER).await;
        assert_eq!(result.outcome, TurnstileOutcome::Passed);
        assert_eq!(result.hostname.as_deref(), Some("app.maple.ai"));
        assert!(result.error_codes.is_empty());

        let sent = captured
            .lock()
            .await
            .clone()
            .expect("stub should receive request body");
        assert_eq!(
            sent,
            json!({
                "secret": "test-secret",
                "response": "valid-token",
            })
        );
        assert!(sent.get("remoteip").is_none());
        server.abort();
    }

    #[tokio::test]
    async fn siteverify_outcome_table_for_json_responses() {
        let cases = [
            (
                "disallowed hostname",
                json!({
                    "success": true,
                    "hostname": "evil.example",
                    "action": "register",
                    "error-codes": []
                }),
                TurnstileOutcome::Failed,
                vec![],
            ),
            (
                "wrong action",
                json!({
                    "success": true,
                    "hostname": "app.maple.ai",
                    "action": "oauth_callback",
                    "error-codes": []
                }),
                TurnstileOutcome::Failed,
                vec![],
            ),
            (
                "invalid-input-response",
                json!({
                    "success": false,
                    "error-codes": ["invalid-input-response"]
                }),
                TurnstileOutcome::Failed,
                vec!["invalid-input-response"],
            ),
            (
                "missing-input-response",
                json!({
                    "success": false,
                    "error-codes": ["missing-input-response"]
                }),
                TurnstileOutcome::Failed,
                vec!["missing-input-response"],
            ),
            (
                "timeout-or-duplicate",
                json!({
                    "success": false,
                    "error-codes": ["timeout-or-duplicate"]
                }),
                TurnstileOutcome::Failed,
                vec!["timeout-or-duplicate"],
            ),
            (
                "invalid-input-secret",
                json!({
                    "success": false,
                    "error-codes": ["invalid-input-secret"]
                }),
                TurnstileOutcome::Unavailable,
                vec!["invalid-input-secret"],
            ),
            (
                "missing-input-secret",
                json!({
                    "success": false,
                    "error-codes": ["missing-input-secret"]
                }),
                TurnstileOutcome::Unavailable,
                vec!["missing-input-secret"],
            ),
            (
                "bad-request",
                json!({
                    "success": false,
                    "error-codes": ["bad-request"]
                }),
                TurnstileOutcome::Unavailable,
                vec!["bad-request"],
            ),
            (
                "internal-error",
                json!({
                    "success": false,
                    "error-codes": ["internal-error"]
                }),
                TurnstileOutcome::Unavailable,
                vec!["internal-error"],
            ),
            (
                "unknown code",
                json!({
                    "success": false,
                    "error-codes": ["unexpected-future-code"]
                }),
                TurnstileOutcome::Unavailable,
                vec![],
            ),
            (
                "empty code list",
                json!({
                    "success": false,
                    "error-codes": []
                }),
                TurnstileOutcome::Unavailable,
                vec![],
            ),
            (
                "token reason mixed with another reason",
                json!({
                    "success": false,
                    "error-codes": ["invalid-input-response", "internal-error"]
                }),
                TurnstileOutcome::Unavailable,
                vec!["invalid-input-response", "internal-error"],
            ),
        ];

        for (label, body, expected_outcome, expected_codes) in cases {
            let state = StubState::json(body);
            let (url, server) =
                spawn_siteverify_server(state, post(static_siteverify_handler)).await;
            let verifier = verifier_for_url(url, "test-secret", hosted_policy());
            let result = verifier.verify(Some("tok"), ACTION_REGISTER).await;
            assert_eq!(result.outcome, expected_outcome, "case={label}");
            assert_eq!(result.error_codes, expected_codes, "case={label}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn missing_action_is_failed_in_hosted_and_passed_in_local() {
        for body in [
            json!({
                "success": true,
                "hostname": "example.com",
                "error-codes": []
            }),
            json!({
                "success": true,
                "hostname": "example.com",
                "action": "",
                "error-codes": []
            }),
        ] {
            let hosted_state = StubState::json(json!({
                "success": true,
                "hostname": "app.maple.ai",
                "action": body.get("action").cloned().unwrap_or(Value::Null),
                "error-codes": []
            }));
            let (hosted_url, hosted_server) =
                spawn_siteverify_server(hosted_state, post(static_siteverify_handler)).await;
            let hosted_verifier = verifier_for_url(hosted_url, "test-secret", hosted_policy());
            let hosted_result = hosted_verifier.verify(Some("tok"), ACTION_REGISTER).await;
            assert_eq!(hosted_result.outcome, TurnstileOutcome::Failed);
            hosted_server.abort();

            let local_state = StubState::json(body);
            let (local_url, local_server) =
                spawn_siteverify_server(local_state, post(static_siteverify_handler)).await;
            let local_verifier = verifier_for_url(local_url, "test-secret", local_policy());
            let local_result = local_verifier.verify(Some("tok"), ACTION_REGISTER).await;
            assert_eq!(local_result.outcome, TurnstileOutcome::Passed);
            local_server.abort();
        }

        let wrong_action_state = StubState::json(json!({
            "success": true,
            "hostname": "example.com",
            "action": "oauth_callback",
            "error-codes": []
        }));
        let (url, server) =
            spawn_siteverify_server(wrong_action_state, post(static_siteverify_handler)).await;
        let local_verifier = verifier_for_url(url, "test-secret", local_policy());
        let result = local_verifier.verify(Some("tok"), ACTION_REGISTER).await;
        assert_eq!(result.outcome, TurnstileOutcome::Failed);
        server.abort();
    }

    #[tokio::test]
    async fn oauth_callback_requires_its_own_action() {
        for (policy_name, policy) in [("hosted", hosted_policy()), ("local", local_policy())] {
            for (answer_action, expected) in [
                (ACTION_OAUTH_CALLBACK, TurnstileOutcome::Passed),
                (ACTION_REGISTER, TurnstileOutcome::Failed),
            ] {
                let state = StubState::json(json!({
                    "success": true,
                    "hostname": "auth.maple.ai",
                    "action": answer_action,
                    "error-codes": []
                }));
                let (url, server) =
                    spawn_siteverify_server(state, post(static_siteverify_handler)).await;
                let mut policy = policy.clone();
                policy.allowed_hostnames.push("auth.maple.ai".to_owned());
                let verifier = verifier_for_url(url, "test-secret", policy);
                let result = verifier.verify(Some("tok"), ACTION_OAUTH_CALLBACK).await;
                assert_eq!(
                    result.outcome, expected,
                    "policy={policy_name} answer_action={answer_action}"
                );
                server.abort();
            }
        }
    }

    #[test]
    fn signup_check_client_status_normalization() {
        for (raw, expected) in [
            ("ok", ClientStatus::Ok),
            ("not_configured", ClientStatus::NotConfigured),
            ("native_webview", ClientStatus::NativeWebview),
            ("script_error", ClientStatus::ScriptError),
            ("widget_error", ClientStatus::WidgetError),
            ("unsupported", ClientStatus::Unsupported),
            ("timeout", ClientStatus::Timeout),
        ] {
            let normalized = ClientStatus::normalize(Some(raw));
            assert_eq!(normalized, Some(expected), "recognized={raw}");
            assert_eq!(expected.as_str(), raw);
        }

        for unknown in ["something-else", "OK", " ok ", "email@example.com"] {
            let normalized = ClientStatus::normalize(Some(unknown));
            assert_eq!(normalized, Some(ClientStatus::Other), "unknown={unknown:?}");
            assert_eq!(ClientStatus::Other.as_str(), "other");
        }

        assert_eq!(ClientStatus::normalize(None), None);
        assert_eq!(ClientStatus::normalize(Some("")), None);
    }

    #[tokio::test]
    async fn signup_check_log_line_includes_full_context_and_never_logs_secrets() {
        let (logs, _guard) = test_support::capture_info_logs();

        let token = "turnstile-token-that-must-not-be-logged";
        let raw_unknown_status = "unexpected-status-with-user@example.com";

        let pass_stub = test_support::SiteverifyStub::answering(json!({
            "success": true,
            "hostname": "localhost",
            "action": ACTION_REGISTER,
            "error-codes": []
        }))
        .await;
        let watch_pass = test_support::local_check("watch", pass_stub.url.clone());
        let passed = watch_pass
            .verify_and_enforce(
                "register_email",
                Some(token),
                ACTION_REGISTER,
                TurnstileCheckContext::new(Some("ok"), Some(ClientApp::Chat)),
            )
            .await
            .expect("watch mode must allow passing signups");
        assert_eq!(passed, Some(TurnstileOutcome::Passed));

        let fail_stub = test_support::SiteverifyStub::answering(json!({
            "success": false,
            "error-codes": ["invalid-input-response"]
        }))
        .await;
        let watch_fail = test_support::local_check("watch", fail_stub.url.clone());
        let failed = watch_fail
            .verify_and_enforce(
                "oauth_google",
                Some(token),
                ACTION_OAUTH_CALLBACK,
                TurnstileCheckContext::new(Some(raw_unknown_status), Some(ClientApp::Work)),
            )
            .await
            .expect("watch mode must allow failed signups");
        assert_eq!(failed, Some(TurnstileOutcome::Failed));

        let watch_unavailable =
            test_support::local_check("watch", test_support::unreachable_siteverify_url().await);
        let unavailable = watch_unavailable
            .verify_and_enforce(
                "register_guest",
                Some(token),
                ACTION_REGISTER,
                TurnstileCheckContext::new(None, None),
            )
            .await
            .expect("watch mode must allow unavailable signups");
        assert_eq!(unavailable, Some(TurnstileOutcome::Unavailable));

        let block_check = test_support::local_check("block", pass_stub.url.clone());
        let exempt = block_check.record_exempt("apple_native", Some(ClientApp::Chat), Some(2));
        assert_eq!(exempt, Some(TurnstileOutcome::Exempt));

        let off_check = test_support::local_check("off", pass_stub.url.clone());
        assert_eq!(
            off_check
                .verify_and_enforce(
                    "register_email",
                    Some(token),
                    ACTION_REGISTER,
                    TurnstileCheckContext::new(Some("ok"), Some(ClientApp::Chat)),
                )
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            off_check.record_exempt("apple_native", Some(ClientApp::Chat), Some(2)),
            None
        );

        let logged = logs.text();
        let lines: Vec<&str> = logged
            .lines()
            .filter(|line| line.contains("Turnstile signup verification check completed"))
            .collect();
        assert_eq!(lines.len(), 4, "off mode must not log a check: {logged}");

        for expected in [
            "INFO",
            "route=\"register_email\"",
            "mode=watch",
            "outcome=passed",
            "hostname=\"localhost\"",
            "error_codes=",
            "client_status=\"ok\"",
            "client_app=\"chat\"",
        ] {
            assert!(
                lines[0].contains(expected),
                "passed line missing {expected}: {}",
                lines[0]
            );
        }
        assert!(
            !lines[0].contains("apple_real_user_status"),
            "non-apple_native line must omit apple_real_user_status: {}",
            lines[0]
        );

        for expected in [
            "INFO",
            "route=\"oauth_google\"",
            "mode=watch",
            "outcome=failed",
            "error_codes=invalid-input-response",
            "client_status=\"other\"",
            "client_app=\"work\"",
        ] {
            assert!(
                lines[1].contains(expected),
                "failed line missing {expected}: {}",
                lines[1]
            );
        }
        assert!(
            !lines[1].contains("hostname="),
            "absent hostname must be omitted: {}",
            lines[1]
        );

        for expected in [
            "WARN",
            "route=\"register_guest\"",
            "mode=watch",
            "outcome=unavailable",
            "error_codes=",
        ] {
            assert!(
                lines[2].contains(expected),
                "unavailable line missing {expected}: {}",
                lines[2]
            );
        }
        assert!(!lines[2].contains("client_status="), "{}", lines[2]);
        assert!(!lines[2].contains("client_app="), "{}", lines[2]);

        for expected in [
            "INFO",
            "route=\"apple_native\"",
            "mode=block",
            "outcome=exempt",
            "error_codes=",
            "client_app=\"chat\"",
            "apple_real_user_status=2",
        ] {
            assert!(
                lines[3].contains(expected),
                "exempt line missing {expected}: {}",
                lines[3]
            );
        }
        assert!(!lines[3].contains("hostname="), "{}", lines[3]);
        assert!(!lines[3].contains("client_status="), "{}", lines[3]);

        assert!(!logged.contains(token), "token leaked into logs: {logged}");
        assert!(
            !logged.contains("test-secret"),
            "secret leaked into logs: {logged}"
        );
        assert!(
            !logged.contains(raw_unknown_status),
            "unrecognized client status leaked into logs: {logged}"
        );
    }

    #[tokio::test]
    async fn missing_empty_and_oversized_tokens_make_no_request() {
        let state = StubState::json(json!({
            "success": true,
            "hostname": "app.maple.ai",
            "action": "register",
            "error-codes": []
        }));
        let hits = state.hits.clone();
        let (url, server) = spawn_siteverify_server(state, post(static_siteverify_handler)).await;
        let verifier = verifier_for_url(url, "test-secret", hosted_policy());

        assert_eq!(
            verifier.verify(None, ACTION_REGISTER).await.outcome,
            TurnstileOutcome::Missing
        );
        assert_eq!(
            verifier.verify(Some(""), ACTION_REGISTER).await.outcome,
            TurnstileOutcome::Missing
        );
        let too_long = "a".repeat(MAX_TOKEN_CHARS + 1);
        assert_eq!(
            verifier
                .verify(Some(&too_long), ACTION_REGISTER)
                .await
                .outcome,
            TurnstileOutcome::Failed
        );
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        let exact_limit = "a".repeat(MAX_TOKEN_CHARS);
        assert_eq!(
            verifier
                .verify(Some(&exact_limit), ACTION_REGISTER)
                .await
                .outcome,
            TurnstileOutcome::Passed
        );
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    async fn siteverify_returns_unavailable_for_http_body_redirect_and_transport_failures() {
        let error_cases = [
            (
                "500 status",
                StubState::raw(StatusCode::INTERNAL_SERVER_ERROR, "error".to_owned()),
            ),
            (
                "non-JSON body",
                StubState::raw(StatusCode::OK, "not json".to_owned()),
            ),
            (
                "body over 16 KiB",
                StubState::raw(
                    StatusCode::OK,
                    format!(
                        r#"{{"success":true,"hostname":"app.maple.ai","action":"register","pad":"{}"}}"#,
                        "x".repeat(MAX_RESPONSE_BYTES + 1)
                    ),
                ),
            ),
        ];

        for (label, state) in error_cases {
            let (url, server) =
                spawn_siteverify_server(state, post(static_siteverify_handler)).await;
            let verifier = verifier_for_url(url, "test-secret", hosted_policy());
            let result = verifier.verify(Some("tok"), ACTION_REGISTER).await;
            assert_eq!(
                result.outcome,
                TurnstileOutcome::Unavailable,
                "case={label}"
            );
            server.abort();
        }

        // Redirects must not be followed.
        let redirect_target_hits = Arc::new(AtomicUsize::new(0));
        let target_hits = redirect_target_hits.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let redirect_app = Router::new()
            .route(
                "/turnstile/v0/siteverify",
                post(|| async { (StatusCode::FOUND, [(header::LOCATION, "/redirect-target")]) }),
            )
            .route(
                "/redirect-target",
                post(move || {
                    target_hits.fetch_add(1, Ordering::SeqCst);
                    async {
                        Json(json!({
                            "success": true,
                            "hostname": "app.maple.ai",
                            "action": "register",
                            "error-codes": []
                        }))
                    }
                }),
            );
        let redirect_server =
            tokio::spawn(async move { axum::serve(listener, redirect_app).await.unwrap() });
        let redirect_verifier = verifier_for_url(
            format!("http://{address}/turnstile/v0/siteverify"),
            "test-secret",
            hosted_policy(),
        );
        assert_eq!(
            redirect_verifier
                .verify(Some("tok"), ACTION_REGISTER)
                .await
                .outcome,
            TurnstileOutcome::Unavailable
        );
        assert_eq!(redirect_target_hits.load(Ordering::SeqCst), 0);
        redirect_server.abort();

        // Connection refused (bind and drop listener to obtain an unused loopback port).
        let unused_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let refused_addr = unused_listener.local_addr().unwrap();
        drop(unused_listener);
        let refused_verifier = verifier_for_url(
            format!("http://{refused_addr}/turnstile/v0/siteverify"),
            "test-secret",
            hosted_policy(),
        );
        assert_eq!(
            refused_verifier
                .verify(Some("tok"), ACTION_REGISTER)
                .await
                .outcome,
            TurnstileOutcome::Unavailable
        );

        // Request timeout.
        let release = Arc::new(Notify::new());
        let (slow_url, slow_server) = spawn_siteverify_server(
            release.clone(),
            post(|State(release): State<Arc<Notify>>| async move {
                release.notified().await;
                Json(json!({
                    "success": true,
                    "hostname": "app.maple.ai",
                    "action": "register",
                    "error-codes": []
                }))
            }),
        )
        .await;
        let timeout_verifier = TurnstileVerifier::new(
            Zeroizing::new("test-secret".to_owned()),
            hosted_policy(),
            TurnstileClientOptions {
                siteverify_url: slow_url,
                connect_timeout: Duration::from_secs(1),
                request_timeout: Duration::from_millis(100),
                max_concurrent_requests: 1,
                acquire_timeout: Duration::from_secs(1),
            },
        )
        .unwrap();
        assert_eq!(
            timeout_verifier
                .verify(Some("tok"), ACTION_REGISTER)
                .await
                .outcome,
            TurnstileOutcome::Unavailable
        );
        release.notify_waiters();
        slow_server.abort();
    }

    #[tokio::test]
    async fn siteverify_4xx_answer_is_unavailable_and_keeps_its_error_codes() {
        let cases = [
            (
                "Cloudflare's answer to a made-up secret",
                StubState::raw(
                    StatusCode::BAD_REQUEST,
                    json!({
                        "success": false,
                        "error-codes": ["invalid-input-secret"]
                    })
                    .to_string(),
                ),
                vec!["invalid-input-secret"],
            ),
            (
                "body that is not JSON",
                StubState::raw(StatusCode::BAD_REQUEST, "not json".to_owned()),
                Vec::new(),
            ),
            (
                "undocumented codes are dropped",
                StubState::raw(
                    StatusCode::BAD_REQUEST,
                    json!({
                        "success": false,
                        "error-codes": ["unexpected-future-code", "bad-request"]
                    })
                    .to_string(),
                ),
                vec!["bad-request"],
            ),
            (
                "500 does not read the body",
                StubState::raw(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    json!({
                        "success": false,
                        "error-codes": ["internal-error"]
                    })
                    .to_string(),
                ),
                Vec::new(),
            ),
        ];

        for (label, state, expected_codes) in cases {
            let (url, server) =
                spawn_siteverify_server(state, post(static_siteverify_handler)).await;
            let verifier = verifier_for_url(url, "test-secret", hosted_policy());
            let result = verifier.verify(Some("tok"), ACTION_REGISTER).await;
            assert_eq!(
                result.outcome,
                TurnstileOutcome::Unavailable,
                "case={label}"
            );
            assert_eq!(result.error_codes, expected_codes, "case={label}");
            server.abort();
        }
    }

    #[tokio::test]
    async fn concurrency_limit_returns_unavailable_without_making_a_second_request() {
        #[derive(Clone)]
        struct HoldState {
            hits: Arc<AtomicUsize>,
            entered: Arc<Notify>,
            release: Arc<Notify>,
        }

        let state = HoldState {
            hits: Arc::new(AtomicUsize::new(0)),
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        };
        let (url, server) = spawn_siteverify_server(
            state.clone(),
            post(|State(state): State<HoldState>| async move {
                state.hits.fetch_add(1, Ordering::SeqCst);
                state.entered.notify_one();
                state.release.notified().await;
                Json(json!({
                    "success": true,
                    "hostname": "app.maple.ai",
                    "action": "register",
                    "error-codes": []
                }))
            }),
        )
        .await;

        let verifier = Arc::new(
            TurnstileVerifier::new(
                Zeroizing::new("test-secret".to_owned()),
                hosted_policy(),
                TurnstileClientOptions {
                    siteverify_url: url,
                    connect_timeout: Duration::from_secs(1),
                    request_timeout: Duration::from_secs(5),
                    max_concurrent_requests: 1,
                    acquire_timeout: Duration::from_millis(50),
                },
            )
            .unwrap(),
        );

        let first_verifier = verifier.clone();
        let first_task =
            tokio::spawn(
                async move { first_verifier.verify(Some("tok-1"), ACTION_REGISTER).await },
            );
        state.entered.notified().await;

        let second = verifier.verify(Some("tok-2"), ACTION_REGISTER).await;
        assert_eq!(second.outcome, TurnstileOutcome::Unavailable);
        assert_eq!(state.hits.load(Ordering::SeqCst), 1);

        state.release.notify_waiters();
        let first = first_task.await.unwrap();
        assert_eq!(first.outcome, TurnstileOutcome::Passed);
        assert_eq!(state.hits.load(Ordering::SeqCst), 1);
        server.abort();
    }

    #[tokio::test]
    #[ignore = "requires outbound network access to challenges.cloudflare.com"]
    async fn turnstile_live_cloudflare_test_keys() {
        let pass_verifier = verifier_for_url(
            DEFAULT_SITEVERIFY_URL.to_owned(),
            CLOUDFLARE_TEST_ALWAYS_PASS_SECRET,
            local_policy(),
        );
        let passed = pass_verifier
            .verify(Some(CLOUDFLARE_TEST_DUMMY_TOKEN), ACTION_REGISTER)
            .await;
        assert_eq!(passed.outcome, TurnstileOutcome::Passed);
        assert_eq!(passed.hostname.as_deref(), Some("example.com"));
        assert!(passed.error_codes.is_empty());

        let hosted_pass_verifier = verifier_for_url(
            DEFAULT_SITEVERIFY_URL.to_owned(),
            CLOUDFLARE_TEST_ALWAYS_PASS_SECRET,
            hosted_policy(),
        );
        let rejected_on_hosted = hosted_pass_verifier
            .verify(Some(CLOUDFLARE_TEST_DUMMY_TOKEN), ACTION_REGISTER)
            .await;
        assert_eq!(rejected_on_hosted.outcome, TurnstileOutcome::Failed);

        let fail_verifier = verifier_for_url(
            DEFAULT_SITEVERIFY_URL.to_owned(),
            CLOUDFLARE_TEST_ALWAYS_FAIL_SECRET,
            local_policy(),
        );
        let failed = fail_verifier
            .verify(Some(CLOUDFLARE_TEST_DUMMY_TOKEN), ACTION_REGISTER)
            .await;
        assert_eq!(failed.outcome, TurnstileOutcome::Failed);
        assert!(failed.error_codes.contains(&"invalid-input-response"));

        let duplicate_verifier = verifier_for_url(
            DEFAULT_SITEVERIFY_URL.to_owned(),
            CLOUDFLARE_TEST_DUPLICATE_SECRET,
            local_policy(),
        );
        let duplicate = duplicate_verifier
            .verify(Some(CLOUDFLARE_TEST_DUMMY_TOKEN), ACTION_REGISTER)
            .await;
        assert_eq!(duplicate.outcome, TurnstileOutcome::Failed);
        assert!(duplicate.error_codes.contains(&"timeout-or-duplicate"));
    }
}
