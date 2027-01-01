//! Process-local request limits for the inner application routes.
//!
//! Limits run after the transport has authenticated and decrypted the logical
//! request, because that is the first point where the route and the account
//! are known: the edge sees only the encrypted carrier, and the enclave has no
//! trusted client address. A rejection is an ordinary application response, so
//! Transport V2 seals its status, `Retry-After` and body inside the reply.
//!
//! One [`Limiter`] is one purpose with one [`Policy`]. Its key is the account
//! the request acts on, whether or not the caller has proven it is theirs:
//!
//! - an authenticated route charges the verified caller through the
//!   [`enforce_user`] route layer;
//! - an unauthenticated route has no caller identity, so its handler charges
//!   the account the request targets, once resolved, with [`Limiter::check`].
//!
//! Key only on identities the server resolved: an account row, or a value
//! bound to one. A bucket per caller-chosen string would let one caller fill
//! the table and shut out every new key.
//!
//! State is per process. It resets on restart and each replica has its own
//! allowance, so this is a guardrail, not a global quota.
use crate::{models::users::User, ApiError};
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::{IntoResponse, Response},
    Extension,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const DEFAULT_MAX_KEYS: usize = 10_000;
/// Bounded number of buckets sampled when evicting under capacity pressure so a
/// saturated table never performs an O(max_keys) mutex scan. Rust's `HashMap`
/// uses per-process randomized SipHash order, so taking the first N entries
/// acts as a uniform sample across keys.
const EVICTION_SAMPLE_LIMIT: usize = 64;
/// Minimum interval between full-table expiry sweeps on capacity pressure.
const EXPIRY_SWEEP_INTERVAL: Duration = Duration::from_secs(1);

const INFERENCE_WINDOW: Duration = Duration::from_secs(60);
const DEFAULT_INFERENCE_RPM: usize = 200;
const DEFAULT_INFERENCE_COOLDOWN_SECONDS: usize = 60;

const PASSWORD_RESET_REQUESTS_PER_HOUR: usize = 5;
const PASSWORD_RESET_ATTEMPTS_PER_REQUEST: usize = 5;
/// One reset request lives for 24 hours, so its attempt budget must not refill
/// inside that time.
const PASSWORD_RESET_REQUEST_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
/// Reset limits are keyed by accounts anyone can name, so they hold more keys
/// than a limit only signed-in callers can reach.
const PASSWORD_RESET_MAX_KEYS: usize = 100_000;

const PASSWORD_RESET_REQUEST_POLICY: Policy = Policy {
    limit: PASSWORD_RESET_REQUESTS_PER_HOUR,
    window: Duration::from_secs(60 * 60),
    cooldown: None,
    max_keys: PASSWORD_RESET_MAX_KEYS,
    evict_unblocked_on_full: false,
};

const PASSWORD_RESET_ATTEMPT_POLICY: Policy = Policy {
    limit: PASSWORD_RESET_ATTEMPTS_PER_REQUEST,
    window: PASSWORD_RESET_REQUEST_LIFETIME,
    cooldown: None,
    // One key per reset request: at most the request limit per account per
    // hour, for a day.
    max_keys: PASSWORD_RESET_MAX_KEYS,
    evict_unblocked_on_full: false,
};

const LOGIN_ATTEMPT_POLICY: Policy = Policy {
    limit: 15,
    window: Duration::from_secs(15 * 60),
    cooldown: None,
    max_keys: PASSWORD_RESET_MAX_KEYS,
    // Keyed before DB lookup on normalized login identifiers so missing,
    // OAuth-only, and password accounts produce identical 401/429 responses;
    // evicting sampled low-pressure unblocked buckets keeps random-email
    // floods from causing global 503s while protecting blocked targets.
    evict_unblocked_on_full: true,
};

const PASSWORD_STEPUP_POLICY: Policy = Policy {
    limit: 10,
    window: Duration::from_secs(15 * 60),
    cooldown: None,
    max_keys: DEFAULT_MAX_KEYS,
    evict_unblocked_on_full: false,
};

const PASSKEY_CHALLENGE_POLICY: Policy = Policy {
    limit: 20,
    window: Duration::from_secs(15 * 60),
    cooldown: None,
    max_keys: DEFAULT_MAX_KEYS,
    evict_unblocked_on_full: true,
};

const PASSKEY_LOGIN_ASSERTION_POLICY: Policy = Policy {
    limit: 20,
    window: Duration::from_secs(15 * 60),
    cooldown: None,
    // Keyed by transport session before authentication (like
    // LOGIN_ATTEMPT_POLICY), so the table must absorb unauthenticated key
    // sprawl, not just signed-in callers.
    max_keys: PASSWORD_RESET_MAX_KEYS,
    evict_unblocked_on_full: true,
};

const PASSKEY_AUTH_ASSERTION_POLICY: Policy = Policy {
    limit: 20,
    window: Duration::from_secs(15 * 60),
    cooldown: None,
    max_keys: DEFAULT_MAX_KEYS,
    evict_unblocked_on_full: true,
};

const ACCOUNT_DELETION_CONFIRM_POLICY: Policy = Policy {
    limit: 10,
    window: Duration::from_secs(60 * 60),
    cooldown: None,
    max_keys: DEFAULT_MAX_KEYS,
    evict_unblocked_on_full: false,
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Policy {
    /// Admissions allowed inside one rolling window.
    pub(crate) limit: usize,
    pub(crate) window: Duration,
    /// How long a key stays blocked after it reaches the limit. `None` blocks
    /// only until the oldest admission leaves the window.
    pub(crate) cooldown: Option<Duration>,
    /// Keys retained at once.
    pub(crate) max_keys: usize,
    /// When `true` (best-effort operational limiters), capacity pressure evicts
    /// a sampled lowest-pressure unblocked bucket (never actively blocked or
    /// at-limit buckets) so throwaway-account floods cannot lock out callers
    /// with 503. When `false` (security budgets such as password reset), no
    /// unexpired bucket—even partially spent—is ever evicted.
    pub(crate) evict_unblocked_on_full: bool,
}

/// What a limit is charged to. Deliberately not `Debug`: a scoped key is
/// derived from request secrets and must not reach a log.
#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) struct Key(KeyKind);

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum KeyKind {
    Account(Uuid),
    Scoped([u8; 32]),
}

impl Key {
    /// A user or platform account: the verified caller, or the account an
    /// unauthenticated request names.
    pub(crate) fn account(account: Uuid) -> Self {
        Self(KeyKind::Account(account))
    }

    /// An account narrowed by further facts the server matched to it, such as
    /// the secret of one of its reset requests. Parts are length-prefixed, so
    /// different splits of the same bytes are different keys.
    pub(crate) fn scoped(account: Uuid, parts: &[&[u8]]) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"opensecret/rate-limit/scoped-key/v1\0");
        hasher.update(account.as_bytes());
        for part in parts {
            hasher.update((part.len() as u64).to_be_bytes());
            hasher.update(part);
        }
        Self(KeyKind::Scoped(hasher.finalize().into()))
    }

    /// A Transport V2/V3 session established by the server, used to bound
    /// unauthenticated registration loops on a single session.
    pub(crate) fn transport_session(session_id: crate::transport_v2::crypto::SessionId) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"opensecret/rate-limit/session-key/v1\0");
        hasher.update(session_id.as_bytes());
        Self(KeyKind::Scoped(hasher.finalize().into()))
    }

    /// A project-scoped normalized target email address, used to bound
    /// signup email delivery to one recipient under an evicting policy so
    /// caller-chosen strings cannot exhaust the table while actively blocked
    /// recipients stay protected.
    pub(crate) fn project_email(project_id: i32, normalized_email: &str) -> Self {
        let mut hasher = Sha256::new();
        hasher.update(b"opensecret/rate-limit/project-email-key/v1\0");
        hasher.update(project_id.to_be_bytes());
        hasher.update((normalized_email.len() as u64).to_be_bytes());
        hasher.update(normalized_email.as_bytes());
        Self(KeyKind::Scoped(hasher.finalize().into()))
    }
}

impl From<Uuid> for Key {
    fn from(account: Uuid) -> Self {
        Self::account(account)
    }
}

struct Bucket {
    admitted: VecDeque<Instant>,
    blocked_until: Option<Instant>,
    retain_until: Instant,
}

impl Bucket {
    fn is_actively_blocked(&self, now: Instant) -> bool {
        self.blocked_until.is_some_and(|until| until > now)
    }

    fn live_admissions(&self, now: Instant, window: Duration) -> usize {
        // Timestamps are appended in monotonic order under the limiter lock.
        let expired = self
            .admitted
            .partition_point(|time| now.saturating_duration_since(*time) >= window);
        self.admitted.len() - expired
    }
}

#[derive(Default)]
struct TableState {
    buckets: HashMap<Key, Bucket>,
    last_sweep: Option<Instant>,
}

pub(crate) struct Limiter {
    name: &'static str,
    policy: Policy,
    limited: fn(Duration) -> ApiError,
    state: Mutex<TableState>,
}

/// Holds an atomically reserved admission slot in a [`Limiter`].
///
/// Call [`AdmissionReservation::release`] when the gated operation succeeds or
/// fails for a non-auth infrastructure reason so the attempt does not consume
/// the caller's failure budget. Dropping without calling `release` retains the
/// consumed slot — including on wrong credentials or async task cancellation.
#[must_use = "dropping keeps the failure slot consumed; call release() on success"]
pub(crate) struct AdmissionReservation<'a> {
    limiter: &'a Limiter,
    key: Key,
    timestamp: Instant,
    released: bool,
}

impl AdmissionReservation<'_> {
    /// Refunds the reserved admission slot back to the limiter.
    pub(crate) fn release(mut self) {
        if !self.released {
            self.released = true;
            self.limiter.refund(self.key, self.timestamp);
        }
    }

    /// Settles the reservation from the gated operation's outcome. Success
    /// and server-side failures (including capacity refusals after a valid
    /// proof) refund the slot; every other rejection, such as an invalid
    /// proof or a stale challenge, keeps it.
    pub(crate) fn settle<T>(self, outcome: &Result<T, ApiError>) {
        let is_server_side_failure = matches!(
            outcome,
            Err(ApiError::InternalServerError
                | ApiError::ServiceUnavailable
                | ApiError::PasskeyFirstEnrollmentDisabled
                | ApiError::TooManyRequests)
        );
        if outcome.is_ok() || is_server_side_failure {
            self.release();
        }
    }
}

impl Limiter {
    pub(crate) fn new(name: &'static str, policy: Policy) -> Self {
        assert!(
            policy.limit > 0 && policy.max_keys > 0 && !policy.window.is_zero(),
            "rate limit policy {name} must admit at least one request"
        );
        Self {
            name,
            policy,
            limited: |retry_after| ApiError::RateLimited { retry_after },
            state: Mutex::default(),
        }
    }

    /// Replaces the generic 429 with the route family's own error shape.
    fn with_limited_response(mut self, limited: fn(Duration) -> ApiError) -> Self {
        self.limited = limited;
        self
    }

    /// Charges one admission to `key`, or says how long the key is blocked.
    pub(crate) fn check(&self, key: impl Into<Key>) -> Result<(), ApiError> {
        self.check_inner(key.into(), true)
    }

    /// Atomically reserves one admission slot before executing expensive work
    /// (such as password verification). Call [`AdmissionReservation::release`]
    /// on verified success; dropping the reservation retains the consumed slot.
    pub(crate) fn reserve(
        &self,
        key: impl Into<Key>,
    ) -> Result<AdmissionReservation<'_>, ApiError> {
        let key = key.into();
        let mut state = self
            .state
            .lock()
            .map_err(|_| ApiError::InternalServerError)?;
        // Sample time under the lock so concurrent admissions stay ordered.
        let now = Instant::now();
        self.admit(&mut state, key, now, true)?;
        Ok(AdmissionReservation {
            limiter: self,
            key,
            timestamp: now,
            released: false,
        })
    }

    fn refund(&self, key: Key, timestamp: Instant) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        self.refund_in_state(&mut state, key, timestamp);
    }

    fn refund_in_state(&self, state: &mut TableState, key: Key, timestamp: Instant) {
        let Some(bucket) = state.buckets.get_mut(&key) else {
            return;
        };
        if let Some(pos) = bucket.admitted.iter().rposition(|&t| t == timestamp) {
            bucket.admitted.remove(pos);
        }
        // Without a fixed cooldown, a block exists only because live admissions
        // reached the limit. If refunding an in-flight valid reservation drops
        // the bucket back below the limit, clear any momentary block triggered
        // while that reservation was in flight.
        if self.policy.cooldown.is_none() && bucket.admitted.len() < self.policy.limit {
            bucket.blocked_until = None;
        }
        if bucket.admitted.is_empty() && bucket.blocked_until.is_none() {
            state.buckets.remove(&key);
            return;
        }
        let latest_admission_retention = bucket
            .admitted
            .back()
            .map(|&last| last + self.policy.window);
        bucket.retain_until = match (latest_admission_retention, bucket.blocked_until) {
            (Some(a), Some(b)) => a.max(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
            (None, None) => timestamp,
        };
    }

    /// Checks an existing budget without spending it or allocating a new key.
    pub(crate) fn check_available(&self, key: impl Into<Key>) -> Result<(), ApiError> {
        self.check_inner(key.into(), false)
    }

    fn check_inner(&self, key: Key, charge: bool) -> Result<(), ApiError> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| ApiError::InternalServerError)?;
        // Sample time under the lock so concurrent admissions stay ordered.
        self.admit(&mut state, key, Instant::now(), charge)
    }

    fn admit(
        &self,
        state: &mut TableState,
        key: Key,
        now: Instant,
        charge: bool,
    ) -> Result<(), ApiError> {
        if !charge && !state.buckets.contains_key(&key) {
            return Ok(());
        }
        let Policy {
            limit,
            window,
            cooldown,
            max_keys,
            evict_unblocked_on_full,
        } = self.policy;
        if !state.buckets.contains_key(&key) && state.buckets.len() >= max_keys {
            // Reclaim expired buckets via a rate-limited full sweep.
            let should_sweep = state
                .last_sweep
                .is_none_or(|last| now.saturating_duration_since(last) >= EXPIRY_SWEEP_INTERVAL);
            if should_sweep {
                state.buckets.retain(|_, bucket| bucket.retain_until > now);
                state.last_sweep = Some(now);
            }
            if state.buckets.len() >= max_keys {
                if !evict_unblocked_on_full {
                    return Err(ApiError::ServiceUnavailable);
                }
                // Never evict an actively blocked or at-limit bucket (that would
                // let a flood reset an active rate limit), but sample a bounded
                // slice of entries to evict the lowest-pressure unblocked bucket
                // in O(1) time without scanning the entire map under the mutex.
                let victim = state
                    .buckets
                    .iter()
                    .take(EVICTION_SAMPLE_LIMIT)
                    .filter_map(|(&existing_key, bucket)| {
                        if bucket.is_actively_blocked(now) {
                            return None;
                        }
                        let live = bucket.live_admissions(now, window);
                        if live >= limit {
                            return None;
                        }
                        Some((existing_key, live, bucket.retain_until))
                    })
                    .min_by_key(|&(_, live, retain_until)| (live, retain_until))
                    .map(|(existing_key, _, _)| existing_key);

                if let Some(victim_key) = victim {
                    state.buckets.remove(&victim_key);
                } else {
                    return Err(ApiError::ServiceUnavailable);
                }
            }
        }
        let bucket = state.buckets.entry(key).or_insert_with(|| Bucket {
            admitted: VecDeque::new(),
            blocked_until: None,
            retain_until: now,
        });
        if let Some(until) = bucket.blocked_until {
            if until > now {
                return Err(self.reject(until.duration_since(now)));
            }
            bucket.blocked_until = None;
        }
        while bucket
            .admitted
            .front()
            .is_some_and(|time| now.duration_since(*time) >= window)
        {
            bucket.admitted.pop_front();
        }
        if bucket.admitted.len() >= limit {
            // Rejections never move this deadline, so hammering a blocked key
            // cannot extend its block.
            let until = match cooldown {
                Some(cooldown) => now + cooldown,
                None => bucket
                    .admitted
                    .front()
                    .map_or(now + window, |oldest| *oldest + window),
            };
            bucket.blocked_until = Some(until);
            bucket.retain_until = bucket.retain_until.max(until);
            // The limiter name only: a key may identify an account or derive
            // from a secret.
            tracing::info!(limiter = self.name, "rate limit reached");
            return Err(self.reject(until.duration_since(now)));
        }
        if charge {
            bucket.admitted.push_back(now);
            bucket.retain_until = bucket.retain_until.max(now + window);
        }
        Ok(())
    }

    fn reject(&self, remaining: Duration) -> ApiError {
        // Integer Retry-After must never tell the caller to retry before expiry.
        let seconds = remaining.as_secs() + u64::from(remaining.subsec_nanos() != 0);
        (self.limited)(Duration::from_secs(seconds.max(1)))
    }
}

/// Every limit this service enforces. Add a field and its policy here, then
/// mount [`enforce_user`] on the route or call [`Limiter::check`] in the handler.
#[derive(Clone)]
pub(crate) struct RateLimits {
    /// Authenticated inference POSTs. One account shares one bucket across
    /// every inference route, keys and sessions.
    pub(crate) inference: Arc<Limiter>,
    /// Background traffic must never consume the chat allowance.
    pub(crate) model_catalog: Arc<Limiter>,
    pub(crate) remote: Arc<Limiter>,
    /// One process-wide budget for authenticated service callbacks, then
    /// one per verified device owner before consulting billing.
    pub(crate) relay_service: Arc<Limiter>,
    pub(crate) relay_account: Arc<Limiter>,
    pub(crate) tts: Arc<Limiter>,
    pub(crate) transcription: Arc<Limiter>,
    pub(crate) web: Arc<Limiter>,
    pub(crate) platform_public: Arc<Limiter>,
    pub(crate) platform_login: Arc<Limiter>,
    pub(crate) platform_requests: Arc<Limiter>,
    /// Password-reset emails, per targeted user account. This also caps how
    /// many reset codes can be live for one account.
    pub(crate) password_reset_request: Arc<Limiter>,
    /// Confirmation attempts against one user reset request, keyed by the
    /// account and that request's secret. Only the party that started a
    /// request holds its secret, so nobody else can spend its budget.
    pub(crate) password_reset_attempt: Arc<Limiter>,
    /// The same two limits for platform (developer) accounts.
    pub(crate) platform_password_reset_request: Arc<Limiter>,
    pub(crate) platform_password_reset_attempt: Arc<Limiter>,
    /// Per-TransportSession cap on `/register` to prevent single-session signup loops.
    pub(crate) register_session: Arc<Limiter>,
    /// Per-(project, normalized email) cap on `/register` to bound signup email delivery.
    pub(crate) register_email: Arc<Limiter>,
    /// Failed password login attempts per `(project, normalized email)` or
    /// `(project, guest id)`, reserved atomically before DB lookup so missing,
    /// OAuth-only, and password accounts behave identically.
    pub(crate) login_attempt: Arc<Limiter>,
    /// Failed current-password step-up attempts (`change_password`, recovery management).
    pub(crate) password_stepup: Arc<Limiter>,
    /// Passkey login challenges issued by `/login/v2` after a valid password,
    /// per account. Kept apart from `passkey_auth_challenge` so anyone who
    /// knows the password cannot lock the signed-in owner out of step-up.
    pub(crate) passkey_login_challenge: Arc<Limiter>,
    /// Authenticated passkey challenges (`step-up/start`, `register/start`)
    /// per signed-in account.
    pub(crate) passkey_auth_challenge: Arc<Limiter>,
    /// `/login/v2/passkey/finish` attempts per transport session and per
    /// account.
    pub(crate) passkey_login_assertion: Arc<Limiter>,
    /// Authenticated `step-up/finish` and `register/finish` attempts per
    /// signed-in account, reserved before the challenge is consumed.
    pub(crate) passkey_auth_assertion: Arc<Limiter>,
    /// Authenticated verification-email resend budget per account.
    pub(crate) verification_email: Arc<Limiter>,
    /// Authenticated account-deletion email request budget per account.
    pub(crate) account_deletion_request: Arc<Limiter>,
    /// Authenticated account-deletion confirmation budget per account.
    pub(crate) account_deletion_confirm: Arc<Limiter>,
    /// Authenticated recovery enroll/rotate/disable budget per account.
    pub(crate) recovery_management: Arc<Limiter>,
    /// Authenticated API-key creation budget per account.
    pub(crate) api_key_create: Arc<Limiter>,
    /// Authenticated conversation/instruction/project CRUD budget per account.
    pub(crate) storage_crud: Arc<Limiter>,
    /// Authenticated `/v1/responses/:id*` retrieval/delete/cancel budget per account.
    pub(crate) responses_read: Arc<Limiter>,
}

impl RateLimits {
    pub(crate) fn from_env() -> Result<Self, String> {
        let rpm = setting("INFERENCE_RATE_LIMIT_RPM", DEFAULT_INFERENCE_RPM, 1_000)?;
        let cooldown = setting(
            "INFERENCE_RATE_LIMIT_COOLDOWN_SECONDS",
            DEFAULT_INFERENCE_COOLDOWN_SECONDS,
            3_600,
        )?;
        Ok(Self::with_inference(
            rpm,
            Duration::from_secs(cooldown as u64),
        ))
    }

    fn with_inference(rpm: usize, cooldown: Duration) -> Self {
        let per_minute = |name, limit, max_keys| {
            Arc::new(Limiter::new(
                name,
                Policy {
                    limit,
                    window: Duration::from_secs(60),
                    cooldown: None,
                    max_keys,
                    evict_unblocked_on_full: true,
                },
            ))
        };
        let per_hour = |name, limit, max_keys| {
            Arc::new(Limiter::new(
                name,
                Policy {
                    limit,
                    window: Duration::from_secs(60 * 60),
                    cooldown: None,
                    max_keys,
                    evict_unblocked_on_full: true,
                },
            ))
        };
        Self {
            inference: Arc::new(
                Limiter::new(
                    "inference",
                    Policy {
                        limit: rpm,
                        window: INFERENCE_WINDOW,
                        cooldown: Some(cooldown),
                        max_keys: DEFAULT_MAX_KEYS,
                        evict_unblocked_on_full: true,
                    },
                )
                .with_limited_response(|retry_after| {
                    ApiError::InferenceRateLimited { retry_after }
                }),
            ),
            model_catalog: per_minute("model_catalog", 60, DEFAULT_MAX_KEYS),
            // Each of up to 64 devices can refresh its lease once per minute.
            remote: per_minute("remote", 180, DEFAULT_MAX_KEYS),
            relay_service: per_minute("relay_service", 1_200, 1),
            relay_account: per_minute("relay_account", 120, DEFAULT_MAX_KEYS),
            tts: per_minute("tts", 60, DEFAULT_MAX_KEYS),
            transcription: per_minute("transcription", 30, DEFAULT_MAX_KEYS),
            web: per_minute("web", 60, DEFAULT_MAX_KEYS),
            platform_public: per_minute("platform_public", 120, 1),
            platform_login: per_minute("platform_login", 20, DEFAULT_MAX_KEYS),
            platform_requests: per_minute("platform_requests", 120, DEFAULT_MAX_KEYS),
            password_reset_request: Arc::new(Limiter::new(
                "password_reset_request",
                PASSWORD_RESET_REQUEST_POLICY,
            )),
            password_reset_attempt: Arc::new(Limiter::new(
                "password_reset_attempt",
                PASSWORD_RESET_ATTEMPT_POLICY,
            )),
            platform_password_reset_request: Arc::new(Limiter::new(
                "platform_password_reset_request",
                PASSWORD_RESET_REQUEST_POLICY,
            )),
            platform_password_reset_attempt: Arc::new(Limiter::new(
                "platform_password_reset_attempt",
                PASSWORD_RESET_ATTEMPT_POLICY,
            )),
            register_session: Arc::new(Limiter::new(
                "register_session",
                Policy {
                    limit: 20,
                    window: Duration::from_secs(10 * 60),
                    cooldown: None,
                    max_keys: DEFAULT_MAX_KEYS,
                    evict_unblocked_on_full: true,
                },
            )),
            register_email: per_hour("register_email", 10, 50_000),
            login_attempt: Arc::new(Limiter::new("login_attempt", LOGIN_ATTEMPT_POLICY)),
            password_stepup: Arc::new(Limiter::new("password_stepup", PASSWORD_STEPUP_POLICY)),
            passkey_login_challenge: Arc::new(Limiter::new(
                "passkey_login_challenge",
                PASSKEY_CHALLENGE_POLICY,
            )),
            passkey_auth_challenge: Arc::new(Limiter::new(
                "passkey_auth_challenge",
                PASSKEY_CHALLENGE_POLICY,
            )),
            passkey_login_assertion: Arc::new(Limiter::new(
                "passkey_login_assertion",
                PASSKEY_LOGIN_ASSERTION_POLICY,
            )),
            passkey_auth_assertion: Arc::new(Limiter::new(
                "passkey_auth_assertion",
                PASSKEY_AUTH_ASSERTION_POLICY,
            )),
            verification_email: per_hour("verification_email", 5, DEFAULT_MAX_KEYS),
            account_deletion_request: per_hour("account_deletion_request", 5, DEFAULT_MAX_KEYS),
            account_deletion_confirm: Arc::new(Limiter::new(
                "account_deletion_confirm",
                ACCOUNT_DELETION_CONFIRM_POLICY,
            )),
            recovery_management: per_hour("recovery_management", 20, DEFAULT_MAX_KEYS),
            api_key_create: per_hour("api_key_create", 20, DEFAULT_MAX_KEYS),
            storage_crud: per_minute("storage_crud", 180, DEFAULT_MAX_KEYS),
            responses_read: per_minute("responses_read", 300, DEFAULT_MAX_KEYS),
        }
    }
}

impl Default for RateLimits {
    fn default() -> Self {
        Self::with_inference(
            DEFAULT_INFERENCE_RPM,
            Duration::from_secs(DEFAULT_INFERENCE_COOLDOWN_SECONDS as u64),
        )
    }
}

fn setting(name: &str, default: usize, maximum: usize) -> Result<usize, String> {
    match std::env::var(name) {
        Ok(value) => parse_setting(&value, maximum)
            .ok_or_else(|| format!("{name} must be an integer between 1 and {maximum}")),
        Err(std::env::VarError::NotPresent) => Ok(default),
        Err(_) => Err(format!("{name} must be valid Unicode")),
    }
}

fn parse_setting(value: &str, maximum: usize) -> Option<usize> {
    value
        .parse::<usize>()
        .ok()
        .filter(|value| (1..=maximum).contains(value))
}

/// Route layer for authenticated routes: charges the verified caller. Mount it
/// inside authentication and transport/body decoding, so a request counts only
/// once it is well formed and attributed, and before the handler can persist
/// anything or contact a provider.
pub(crate) async fn enforce_user(
    State(limiter): State<Arc<Limiter>>,
    Extension(user): Extension<User>,
    request: Request,
    next: Next,
) -> Response {
    match limiter.check(user.uuid) {
        Ok(()) => next.run(request).await,
        Err(error) => error.into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inference(rpm: usize, cooldown: Duration) -> Arc<Limiter> {
        RateLimits::with_inference(rpm, cooldown).inference
    }

    fn rolling(limit: usize, window: Duration, max_keys: usize) -> Limiter {
        Limiter::new(
            "test",
            Policy {
                limit,
                window,
                cooldown: None,
                max_keys,
                evict_unblocked_on_full: true,
            },
        )
    }

    fn check_at(limiter: &Limiter, key: impl Into<Key>, now: Instant) -> Result<(), ApiError> {
        limiter.admit(&mut limiter.state.lock().unwrap(), key.into(), now, true)
    }

    fn inference_retry_seconds(result: Result<(), ApiError>) -> u64 {
        match result {
            Err(ApiError::InferenceRateLimited { retry_after }) => retry_after.as_secs(),
            other => panic!("expected the inference rate limit, got {other:?}"),
        }
    }

    fn retry_seconds(result: Result<(), ApiError>) -> u64 {
        match result {
            Err(ApiError::RateLimited { retry_after }) => retry_after.as_secs(),
            other => panic!("expected the generic rate limit, got {other:?}"),
        }
    }

    #[test]
    fn inference_default_allows_200_then_cooldown_is_fixed_and_rounded_up() {
        let limiter = RateLimits::default().inference;
        let account = Uuid::new_v4();
        let now = Instant::now();
        for _ in 0..200 {
            check_at(&limiter, account, now).unwrap();
        }
        assert_eq!(
            inference_retry_seconds(check_at(&limiter, account, now)),
            60
        );
        assert_eq!(
            inference_retry_seconds(check_at(
                &limiter,
                account,
                now + Duration::from_millis(500)
            )),
            60
        );
        assert_eq!(
            inference_retry_seconds(check_at(&limiter, account, now + Duration::from_secs(59))),
            1
        );
        // Rejected requests did not extend the original deadline.
        check_at(&limiter, account, now + INFERENCE_WINDOW).unwrap();
    }

    #[test]
    fn rolling_window_does_not_reset_at_a_calendar_boundary() {
        let limiter = inference(2, INFERENCE_WINDOW);
        let account = Uuid::new_v4();
        let now = Instant::now();
        check_at(&limiter, account, now).unwrap();
        check_at(&limiter, account, now + Duration::from_secs(59)).unwrap();
        // Exactly 60 seconds removes just the first admission.
        check_at(&limiter, account, now + INFERENCE_WINDOW).unwrap();
        assert_eq!(
            inference_retry_seconds(check_at(&limiter, account, now + INFERENCE_WINDOW)),
            60
        );
    }

    #[test]
    fn without_a_cooldown_a_key_is_blocked_only_until_its_oldest_admission_expires() {
        let hour = Duration::from_secs(3_600);
        let limiter = rolling(2, hour, 16);
        let account = Uuid::new_v4();
        let now = Instant::now();
        check_at(&limiter, account, now).unwrap();
        check_at(&limiter, account, now + Duration::from_secs(600)).unwrap();
        assert_eq!(
            retry_seconds(check_at(&limiter, account, now + Duration::from_secs(900))),
            2_700
        );
        // Further rejections report the same deadline rather than moving it.
        assert_eq!(
            retry_seconds(check_at(
                &limiter,
                account,
                now + Duration::from_secs(3_599)
            )),
            1
        );
        // One slot frees when the first admission leaves the window; the
        // second admission still holds the other.
        check_at(&limiter, account, now + hour).unwrap();
        assert_eq!(retry_seconds(check_at(&limiter, account, now + hour)), 600);
    }

    #[test]
    fn keys_limiters_and_enclave_instances_are_independent() {
        let limits = RateLimits::with_inference(1, INFERENCE_WINDOW);
        let account = Uuid::new_v4();
        limits.inference.check(account).unwrap();
        assert_eq!(inference_retry_seconds(limits.inference.check(account)), 60);
        limits.inference.check(Uuid::new_v4()).unwrap();
        // The same account has a separate allowance for a separate purpose.
        limits
            .platform_password_reset_request
            .check(account)
            .unwrap();
        // Another process starts with its own state.
        RateLimits::default().inference.check(account).unwrap();
    }

    #[test]
    fn scoped_keys_separate_one_account_and_are_not_the_account_key() {
        let limiter = rolling(1, INFERENCE_WINDOW, 16);
        let account = Uuid::new_v4();
        let other_account = Uuid::new_v4();
        limiter.check(account).unwrap();
        limiter.check(Key::scoped(account, &[b"first"])).unwrap();
        limiter.check(Key::scoped(account, &[b"second"])).unwrap();
        limiter
            .check(Key::scoped(other_account, &[b"first"]))
            .unwrap();
        // Length prefixes keep different splits of the same bytes apart.
        limiter.check(Key::scoped(account, &[b"ab", b"c"])).unwrap();
        limiter.check(Key::scoped(account, &[b"a", b"bc"])).unwrap();
        limiter.check(Key::scoped(account, &[])).unwrap();

        assert_eq!(retry_seconds(limiter.check(account)), 60);
        assert_eq!(
            retry_seconds(limiter.check(Key::scoped(account, &[b"first"]))),
            60
        );
    }

    #[test]
    fn capacity_reclaims_expired_state_without_evicting_live_blocks() {
        let mut limiter = Limiter::new(
            "test",
            Policy {
                limit: 1,
                window: INFERENCE_WINDOW,
                cooldown: Some(INFERENCE_WINDOW),
                max_keys: 1,
                evict_unblocked_on_full: true,
            },
        );
        limiter.limited = |retry_after| ApiError::InferenceRateLimited { retry_after };
        let account = Uuid::new_v4();
        let another = Uuid::new_v4();
        let now = Instant::now();
        check_at(&limiter, account, now).unwrap();
        assert_eq!(
            inference_retry_seconds(check_at(&limiter, account, now + Duration::from_secs(30))),
            60
        );
        assert!(matches!(
            check_at(&limiter, another, now + INFERENCE_WINDOW),
            Err(ApiError::ServiceUnavailable)
        ));
        assert_eq!(
            inference_retry_seconds(check_at(&limiter, account, now + INFERENCE_WINDOW)),
            30
        );
        check_at(&limiter, another, now + Duration::from_secs(90)).unwrap();
        assert_eq!(limiter.state.lock().unwrap().buckets.len(), 1);
    }

    #[test]
    fn concurrent_requests_cannot_over_admit() {
        let limiter = RateLimits::default().inference;
        let account = Uuid::new_v4();
        let barrier = Arc::new(std::sync::Barrier::new(16));
        let handles: Vec<_> = (0..16)
            .map(|_| {
                let limiter = limiter.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    (0..20).filter(|_| limiter.check(account).is_ok()).count()
                })
            })
            .collect();
        assert_eq!(
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .sum::<usize>(),
            200
        );
        assert_eq!(
            limiter.state.lock().unwrap().buckets[&Key::account(account)]
                .admitted
                .len(),
            200
        );
    }

    #[test]
    fn invalid_configuration_cannot_disable_or_unbound_the_limiter() {
        for invalid in ["", "0", "-1", "1001", "garbage", "999999999999999999999999"] {
            assert_eq!(parse_setting(invalid, 1000), None);
        }
        assert_eq!(parse_setting("100", 1000), Some(100));
        assert_eq!(parse_setting("1000", 1000), Some(1000));
    }

    #[test]
    fn background_and_platform_limits_are_independent_of_inference() {
        let limits = RateLimits::with_inference(1, INFERENCE_WINDOW);
        let user = Uuid::new_v4();
        let now = Instant::now();
        for (limiter, limit) in [
            (&limits.model_catalog, 60),
            (&limits.remote, 180),
            (&limits.relay_account, 120),
            (&limits.tts, 60),
            (&limits.transcription, 30),
            (&limits.web, 60),
            (&limits.platform_login, 20),
            (&limits.platform_requests, 120),
        ] {
            for _ in 0..limit {
                check_at(limiter, user, now).unwrap();
            }
            assert_eq!(retry_seconds(check_at(limiter, user, now)), 60);
            check_at(limiter, Uuid::new_v4(), now).unwrap();
        }
        check_at(&limits.inference, user, now).unwrap();
        for (limiter, limit) in [
            (&limits.platform_public, 120),
            (&limits.relay_service, 1_200),
        ] {
            for _ in 0..limit {
                check_at(limiter, Uuid::nil(), now).unwrap();
            }
            assert_eq!(retry_seconds(check_at(limiter, Uuid::nil(), now)), 60);
        }
    }

    #[test]
    fn password_reset_budgets_match_the_request_lifetime() {
        let limits = RateLimits::default();
        let account = Uuid::new_v4();
        let now = Instant::now();

        for (requests, attempts) in [
            (
                &limits.password_reset_request,
                &limits.password_reset_attempt,
            ),
            (
                &limits.platform_password_reset_request,
                &limits.platform_password_reset_attempt,
            ),
        ] {
            for _ in 0..5 {
                check_at(requests, account, now).unwrap();
            }
            assert_eq!(retry_seconds(check_at(requests, account, now)), 3_600);

            // A request's attempts never refill while it can still be
            // completed.
            let request = Key::scoped(account, &[b"reset-secret-hash"]);
            for _ in 0..5 {
                check_at(attempts, request, now).unwrap();
            }
            let last_moment = now + PASSWORD_RESET_REQUEST_LIFETIME - Duration::from_secs(1);
            assert_eq!(retry_seconds(check_at(attempts, request, last_moment)), 1);
        }
    }

    #[test]
    fn checking_available_budget_does_not_spend_or_allocate_it() {
        let limiter = rolling(2, Duration::from_secs(60), 1);
        let key = Key::account(Uuid::new_v4());
        let now = Instant::now();
        for _ in 0..10 {
            limiter.check_available(key).unwrap();
        }
        assert!(limiter.state.lock().unwrap().buckets.is_empty());
        check_at(&limiter, key, now).unwrap();
        for _ in 0..10 {
            limiter.check_available(key).unwrap();
        }
        check_at(&limiter, key, now).unwrap();
        for _ in 0..2 {
            assert_eq!(
                retry_seconds(limiter.admit(&mut limiter.state.lock().unwrap(), key, now, false)),
                60
            );
        }
        limiter
            .admit(
                &mut limiter.state.lock().unwrap(),
                key,
                now + Duration::from_secs(60),
                false,
            )
            .unwrap();
        check_at(&limiter, key, now + Duration::from_secs(60)).unwrap();
    }

    #[test]
    fn capacity_evicts_lowest_pressure_unblocked_bucket_instead_of_global_503() {
        let limiter = rolling(5, INFERENCE_WINDOW, 3);
        let low_old = Uuid::new_v4();
        let low_newer = Uuid::new_v4();
        let busy = Uuid::new_v4();
        let newcomer = Uuid::new_v4();
        let now = Instant::now();

        // Fill all 3 slots with unblocked buckets of varying pressure/age.
        check_at(&limiter, low_old, now).unwrap();
        check_at(&limiter, low_newer, now + Duration::from_secs(1)).unwrap();
        for _ in 0..4 {
            check_at(&limiter, busy, now + Duration::from_secs(2)).unwrap();
        }

        // A new legitimate caller must be admitted by evicting `low_old`
        // (fewest admissions, earliest expiry) rather than returning 503.
        check_at(&limiter, newcomer, now + Duration::from_secs(3)).unwrap();
        let state = limiter.state.lock().unwrap();
        assert_eq!(state.buckets.len(), 3);
        assert!(!state.buckets.contains_key(&Key::account(low_old)));
        assert!(state.buckets.contains_key(&Key::account(low_newer)));
        assert!(state.buckets.contains_key(&Key::account(busy)));
        assert!(state.buckets.contains_key(&Key::account(newcomer)));
    }

    #[test]
    fn capacity_eviction_never_evicts_at_limit_or_blocked_buckets() {
        let limiter = rolling(2, INFERENCE_WINDOW, 2);
        let at_limit = Uuid::new_v4();
        let unblocked = Uuid::new_v4();
        let newcomer_a = Uuid::new_v4();
        let newcomer_b = Uuid::new_v4();
        let now = Instant::now();

        // `at_limit` reaches its cap (2/2) without yet receiving a 429;
        // `unblocked` has only 1/2.
        check_at(&limiter, at_limit, now).unwrap();
        check_at(&limiter, at_limit, now).unwrap();
        check_at(&limiter, unblocked, now + Duration::from_secs(1)).unwrap();

        // `newcomer_a` must evict `unblocked`, never `at_limit`.
        check_at(&limiter, newcomer_a, now + Duration::from_secs(2)).unwrap();
        assert_eq!(
            retry_seconds(check_at(&limiter, at_limit, now + Duration::from_secs(2))),
            58
        );

        // Once `newcomer_a` also reaches its cap, every slot is protected, so
        // `newcomer_b` fails closed with 503 rather than resetting a cap.
        check_at(&limiter, newcomer_a, now + Duration::from_secs(2)).unwrap();
        assert!(matches!(
            check_at(&limiter, newcomer_b, now + Duration::from_secs(3)),
            Err(ApiError::ServiceUnavailable)
        ));
    }

    #[test]
    fn password_reset_partially_spent_budgets_are_never_evicted() {
        let limits = RateLimits::default();
        for reset_limiter in [
            &limits.password_reset_request,
            &limits.password_reset_attempt,
            &limits.platform_password_reset_request,
            &limits.platform_password_reset_attempt,
        ] {
            assert!(!reset_limiter.policy.evict_unblocked_on_full);
        }
        assert!(limits.inference.policy.evict_unblocked_on_full);

        let strict = Limiter::new(
            "password_reset_test",
            Policy {
                limit: 5,
                window: PASSWORD_RESET_REQUEST_LIFETIME,
                cooldown: None,
                max_keys: 2,
                evict_unblocked_on_full: false,
            },
        );
        let victim = Key::scoped(Uuid::new_v4(), &[b"req-a"]);
        let other = Key::scoped(Uuid::new_v4(), &[b"req-b"]);
        let newcomer = Key::scoped(Uuid::new_v4(), &[b"req-c"]);
        let now = Instant::now();

        // Spend 4 of 5 attempts on `victim` and 1 of 5 on `other`.
        for _ in 0..4 {
            check_at(&strict, victim, now).unwrap();
        }
        check_at(&strict, other, now + Duration::from_secs(1)).unwrap();

        // Capacity pressure must fail closed rather than evicting partially
        // spent reset history.
        assert!(matches!(
            check_at(&strict, newcomer, now + Duration::from_secs(2)),
            Err(ApiError::ServiceUnavailable)
        ));

        // `victim` must have exactly 1 attempt remaining, not a refilled 5.
        check_at(&strict, victim, now + Duration::from_secs(3)).unwrap();
        assert!(matches!(
            check_at(&strict, victim, now + Duration::from_secs(4)),
            Err(ApiError::RateLimited { .. })
        ));
    }

    #[test]
    fn bounded_eviction_sample_admits_newcomers_without_evicting_blocked_keys() {
        let limiter = rolling(2, INFERENCE_WINDOW, 200);
        let now = Instant::now();

        // Fill 100 keys to their cap (protected) and 100 keys at 1/2 (evictable).
        let mut protected = Vec::new();
        for _ in 0..100 {
            let key = Uuid::new_v4();
            check_at(&limiter, key, now).unwrap();
            check_at(&limiter, key, now).unwrap();
            protected.push(key);
        }
        for _ in 0..100 {
            check_at(&limiter, Uuid::new_v4(), now).unwrap();
        }

        // Admit 20 newcomers under saturation without tripping 503.
        for i in 0..20 {
            check_at(&limiter, Uuid::new_v4(), now + Duration::from_millis(i)).unwrap();
        }
        assert_eq!(limiter.state.lock().unwrap().buckets.len(), 200);

        // Every protected key must still be blocked.
        for key in protected {
            assert!(matches!(
                check_at(&limiter, key, now + Duration::from_secs(1)),
                Err(ApiError::RateLimited { .. })
            ));
        }
    }

    #[test]
    fn auth_and_email_limiters_enforce_expected_policies_and_key_separation() {
        let limits = RateLimits::default();

        // Authenticated step-up and deletion-confirm security budgets never
        // evict partially spent buckets under capacity pressure.
        assert!(!limits.password_stepup.policy.evict_unblocked_on_full);
        assert!(
            !limits
                .account_deletion_confirm
                .policy
                .evict_unblocked_on_full
        );

        // Pre-lookup login throttling and operational email/signup limiters
        // evict lowest-pressure unblocked buckets so random-identifier floods
        // cannot cause global 503 lockouts while actively blocked targets stay
        // protected.
        assert!(limits.login_attempt.policy.evict_unblocked_on_full);
        assert!(limits.register_session.policy.evict_unblocked_on_full);
        assert!(limits.register_email.policy.evict_unblocked_on_full);
        assert!(limits.verification_email.policy.evict_unblocked_on_full);
        assert!(
            limits
                .account_deletion_request
                .policy
                .evict_unblocked_on_full
        );
        assert!(limits.recovery_management.policy.evict_unblocked_on_full);
        assert_eq!(limits.recovery_management.policy.limit, 20);
        assert!(limits.api_key_create.policy.evict_unblocked_on_full);
        assert!(limits.storage_crud.policy.evict_unblocked_on_full);
        assert_eq!(limits.storage_crud.policy.limit, 180);
        assert!(limits.responses_read.policy.evict_unblocked_on_full);
        assert_eq!(limits.responses_read.policy.limit, 300);

        // Domain separation between project emails and transport sessions.
        let email_p1 = Key::project_email(1, "alice@example.com");
        let email_p2 = Key::project_email(2, "alice@example.com");
        let email_other = Key::project_email(1, "bob@example.com");
        assert!(email_p1 != email_p2);
        assert!(email_p1 != email_other);

        let sid_a = crate::transport_v2::crypto::SessionId::from_bytes([1u8; 16]);
        let sid_b = crate::transport_v2::crypto::SessionId::from_bytes([2u8; 16]);
        assert!(Key::transport_session(sid_a) != Key::transport_session(sid_b));
    }

    #[test]
    fn settle_refunds_success_and_server_failures_but_keeps_rejected_proofs() {
        let limiter = rolling(10, Duration::from_secs(60), 10);
        let account = Uuid::new_v4();
        let refunded: [Result<(), ApiError>; 4] = [
            Ok(()),
            Err(ApiError::InternalServerError),
            Err(ApiError::ServiceUnavailable),
            Err(ApiError::TooManyRequests),
        ];
        for outcome in &refunded {
            limiter.reserve(account).unwrap().settle(outcome);
        }
        assert!(limiter.state.lock().unwrap().buckets.is_empty());

        let retained: [Result<(), ApiError>; 3] = [
            Err(ApiError::Unauthorized),
            Err(ApiError::BadRequest),
            Err(ApiError::Conflict),
        ];
        for outcome in &retained {
            limiter.reserve(account).unwrap().settle(outcome);
        }
        let live = limiter.state.lock().unwrap().buckets[&Key::account(account)]
            .admitted
            .len();
        assert_eq!(live, retained.len());
    }

    #[test]
    fn reserve_is_atomic_refunds_on_release_and_retains_on_drop() {
        let limiter = Limiter::new(
            "reserve_test",
            Policy {
                limit: 3,
                window: Duration::from_secs(60),
                cooldown: None,
                max_keys: 2,
                evict_unblocked_on_full: false,
            },
        );
        let account = Uuid::new_v4();

        // Successful release removes the bucket completely (zero footprint).
        let ok_res = limiter.reserve(account).unwrap();
        ok_res.release();
        assert!(limiter.state.lock().unwrap().buckets.is_empty());

        // Dropped reservations (wrong password or cancelled future) retain
        // their consumed slots; concurrent reservations cannot exceed `limit`.
        let r1 = limiter.reserve(account).unwrap();
        let r2 = limiter.reserve(account).unwrap();
        let r3 = limiter.reserve(account).unwrap();
        assert!(matches!(
            limiter.reserve(account),
            Err(ApiError::RateLimited { .. })
        ));

        // Releasing an in-flight valid reservation drops live count back below
        // `limit` and clears the momentary rolling-window block.
        r3.release();
        let r3_retry = limiter.reserve(account).unwrap();
        drop(r1);
        drop(r2);
        drop(r3_retry);
        assert!(matches!(
            limiter.reserve(account),
            Err(ApiError::RateLimited { .. })
        ));

        // Non-evicting limiter fails closed with 503 when saturated rather
        // than running unmetered.
        let second = Uuid::new_v4();
        let third = Uuid::new_v4();
        let _r_second = limiter.reserve(second).unwrap();
        assert!(matches!(
            limiter.reserve(third),
            Err(ApiError::ServiceUnavailable)
        ));
    }
}
