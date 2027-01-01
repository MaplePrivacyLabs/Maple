use crate::auth_sessions::PasskeySessionAttribution;
use crate::auth_sessions::{RevocationReason, SessionCategory};
use crate::client_app::ClientApp;
use crate::models::auth_sessions::{RevokeSessionOutcome, UserSessionIssuanceGuard};
use crate::models::user_passkeys::UserPasskeyError;
use crate::passkeys::{
    backup_eligible_is_unchanged, prepare_authentication_credentials, sign_count_is_monotonic,
    ChallengeStoreError, PendingLoginChallenge, PendingPasskeyChallenge, WebAuthnConfig,
};
use crate::seed_wrapping::{
    compute_password_passkey_auth_binding, decrypt_seed_v1, passkey_credential_lookup_hash,
    CredentialKind as SeedCredentialKind, PasswordPasskeyFacts, SEED_WRAP_VERSION_V1,
};
use crate::transport_v2::account::{AccountAuth, AccountDiagnostic};
use crate::transport_v2::envelope::{Credential, CredentialKind};
use crate::web::encryption_middleware::TransportSession;
use crate::web::password_policy::validate_password;
use crate::web::rate_limit::Key;
use crate::{
    db::{DBError, PasskeyAssertionCommit, PasskeyAssertionPurpose},
    email::{send_hello_email, send_verification_email},
    jwt::{
        issue_durable_user_tokens, prepare_durable_user_session, sign_durable_user_tokens,
        AuthContext, AuthMethod, NewToken, TokenType, TRANSPORT_V2_USER_REFRESH,
    },
    models::email_verification::NewEmailVerification,
};
use crate::{
    web::encryption_middleware::{decrypt_request, encrypt_response, Decrypted},
    Error,
};
use crate::{AccountPasskeyState, User};
use crate::{ApiError, AppState};
use crate::{PasswordResetV2Outcome, RecoveryResetMode};
use axum::{
    body::{Body, HttpBody},
    extract::{Path, State},
    http::{HeaderMap, Request},
    middleware::{from_fn, from_fn_with_state, Next},
    response::Response,
    routing::{get, post},
    Extension, Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::sync::Arc;
use subtle::ConstantTimeEq;
use tokio::spawn;
use tracing::{error, info};
use uuid::Uuid;
use webauthn_rs_core::proto::{PublicKeyCredential, PublicKeyCredentialRequestOptions};

#[derive(Deserialize, Clone)]
pub struct PasswordResetRequestPayload {
    email: String,
    hashed_secret: String,
    client_id: Uuid,
}

#[derive(Deserialize, Clone)]
pub struct PasswordResetConfirmPayload {
    email: String,
    alphanumeric_code: String,
    plaintext_secret: String,
    new_password: String,
    client_id: Uuid,
    /// Presence marker for recovery material on the legacy destructive
    /// endpoint. Absent (the old-client shape) deserializes to `None`; the
    /// handler rejects any presence — a value or an explicit `null` — before
    /// any database work, so recovery resets can never reach the one-shot
    /// destructive flow.
    #[serde(default, deserialize_with = "deserialize_recovery_code_presence")]
    recovery_code: Option<Option<String>>,
}

/// Distinguishes an absent field from a present one while deserializing the
/// legacy confirm `recovery_code`: absent → `None`, an explicit `null` →
/// `Some(None)`, a value → `Some(Some(value))`. The handler rejects every
/// present form, so a confused client cannot submit recovery material and
/// silently receive a destructive reset.
fn deserialize_recovery_code_presence<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// The existing email reset proof for v2 reset routes: the emailed
/// alphanumeric code, the client reset secret established at reset-request
/// time, and the coordinates (email, client_id) that scope the account.
/// Reused unchanged by the read-only options route and the completion route.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordResetV2Proof {
    pub email: String,
    pub alphanumeric_code: String,
    pub plaintext_secret: String,
    pub client_id: Uuid,
}

#[derive(Deserialize, Clone)]
pub struct PasswordResetV2OptionsRequest {
    pub proof: PasswordResetV2Proof,
}

#[derive(Serialize)]
pub struct PasswordResetV2OptionsResponse {
    pub recovery_enrolled: bool,
    pub passkeys_enrolled: bool,
    pub destructive_reset_available: bool,
}

/// Preserve and RecoverPasskeys keep the enrolled seed using the recovery
/// code. Destructive discards the encrypted credentials and requires explicit
/// acknowledgment of data loss.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum CompletePasswordResetMode {
    Preserve { recovery_code: String },
    RecoverPasskeys { recovery_code: String },
    Destructive { acknowledge_data_loss: bool },
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct CompletePasswordResetV2Request {
    pub proof: PasswordResetV2Proof,
    pub new_password: String,
    pub mode: CompletePasswordResetMode,
    /// Set by clients that handle a reset completing without tokens. Clients
    /// predating passkey 2FA omit it, and a reset that would sign them out
    /// without tokens is refused with an upgrade-required error instead.
    #[serde(default)]
    pub allow_tokenless_completion: bool,
}

#[derive(Serialize)]
pub struct CompletePasswordResetV2Response {
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(skip_serializing_if = "is_false")]
    pub passkey_login_required: bool,
    /// The reset account, so clients can tell whether the account they hold
    /// locally is the one whose sessions the reset revoked.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<Uuid>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Deserialize, Clone)]
pub struct Credentials {
    pub email: Option<String>,
    pub id: Option<Uuid>,
    pub password: String,
    pub client_id: Uuid,
}

#[derive(Deserialize, Clone)]
pub struct RegisterCredentials {
    pub name: Option<String>,
    pub email: Option<String>,
    pub password: String,
    pub client_id: Uuid,
}

pub fn router(app_state: Arc<AppState>) -> Router<()> {
    Router::new()
        .route(
            "/login",
            post(login).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<Credentials>,
            )),
        )
        .route(
            "/login/v2",
            post(login_v2).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<Credentials>,
            )),
        )
        .route(
            "/login/v2/passkey/finish",
            post(login_v2_passkey_finish).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasskeyLoginFinishRequest>,
            )),
        )
        .route(
            "/register",
            post(register).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<RegisterCredentials>,
            )),
        )
        .route(
            "/logout",
            post(logout).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<LogoutRequest>,
            )),
        )
        .route(
            "/refresh",
            post(refresh_token).layer(from_fn(prepare_refresh_request)),
        )
        .route(
            "/verify-email/:code",
            get(verify_email).layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/password-reset/request",
            post(password_reset_request).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasswordResetRequestPayload>,
            )),
        )
        .route(
            "/password-reset/confirm",
            post(password_reset_confirm).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasswordResetConfirmPayload>,
            )),
        )
        .merge(password_reset_v2_router(app_state.clone()))
        .with_state(app_state)
}

/// The recovery-aware password-reset sub-router. The state is intentionally
/// kept so `router()` erases it once with `.with_state`.
fn password_reset_v2_router(app_state: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/password-reset/v2/options",
            post(password_reset_v2_options).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasswordResetV2OptionsRequest>,
            )),
        )
        .route(
            "/password-reset/v2/complete",
            post(password_reset_v2_complete).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<CompletePasswordResetV2Request>,
            )),
        )
}

#[derive(Serialize)]
pub struct AuthResponse {
    pub id: Uuid,
    pub email: Option<String>,
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LoginV2Response {
    Authenticated {
        id: Uuid,
        email: Option<String>,
        access_token: String,
        refresh_token: String,
    },
    PasskeyRequired {
        challenge_id: String,
        public_key_options: PublicKeyCredentialRequestOptions,
    },
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyLoginFinishRequest {
    pub challenge_id: String,
    pub credential: PublicKeyCredential,
}

#[derive(Clone)]
pub struct RefreshRequest {
    refresh_token: String,
}

impl std::fmt::Debug for RefreshRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshRequest")
            .field("refresh_token", &"[redacted]")
            .finish()
    }
}

#[derive(Serialize)]
pub struct RefreshResponse {
    access_token: String,
    refresh_token: String,
}

/// Takes the refresh token from the request envelope's resumption credential.
/// A refresh request has no logical body.
async fn prepare_refresh_request(
    mut request: Request<Body>,
    next: Next,
) -> Result<Response, ApiError> {
    if request.extensions().get::<TransportSession>().is_none()
        || request.body().size_hint().exact() != Some(0)
    {
        return Err(ApiError::BadRequest);
    }
    let refresh_token = request
        .extensions()
        .get::<Credential>()
        .filter(|credential| credential.kind() == CredentialKind::Resumption)
        .map(|credential| credential.value().to_string())
        .ok_or(ApiError::InvalidJwt)?;
    request
        .extensions_mut()
        .insert(RefreshRequest { refresh_token });
    Ok(next.run(request).await)
}

// Note: legacy SDK callers may also send optional `push_device_id`, which
// serde ignores cleanly (push devices unregister via their dedicated route).
#[derive(Deserialize, Clone)]
pub struct LogoutRequest {
    #[serde(default)]
    pub refresh_token: Option<String>,
}

impl std::fmt::Debug for LogoutRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogoutRequest")
            .field("refresh_token", &"[redacted]")
            .finish()
    }
}

pub async fn login(
    account: AccountDiagnostic,
    State(data): State<Arc<AppState>>,
    headers: HeaderMap,
    Decrypted(creds): Decrypted<Credentials>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let client_app = ClientApp::from_headers(&headers).map(|app| app.as_str().to_owned());
    let auth_response = login_internal(data.clone(), creds, client_app, account).await?;
    let result = encrypt_response(&data, &session_id, &auth_response).await;
    result
}

/// A resolved login target with its `login_attempt` slot still held. Call
/// `reservation.release()` once authentication succeeds or fails with a
/// non-auth infrastructure error; every auth-shaped rejection keeps the slot
/// so concurrent guesses cannot race past the attempt budget.
struct ReservedLoginAccount<'a> {
    user: User,
    reservation: crate::web::rate_limit::AdmissionReservation<'a>,
}

/// Resolves the login target shared by `/login` and `/login/v2`: reserves the
/// `login_attempt` slot before any database lookup, finds the account by the
/// exact caller-spelled email (with a trimmed fallback so legacy accounts
/// stored with surrounding whitespace stay reachable), and routes missing,
/// OAuth-only, and cross-project targets through the same dummy-password
/// verification so every rejection is indistinguishable in timing and
/// response shape.
async fn resolve_login_account<'a>(
    data: &'a AppState,
    creds: &Credentials,
    project_id: i32,
) -> Result<ReservedLoginAccount<'a>, ApiError> {
    let login_key = match (&creds.email, &creds.id) {
        (Some(raw_email), _) => {
            let normalized = raw_email.trim().to_ascii_lowercase();
            crate::web::rate_limit::Key::project_email(project_id, &normalized)
        }
        (None, Some(id)) => {
            crate::web::rate_limit::Key::scoped(*id, &[b"guest-login", &project_id.to_be_bytes()])
        }
        (None, None) => {
            error!("Neither email nor ID provided for login");
            return Err(ApiError::InvalidUsernameOrPassword);
        }
    };
    let reservation = data.rate_limits.login_attempt.reserve(login_key)?;

    let user = match (&creds.email, &creds.id) {
        (Some(raw_email), _) => match data.db.get_user_by_email(raw_email.clone(), project_id) {
            Ok(user) => user,
            Err(DBError::UserNotFound) => {
                let trimmed = raw_email.trim();
                if trimmed == raw_email.as_str() {
                    return dummy_reject(creds.password.clone(), reservation).await;
                }
                match data.db.get_user_by_email(trimmed.to_string(), project_id) {
                    Ok(user) => user,
                    Err(DBError::UserNotFound) => {
                        return dummy_reject(creds.password.clone(), reservation).await;
                    }
                    Err(e) => {
                        reservation.release();
                        error!("Error fetching user by email: {:?}", e);
                        return Err(ApiError::InternalServerError);
                    }
                }
            }
            Err(e) => {
                reservation.release();
                error!("Error fetching user by email: {:?}", e);
                return Err(ApiError::InternalServerError);
            }
        },
        // Only guest accounts may sign in by ID, and only inside their own
        // project; every other ID attempt is indistinguishable from a wrong
        // password.
        (None, Some(id)) => match data.db.get_user_by_uuid(*id) {
            Ok(user) if user.is_guest() && user.project_id == project_id => user,
            Ok(_) => {
                return dummy_reject(creds.password.clone(), reservation).await;
            }
            Err(DBError::UserNotFound) => {
                return dummy_reject(creds.password.clone(), reservation).await;
            }
            Err(e) => {
                reservation.release();
                error!("Error fetching user by ID: {:?}", e);
                return Err(ApiError::InternalServerError);
            }
        },
        (None, None) => unreachable!("checked before reserving login_attempt"),
    };

    // OAuth-only accounts have no password verifier to compare against, but
    // still pay the dummy hash so the response stays indistinguishable.
    if user.password_enc.is_none() {
        return dummy_reject(creds.password.clone(), reservation).await;
    }

    Ok(ReservedLoginAccount { user, reservation })
}

/// Rejects a login attempt the way a wrong password does: the dummy hash
/// runs first so timing matches, the reserved slot is kept for a plain
/// rejection, and only infrastructure failures refund it.
async fn dummy_reject<T>(
    password: String,
    reservation: crate::web::rate_limit::AdmissionReservation<'_>,
) -> Result<T, ApiError> {
    match crate::verify_dummy_password(password).await {
        Ok(()) => Err(ApiError::InvalidUsernameOrPassword),
        Err(Error::PasswordHashBusy) => {
            reservation.release();
            Err(ApiError::ServiceUnavailable)
        }
        Err(e) => {
            error!("Error running dummy password verification: {:?}", e);
            reservation.release();
            Err(ApiError::InternalServerError)
        }
    }
}

async fn login_internal(
    data: Arc<AppState>,
    creds: Credentials,
    client_app: Option<String>,
    account: AccountDiagnostic,
) -> Result<AuthResponse, ApiError> {
    // First get the project by client_id and verify it's active
    let project = data
        .get_org_project_by_client_id(creds.client_id)
        .map_err(|_| ApiError::BadRequest)?;

    let ReservedLoginAccount { user, reservation } =
        resolve_login_account(&data, &creds, project.id).await?;

    // Proceed with password authentication against the matched stored account.
    match data
        .authenticate_user(
            user.email.clone(),
            Some(user.uuid),
            creds.password,
            project.id,
        )
        .await
    {
        Ok(Some(authenticated_user)) => {
            reservation.release();
            let (_session_id, access_token, refresh_token) = issue_durable_user_tokens(
                &authenticated_user.user,
                &authenticated_user.auth_context,
                &data,
                client_app,
                UserSessionIssuanceGuard::None,
            )?;
            account.authenticated(&authenticated_user.user, AccountAuth::Password);
            let auth_response = AuthResponse {
                id: authenticated_user.user.get_id(),
                email: authenticated_user.user.get_email().map(|s| s.to_string()),
                access_token: access_token.token,
                refresh_token: refresh_token.token,
            };
            Ok(auth_response)
        }
        Ok(None) => {
            error!("Invalid password attempt");
            Err(ApiError::InvalidUsernameOrPassword)
        }
        Err(Error::Passkey2faRequired) => {
            reservation.release();
            Err(ApiError::Passkey2faRequired)
        }
        Err(Error::PasswordHashBusy) => {
            reservation.release();
            Err(ApiError::ServiceUnavailable)
        }
        Err(e) => {
            reservation.release();
            error!("Error authenticating user: {:?}", e);
            Err(ApiError::InternalServerError)
        }
    }
}

pub async fn login_v2(
    account: AccountDiagnostic,
    State(data): State<Arc<AppState>>,
    headers: HeaderMap,
    Decrypted(creds): Decrypted<Credentials>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let client_app = ClientApp::from_headers(&headers).map(|app| app.as_str().to_owned());
    let response = login_v2_internal(data.clone(), creds, client_app, &session_id, account).await?;
    encrypt_response(&data, &session_id, &response).await
}

async fn login_v2_internal(
    data: Arc<AppState>,
    creds: Credentials,
    client_app: Option<String>,
    session_id: &TransportSession,
    account: AccountDiagnostic,
) -> Result<LoginV2Response, ApiError> {
    let project = data
        .get_org_project_by_client_id(creds.client_id)
        .map_err(|_| ApiError::BadRequest)?;

    let ReservedLoginAccount { user, reservation } =
        resolve_login_account(&data, &creds, project.id).await?;

    let snapshot = match data.verify_user_password(&user, creds.password).await {
        Ok(Some(snapshot)) => snapshot,
        Ok(None) => return Err(ApiError::InvalidUsernameOrPassword),
        Err(Error::PasswordHashBusy) => {
            reservation.release();
            return Err(ApiError::ServiceUnavailable);
        }
        Err(e) => {
            reservation.release();
            error!("Error verifying password on login/v2: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    };

    let passkey_state = match data.inspect_account_passkey_state(&user) {
        Ok(state) => state,
        Err(e) => {
            reservation.release();
            error!("Passkey state integrity error on login/v2: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    };

    match passkey_state {
        AccountPasskeyState::Disabled => {
            let auth_context = match data.password_auth_context_for_user(&user, &snapshot.verifier)
            {
                Ok(context) => context,
                Err(e) => {
                    reservation.release();
                    error!("Failed to build password auth context: {:?}", e);
                    return Err(ApiError::InternalServerError);
                }
            };
            if let Err(e) = data.verify_seed_wrap_for_auth_context(&user, &auth_context) {
                reservation.release();
                error!(
                    "Password seed wrap verification failed on login/v2: {:?}",
                    e
                );
                return Err(ApiError::InternalServerError);
            }
            reservation.release();
            let (_sid, access_token, refresh_token) = issue_durable_user_tokens(
                &user,
                &auth_context,
                &data,
                client_app,
                UserSessionIssuanceGuard::None,
            )?;
            account.authenticated(&user, AccountAuth::Password);
            Ok(LoginV2Response::Authenticated {
                id: user.get_id(),
                email: user.get_email().map(|s| s.to_string()),
                access_token: access_token.token,
                refresh_token: refresh_token.token,
            })
        }
        AccountPasskeyState::Enabled { passkeys } => {
            reservation.release();
            let webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
            data.rate_limits.passkey_login_challenge.check(user.uuid)?;

            let prepared = prepare_authentication_credentials(&passkeys, webauthn.rp_id())
                .map_err(|_| {
                    error!("Stored passkey metadata failed validation on login/v2");
                    ApiError::InternalServerError
                })?;

            let (public_key_options, authentication_state) = webauthn
                .start_authentication(prepared.credentials)
                .map_err(|e| {
                    error!("Failed to start WebAuthn login challenge: {:?}", e);
                    ApiError::InternalServerError
                })?;

            let challenge_id = data
                .passkey_challenges()
                .insert(
                    session_id.session_id(),
                    PendingPasskeyChallenge::Login(Box::new(PendingLoginChallenge {
                        user_id: user.uuid,
                        project_id: user.project_id,
                        verified_password_verifier: snapshot.verifier,
                        expected_password_enc: snapshot.password_enc,
                        authentication_state,
                        verified_public_keys: prepared.verified_public_keys,
                    })),
                )
                .map_err(|err| match err {
                    ChallengeStoreError::UserCapacityReached
                    | ChallengeStoreError::GlobalCapacityReached => ApiError::TooManyRequests,
                    ChallengeStoreError::LockPoisoned => ApiError::InternalServerError,
                })?;

            Ok(LoginV2Response::PasskeyRequired {
                challenge_id,
                public_key_options,
            })
        }
    }
}

pub async fn login_v2_passkey_finish(
    diagnostic: AccountDiagnostic,
    State(data): State<Arc<AppState>>,
    headers: HeaderMap,
    Decrypted(request): Decrypted<PasskeyLoginFinishRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
    let limiter = &data.rate_limits.passkey_login_assertion;

    // Both budgets are charged before the challenge is consumed, so a
    // throttled attempt leaves the challenge for a retry.
    limiter.check(Key::transport_session(session_id.session_id()))?;
    let account = data
        .passkey_challenges()
        .login_challenge_account(&request.challenge_id, session_id.session_id())
        .ok_or(ApiError::Unauthorized)?;
    let account_reservation = limiter.reserve(Key::account(account))?;

    let outcome = complete_passkey_login(&data, webauthn, &headers, request, &session_id).await;
    account_reservation.settle(&outcome);
    let (user, auth_response) = outcome?;
    diagnostic.authenticated(&user, AccountAuth::PasswordPasskey);
    encrypt_response(&data, &session_id, &auth_response).await
}

/// Verifies a login assertion and issues the session. The caller settles the
/// account's attempt reservation from the result.
async fn complete_passkey_login(
    data: &Arc<AppState>,
    webauthn: &WebAuthnConfig,
    headers: &HeaderMap,
    request: PasskeyLoginFinishRequest,
    session_id: &TransportSession,
) -> Result<(User, AuthResponse), ApiError> {
    let pending = data
        .passkey_challenges()
        .consume_login(&request.challenge_id, session_id.session_id())
        .ok_or(ApiError::Unauthorized)?;

    let auth_result = webauthn
        .finish_authentication(&request.credential, &pending.authentication_state)
        .map_err(|_| ApiError::Unauthorized)?;

    if let Some(user_handle) = request.credential.response.user_handle.as_deref() {
        if !user_handle.is_empty() && user_handle != pending.user_id.as_bytes() {
            return Err(ApiError::Unauthorized);
        }
    }

    let verified_canonical_public_key = pending
        .verified_public_keys
        .get(auth_result.cred_id())
        .ok_or(ApiError::Unauthorized)?;

    let user = match data.db.get_user_by_uuid(pending.user_id) {
        Ok(user) => user,
        Err(DBError::UserNotFound) => return Err(ApiError::Unauthorized),
        Err(other) => {
            error!(
                "Failed to load account on passkey login finish: {:?}",
                other
            );
            return Err(ApiError::InternalServerError);
        }
    };

    if user.project_id != pending.project_id
        || user.password_enc.as_deref() != Some(pending.expected_password_enc.as_slice())
    {
        return Err(ApiError::Unauthorized);
    }

    let passkeys = match data.inspect_account_passkey_state(&user) {
        Ok(AccountPasskeyState::Enabled { passkeys }) => passkeys,
        Ok(AccountPasskeyState::Disabled) => return Err(ApiError::Unauthorized),
        Err(e) => {
            error!(
                "Passkey state integrity error on passkey login finish: {:?}",
                e
            );
            return Err(ApiError::InternalServerError);
        }
    };

    let matched_passkey = passkeys
        .iter()
        .find(|pk| {
            pk.credential_id.as_slice() == auth_result.cred_id().as_slice()
                && pk.rp_id == webauthn.rp_id()
        })
        .ok_or(ApiError::Unauthorized)?;

    if matched_passkey.public_key_data != *verified_canonical_public_key {
        return Err(ApiError::Unauthorized);
    }

    let stored_sign_count =
        u32::try_from(matched_passkey.sign_count).map_err(|_| ApiError::InternalServerError)?;
    if !sign_count_is_monotonic(stored_sign_count, auth_result.counter())
        || !backup_eligible_is_unchanged(
            matched_passkey.backup_eligible,
            auth_result.backup_eligible(),
        )
    {
        return Err(ApiError::Unauthorized);
    }

    let (login_identifier_kind, normalized_login_identifier) =
        AppState::password_login_identifier_for_user(&user);
    let facts = PasswordPasskeyFacts {
        login_identifier_kind,
        normalized_login_identifier: &normalized_login_identifier,
        decrypted_password_verifier: &pending.verified_password_verifier,
        rp_id: webauthn.rp_id(),
        credential_id: auth_result.cred_id(),
        canonical_public_key: verified_canonical_public_key,
    };

    let auth_binding = compute_password_passkey_auth_binding(
        &data.enclave_key,
        user.project_id,
        user.uuid,
        &facts,
    )
    .map_err(|_| ApiError::InternalServerError)?;
    let lookup_hash = passkey_credential_lookup_hash(
        &data.enclave_key,
        user.project_id,
        user.uuid,
        webauthn.rp_id(),
        auth_result.cred_id(),
    )
    .map_err(|_| ApiError::InternalServerError)?;

    let seed_wrap = match data.db.get_user_seed_wrapping_by_credential(
        user.uuid,
        SeedCredentialKind::PasswordPasskey.as_str(),
        lookup_hash.as_bytes(),
        SEED_WRAP_VERSION_V1,
    ) {
        Ok(Some(wrap)) => wrap,
        Ok(None) => return Err(ApiError::Unauthorized),
        Err(e) => {
            error!("Failed to load password_passkey wrap: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    };

    // Unwrap and authenticate the composite seed wrap BEFORE mutating any
    // passkey usage metadata (sign_count, backup_state, last_used_at).
    let _verified_seed = zeroize::Zeroizing::new(
        decrypt_seed_v1(
            &data.enclave_key,
            &seed_wrap.seed_enc,
            user.uuid,
            user.project_id,
            SeedCredentialKind::PasswordPasskey,
            &auth_binding,
        )
        .map_err(|_| ApiError::Unauthorized)?,
    );

    let auth_context = AuthContext::new(
        AuthMethod::PasswordPasskey,
        user.project_id,
        *auth_binding.as_bytes(),
    );
    let client_app = ClientApp::from_headers(headers).map(|app| app.as_str().to_owned());
    let session = prepare_durable_user_session(
        &user,
        &auth_context,
        data,
        client_app,
        Some(PasskeySessionAttribution::new(
            matched_passkey.id,
            *lookup_hash.as_bytes(),
        )),
    )?;

    // Usage metadata and the new session commit together under the user lock,
    // so a password change, key deletion, or reset that commits first rejects
    // the login without leaving a session or an advanced counter behind.
    data.db
        .commit_passkey_assertion_atomic(
            PasskeyAssertionCommit {
                user_id: user.uuid,
                project_id: user.project_id,
                expected_password_enc: &pending.expected_password_enc,
                passkey_id: matched_passkey.id,
                credential_lookup_hash: lookup_hash.as_bytes(),
                sign_count: auth_result.counter(),
                asserted_backup_eligible: auth_result.backup_eligible(),
                backup_state: auth_result.backup_state(),
            },
            PasskeyAssertionPurpose::Login {
                new_session: &session.row,
            },
            &data.app_mode.to_string(),
            &data.enclave_key,
            session.approved_at,
        )
        .map_err(map_passkey_login_commit_error)?;
    let (_sid, access_token, refresh_token) =
        sign_durable_user_tokens(&user, &auth_context, data, &session)?;

    let auth_response = AuthResponse {
        id: user.get_id(),
        email: user.get_email().map(|s| s.to_string()),
        access_token: access_token.token,
        refresh_token: refresh_token.token,
    };
    Ok((user, auth_response))
}

fn map_passkey_login_commit_error(err: DBError) -> ApiError {
    if err.is_retryable_conflict() {
        return ApiError::Conflict;
    }
    match err {
        DBError::StaleCredentialState
        | DBError::InvalidSessionState
        | DBError::UserNotFound
        | DBError::UserPasskeyError(
            UserPasskeyError::SignCountNotMonotonic
            | UserPasskeyError::BackupEligibleChanged
            | UserPasskeyError::NotFound,
        ) => ApiError::Unauthorized,
        DBError::AuthSessionCapacity => ApiError::TooManyRequests,
        other => {
            error!("Failed to commit passkey login: {:?}", other);
            ApiError::InternalServerError
        }
    }
}

pub async fn logout(
    account: AccountDiagnostic,
    State(data): State<Arc<AppState>>,
    credential: Option<Extension<Credential>>,
    Decrypted(logout_request): Decrypted<LogoutRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    info!("Logout request received");

    let envelope_token = match credential {
        Some(Extension(cred)) if cred.kind() == CredentialKind::Resumption => {
            Some(cred.value().to_owned())
        }
        Some(_) => return Err(ApiError::InvalidJwt),
        None => None,
    };
    let token = match (envelope_token, logout_request.refresh_token) {
        (Some(env_tok), Some(body_tok)) => {
            if env_tok.len() != body_tok.len()
                || !bool::from(env_tok.as_bytes().ct_eq(body_tok.as_bytes()))
            {
                return Err(ApiError::BadRequest);
            }
            env_tok
        }
        (Some(env_tok), None) => env_tok,
        (None, Some(body_tok)) => body_tok,
        (None, None) => return Err(ApiError::InvalidJwt),
    };

    let (claims, _issued_at) =
        crate::jwt::validate_token_with_iat(&token, &data, TRANSPORT_V2_USER_REFRESH)?;
    let user_id = Uuid::parse_str(&claims.sub).map_err(|_| ApiError::InvalidJwt)?;
    let user = data.auth_user(user_id)?;
    let auth_context = AuthContext::from_claims(&claims)?;
    if user.project_id != auth_context.project_id {
        return Err(ApiError::InvalidJwt);
    }
    data.verify_seed_wrap_for_auth_context(&user, &auth_context)
        .map_err(crate::hosted::session_error)?;

    if let Some(ref sid_str) = claims.session_id {
        let sid = Uuid::parse_str(sid_str).map_err(|_| ApiError::InvalidJwt)?;
        if sid.is_nil() || sid.to_string() != *sid_str {
            return Err(ApiError::InvalidJwt);
        }
        let now = Utc::now().timestamp();
        let deployment = data.app_mode.to_string();
        let worker = data.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            worker.db.revoke_auth_session(
                sid,
                user.uuid,
                user.project_id,
                &deployment,
                &worker.enclave_key,
                SessionCategory::User,
                RevocationReason::Logout,
                now,
            )
        })
        .await
        .map_err(|_| ApiError::InternalServerError)?
        .map_err(|err| match err {
            DBError::InvalidSessionState => ApiError::InvalidJwt,
            _ => ApiError::InternalServerError,
        })?;
        if matches!(outcome, RevokeSessionOutcome::NotFound) {
            return Err(ApiError::InvalidJwt);
        }
    } else if data.config.allow_legacy_stateless_user_tokens {
        let now = Utc::now().timestamp();
        let worker = data.clone();
        let uid = user.uuid;
        tokio::task::spawn_blocking(move || worker.db.bump_legacy_tokens_revoked_before(uid, now))
            .await
            .map_err(|_| ApiError::InternalServerError)?
            .map_err(|_| ApiError::InternalServerError)?;
    } else {
        return Err(ApiError::InvalidJwt);
    }

    account.authenticated(&user, AccountAuth::Refresh);
    let response = json!({ "message": "Logged out successfully" });
    encrypt_response(&data, &session_id, &response).await
}

pub async fn register(
    account: AccountDiagnostic,
    State(data): State<Arc<AppState>>,
    headers: HeaderMap,
    Decrypted(mut creds): Decrypted<RegisterCredentials>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    // Reject policy-violating passwords and malformed emails before any
    // rate-limit bucket allocation, database work, or seed-wrap effect.
    validate_password(&creds.password)?;
    if let Some(raw_email) = creds.email {
        let normalized =
            crate::normalize_signup_email(&raw_email).map_err(|_| ApiError::BadRequest)?;
        creds.email = Some(normalized);
    }
    let project = data
        .get_org_project_by_client_id(creds.client_id)
        .map_err(|_| ApiError::BadRequest)?;

    data.rate_limits
        .register_session
        .check(crate::web::rate_limit::Key::transport_session(
            session_id.session_id(),
        ))?;
    if let Some(ref email) = creds.email {
        data.rate_limits
            .register_email
            .check(crate::web::rate_limit::Key::project_email(
                project.id, email,
            ))?;
    }

    let user = match data.register_user(creds.clone()).await {
        Ok(user) => user,
        Err(Error::InvalidEmail) => return Err(ApiError::BadRequest),
        Err(Error::UserAlreadyExists) => {
            tracing::warn!("Cannot register user that already exists");
            return Err(ApiError::EmailAlreadyExists);
        }
        Err(Error::DatabaseError(DBError::OrgProjectNotFound)) => return Err(ApiError::BadRequest),
        Err(Error::PasswordHashBusy) => return Err(ApiError::ServiceUnavailable),
        Err(_) => {
            tracing::error!("Error registering user");
            return Err(ApiError::InternalServerError);
        }
    };

    // Handle new user registration
    handle_new_user_registration(&data, &user, true).await?;

    // After registration, proceed with login
    let client_app = ClientApp::from_headers(&headers).map(|app| app.as_str().to_owned());
    let login_result = login_internal(
        data.clone(),
        Credentials {
            email: creds.email,
            id: Some(user.uuid),
            password: creds.password,
            client_id: creds.client_id,
        },
        client_app,
        account,
    )
    .await?;

    let result = encrypt_response(&data, &session_id, &login_result).await;
    result
}

pub async fn handle_new_user_registration(
    data: &AppState,
    user: &User,
    requires_email_verification: bool,
) -> Result<(), ApiError> {
    // Only handle email verification if user has an email
    if requires_email_verification && !user.is_guest() {
        // Create email verification entry
        let new_verification = NewEmailVerification::new(user.uuid, 24, false);
        let verification = match data.db.create_email_verification(new_verification) {
            Ok(v) => v,
            Err(e) => {
                tracing::error!("Error creating email verification: {:?}", e);
                return Err(ApiError::InternalServerError);
            }
        };

        // Send verification email in the background
        if let Some(email) = user.get_email() {
            let email = email.to_string();
            let verification_code = verification.verification_code;
            let data = data.clone();
            let project_id = user.project_id;
            spawn(async move {
                if let Err(e) =
                    send_verification_email(&data, project_id, email, verification_code).await
                {
                    tracing::error!("Could not send verification email: {e}");
                }
            });
        }
    }

    // Only send welcome email if user has an email
    if !user.is_guest() {
        let welcome_email = user.get_email().unwrap().to_string(); // Safe to unwrap since we checked is_guest()
        let data = data.clone();
        let project_id = user.project_id;
        spawn(async move {
            if let Err(e) = send_hello_email(&data, project_id, welcome_email).await {
                tracing::error!("Could not schedule welcome email: {e}");
            }
        });
    }

    Ok(())
}

pub async fn refresh_token(
    account: AccountDiagnostic,
    State(data): State<Arc<AppState>>,
    headers: HeaderMap,
    Decrypted(refresh_request): Decrypted<RefreshRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    info!("Refresh token request received");

    let (claims, issued_at) = crate::jwt::validate_token_with_iat(
        &refresh_request.refresh_token,
        &data,
        crate::jwt::TRANSPORT_V2_USER_REFRESH,
    )?;

    // Audience check is now handled by validate_token_with_iat
    let user_id = Uuid::parse_str(&claims.sub).map_err(|_| ApiError::InvalidJwt)?;

    let user = data.auth_user(user_id)?;
    let auth_context = AuthContext::from_claims(&claims)?;
    if user.project_id != auth_context.project_id {
        return Err(ApiError::InvalidJwt);
    }
    data.verify_seed_wrap_for_auth_context(&user, &auth_context)
        .map_err(crate::hosted::session_error)?;

    let (new_access_token, new_refresh_token) = if let Some(ref sid_str) = claims.session_id {
        let sid = Uuid::parse_str(sid_str).map_err(|_| ApiError::InvalidJwt)?;
        if sid.is_nil() || sid.to_string() != *sid_str {
            return Err(ApiError::InvalidJwt);
        }
        let jti_str = claims.token_id.as_deref().ok_or(ApiError::InvalidJwt)?;
        let presented_refresh_jti = Uuid::parse_str(jti_str).map_err(|_| ApiError::InvalidJwt)?;
        if presented_refresh_jti.is_nil() || presented_refresh_jti.to_string() != jti_str {
            return Err(ApiError::InvalidJwt);
        }
        let new_access_jti = Uuid::new_v4();
        let candidate_refresh_jti = Uuid::new_v4();
        let refresh_ttl_secs = data
            .config
            .refresh_token_maxage
            .saturating_mul(24 * 60 * 60);
        let now = Utc::now().timestamp();
        let deployment = data.app_mode.to_string();
        let worker = data.clone();
        let uid = user.uuid;
        let pid = user.project_id;
        let outcome = tokio::task::spawn_blocking(move || {
            worker.db.refresh_user_auth_session(
                sid,
                uid,
                pid,
                &deployment,
                &worker.enclave_key,
                presented_refresh_jti,
                candidate_refresh_jti,
                refresh_ttl_secs,
                now,
            )
        })
        .await
        .map_err(|_| ApiError::InternalServerError)?
        .map_err(|err| match err {
            DBError::InvalidSessionState => ApiError::InvalidJwt,
            _ => ApiError::InternalServerError,
        })?;
        let refreshed_record = match outcome {
            crate::models::auth_sessions::UserRefreshOutcome::Refreshed(record) => record,
            crate::models::auth_sessions::UserRefreshOutcome::ReuseDetectedRevoked => {
                return Err(ApiError::InvalidJwt);
            }
        };

        let access = NewToken::new_with_auth_context_and_session(
            &user,
            TokenType::TransportV2Access,
            &data,
            &auth_context,
            Some(sid),
            Some(new_access_jti),
        )?;
        let refresh = NewToken::new_with_auth_context_and_session(
            &user,
            TokenType::TransportV2Refresh,
            &data,
            &auth_context,
            Some(sid),
            Some(refreshed_record.active_refresh_jti),
        )?;
        (access, refresh)
    } else if data.config.allow_legacy_stateless_user_tokens {
        if let Some(cutoff) = user.legacy_tokens_revoked_before {
            if issued_at.is_none_or(|iat| iat < cutoff) {
                return Err(ApiError::InvalidJwt);
            }
        }
        // Transparently upgrade a legacy stateless user refresh token into a
        // durable auth_sessions row, re-verifying legacy_tokens_revoked_before
        // inside the locked users transaction so concurrent revocation cannot race.
        let client_app = ClientApp::from_headers(&headers).map(|app| app.as_str().to_owned());
        let (_sid, access, refresh) = issue_durable_user_tokens(
            &user,
            &auth_context,
            &data,
            client_app,
            UserSessionIssuanceGuard::LegacyRefresh { issued_at },
        )?;
        (access, refresh)
    } else {
        return Err(ApiError::InvalidJwt);
    };

    account.authenticated(&user, AccountAuth::Refresh);
    let response = RefreshResponse {
        access_token: new_access_token.token,
        refresh_token: new_refresh_token.token,
    };
    let result = encrypt_response(&data, &session_id, &response).await;
    result
}

pub async fn verify_email(
    State(data): State<Arc<AppState>>,
    Path(code): Path<Uuid>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let verification = match data.db.get_email_verification_by_code(code) {
        Ok(v) => v,
        Err(DBError::EmailVerificationNotFound) => return Err(ApiError::BadRequest),
        Err(_) => return Err(ApiError::InternalServerError),
    };

    if data.app_mode != crate::AppMode::Local {
        data.auth_user(verification.user_id)?;
    }
    if verification.is_expired() {
        return Err(ApiError::BadRequest);
    }

    if verification.is_verified {
        let response = json!({
            "message": "Email already verified"
        });
        return encrypt_response(&data, &session_id, &response).await;
    }

    let mut verification = verification;
    if data.db.verify_email(&mut verification).is_err() {
        return Err(ApiError::InternalServerError);
    }

    let response = json!({
        "message": "Email verified successfully"
    });
    let result = encrypt_response(&data, &session_id, &response).await;
    result
}

pub async fn password_reset_request(
    State(data): State<Arc<AppState>>,
    Decrypted(payload): Decrypted<PasswordResetRequestPayload>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    // Get project by client_id
    let project = data
        .get_org_project_by_client_id(payload.client_id)
        .map_err(|_| ApiError::BadRequest)?;

    // Check if user exists and is not an OAuth-only user
    match data.db.get_user_by_email(payload.email.clone(), project.id) {
        Ok(user) => {
            if user.password_enc.is_none() {
                error!("OAuth-only user attempted to reset password");
                // Still return success to not leak information about the account
                let response = json!({
                    "message": "If an account with that email exists, we have sent a password reset link."
                });
                return encrypt_response(&data, &session_id, &response).await;
            }
            // Past the account's budget, answer exactly as usual but create
            // no further request and send no further email. This also bounds
            // how many reset codes can be live for one account. Keep the
            // response indistinguishable from unknown/OAuth-only accounts even
            // on limiter capacity or lock errors.
            if let Err(err) = data.rate_limits.password_reset_request.check(user.uuid) {
                if !matches!(err, ApiError::RateLimited { .. }) {
                    error!("Password reset request rate limiter rejected admission: {err:?}");
                }
                let response = json!({
                    "message": "If an account with that email exists, we have sent a password reset link."
                });
                return encrypt_response(&data, &session_id, &response).await;
            }
        }
        Err(DBError::UserNotFound) => {
            // User doesn't exist, but we don't want to leak this information
            let response = json!({
                "message": "If an account with that email exists, we have sent a password reset link."
            });
            return encrypt_response(&data, &session_id, &response).await;
        }
        Err(e) => {
            error!("Error in password reset request: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    }

    // Proceed with password reset request
    let _ = data
        .create_password_reset_request(payload.email.clone(), payload.hashed_secret, project.id)
        .await
        .map_err(|e| {
            error!("Error in create_password_reset_request: {:?}", e);
            // We don't expose this error to the user
        });

    let response = json!({
        "message": "If an account with that email exists, we have sent a password reset link."
    });
    let result = encrypt_response(&data, &session_id, &response).await;
    result
}

pub async fn password_reset_confirm(
    State(data): State<Arc<AppState>>,
    Decrypted(payload): Decrypted<PasswordResetConfirmPayload>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    // The legacy endpoint is one-shot and destructive: any payload that
    // carries recovery material — even an explicit `null` — is rejected
    // before project, user, reset-request, or recovery lookup. Old clients
    // omit the field and are unaffected.
    if payload.recovery_code.is_some() {
        return Err(ApiError::BadRequest);
    }
    // Reject policy-violating passwords before any project, user, or
    // reset-request lookup or the destructive one-shot reset effect.
    validate_password(&payload.new_password)?;

    // Get project by client_id
    let project = data
        .get_org_project_by_client_id(payload.client_id)
        .map_err(|_| ApiError::BadRequest)?;

    // Check if user exists and is not an OAuth-only user
    match data.db.get_user_by_email(payload.email.clone(), project.id) {
        Ok(user) => {
            if user.password_enc.is_none() {
                error!("OAuth-only user attempted to reset password");
                return Err(ApiError::InvalidUsernameOrPassword);
            }
        }
        Err(DBError::UserNotFound) => {
            error!("User not found in password reset confirm");
            return Err(ApiError::InvalidUsernameOrPassword);
        }
        Err(e) => {
            error!("Error in password reset confirm: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    }

    // Proceed with password reset confirmation
    data.confirm_password_reset(
        payload.email,
        payload.alphanumeric_code,
        payload.plaintext_secret,
        payload.new_password,
        project.id,
    )
    .await
    .map_err(map_legacy_reset_confirm_error)?;

    let response = json!({
        "message": "Password reset successful. You can now log in with your new password."
    });
    let result = encrypt_response(&data, &session_id, &response).await;
    result
}

fn map_legacy_reset_confirm_error(e: Error) -> ApiError {
    match e {
        Error::DatabaseError(ref err) if err.is_retryable_conflict() => ApiError::Conflict,
        Error::PasswordResetExpired
        | Error::InvalidPasswordResetSecret
        | Error::InvalidPasswordResetRequest => ApiError::BadRequest,
        Error::RateLimited(error) => error,
        Error::PasswordHashBusy => ApiError::ServiceUnavailable,
        // A concurrent reset consumed the request or changed the credential
        // first; this is the same rejection as an already-used request.
        Error::DatabaseError(DBError::PasswordResetRequestNotFound)
        | Error::DatabaseError(DBError::StaleCredentialState) => ApiError::BadRequest,
        _ => ApiError::InternalServerError,
    }
}

/// Maps reset-proof rejections to one sanitized status so the options route
/// cannot distinguish unknown accounts from wrong codes or wrong secrets.
/// Only proof rejections stay generic: infrastructure failures remain
/// internal-server errors and never leak into a successful response.
fn map_reset_proof_error(e: Error) -> ApiError {
    match e {
        Error::DatabaseError(ref err) if err.is_retryable_conflict() => ApiError::Conflict,
        Error::RateLimited(error) => error,
        Error::PasswordHashBusy => ApiError::ServiceUnavailable,
        Error::UserNotFound
        | Error::PasswordResetExpired
        | Error::InvalidPasswordResetSecret
        | Error::InvalidPasswordResetRequest
        | Error::DatabaseError(DBError::PasswordResetRequestNotFound)
        | Error::DatabaseError(DBError::StaleCredentialState)
        | Error::DatabaseError(DBError::UserNotFound) => ApiError::BadRequest,
        _ => ApiError::InternalServerError,
    }
}

/// Recovery-aware password reset options.
///
/// Verifies the existing email reset proof — the same proof legacy
/// `/password-reset/confirm` verifies, mapped onto one sanitized error — and
/// only after it succeeds reveals recovery and passkey enrollment. The check is
/// read-only: the reset request is neither consumed nor modified, so
/// repeated calls stay safe until the request expires or is consumed by a
/// completion. An unauthenticated caller learns nothing about account state.
pub async fn password_reset_v2_options(
    State(data): State<Arc<AppState>>,
    Extension(transport_session): Extension<TransportSession>,
    Decrypted(request): Decrypted<PasswordResetV2OptionsRequest>,
) -> Result<Response, ApiError> {
    // The project client id scopes the email to exactly one account space.
    let project = data
        .get_org_project_by_client_id(request.proof.client_id)
        .map_err(|_| ApiError::BadRequest)?;

    let (user, _active_request) = data
        .verify_password_reset_proof(
            request.proof.email,
            request.proof.alphanumeric_code,
            request.proof.plaintext_secret,
            project.id,
        )
        .map_err(map_reset_proof_error)?;

    // Read-only reveal, after the proof succeeded.
    let recovery_enrolled = data
        .db
        .recovery_wrap_exists(user.uuid)
        .map_err(|_| ApiError::InternalServerError)?;

    let passkeys_enrolled = data
        .user_has_any_passkey_state(user.uuid)
        .map_err(|_| ApiError::InternalServerError)?;
    let response = PasswordResetV2OptionsResponse {
        recovery_enrolled,
        passkeys_enrolled,
        destructive_reset_available: true,
    };
    encrypt_response(&data, &transport_session, &response).await
}

/// Maps seed-preserving completion rejections to one sanitized status:
/// malformed codes, well-formed codes that failed to open the wrap,
/// unenrolled accounts, and every lost commit-time race share the same
/// generic 400 body, so the route cannot distinguish them. Infrastructure
/// failures stay internal-server errors and never leak into a response.
fn map_preserving_completion_error(e: Error) -> ApiError {
    match e {
        Error::DatabaseError(ref err) if err.is_retryable_conflict() => ApiError::Conflict,
        Error::PasskeyResetUpgradeRequired => ApiError::PasskeyResetUpgradeRequired,
        Error::PasswordHashBusy => ApiError::ServiceUnavailable,
        Error::InvalidRecoveryCode
        | Error::AuthenticationError
        | Error::RecoveryNotEnrolled
        | Error::InvalidPasswordResetRequest
        | Error::PasswordResetExpired
        | Error::InvalidPasswordResetSecret
        | Error::DatabaseError(DBError::UserNotFound)
        | Error::DatabaseError(DBError::PasswordResetRequestNotFound)
        | Error::DatabaseError(DBError::StaleCredentialState) => ApiError::BadRequest,
        _ => ApiError::InternalServerError,
    }
}

/// Re-verifies email reset proof before completing the chosen mode. The
/// credential transaction checks the proof again at commit time. A reset
/// that preserves or removes enrolled passkeys requires a fresh sign-in.
pub async fn password_reset_v2_complete(
    account: AccountDiagnostic,
    State(data): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(transport_session): Extension<TransportSession>,
    Decrypted(request): Decrypted<CompletePasswordResetV2Request>,
) -> Result<Response, ApiError> {
    // Reject invalid new passwords before verifying or consuming the reset proof.
    validate_password(&request.new_password)?;

    // Destructive reset must be an explicit, informed choice before any
    // proof verification or account lookup.
    if matches!(
        request.mode,
        CompletePasswordResetMode::Destructive {
            acknowledge_data_loss: false
        }
    ) {
        return Err(ApiError::BadRequest);
    }

    // The project client id scopes the email to exactly one account space.
    let project = data
        .get_org_project_by_client_id(request.proof.client_id)
        .map_err(|_| ApiError::BadRequest)?;

    let (user, selected_request) = data
        .verify_password_reset_proof(
            request.proof.email.clone(),
            request.proof.alphanumeric_code.clone(),
            request.proof.plaintext_secret.clone(),
            project.id,
        )
        .map_err(map_reset_proof_error)?;

    let allow_tokenless = request.allow_tokenless_completion;
    let outcome = match request.mode {
        CompletePasswordResetMode::Preserve { recovery_code } => data
            .complete_preserving_password_reset_v2(
                &user,
                &selected_request,
                &recovery_code,
                request.new_password,
                RecoveryResetMode::Preserve,
                allow_tokenless,
            )
            .await
            .map_err(map_preserving_completion_error)?,
        CompletePasswordResetMode::RecoverPasskeys { recovery_code } => data
            .complete_preserving_password_reset_v2(
                &user,
                &selected_request,
                &recovery_code,
                request.new_password,
                RecoveryResetMode::RecoverPasskeys,
                allow_tokenless,
            )
            .await
            .map_err(map_preserving_completion_error)?,
        CompletePasswordResetMode::Destructive {
            acknowledge_data_loss: true,
        } => PasswordResetV2Outcome::Password(
            data.confirm_password_reset(
                request.proof.email,
                request.proof.alphanumeric_code,
                request.proof.plaintext_secret,
                request.new_password,
                project.id,
            )
            .await
            .map_err(map_reset_proof_error)?,
        ),
        CompletePasswordResetMode::Destructive {
            acknowledge_data_loss: false,
        } => return Err(ApiError::BadRequest),
    };

    let mut response = CompletePasswordResetV2Response {
        message: "Password reset successful.".to_string(),
        access_token: None,
        refresh_token: None,
        passkey_login_required: false,
        user_id: Some(user.uuid),
    };
    match outcome {
        PasswordResetV2Outcome::Password(new_auth_context) => {
            let client_app = ClientApp::from_headers(&headers).map(|app| app.as_str().to_owned());
            let (_sid, access_token, refresh_token) = issue_durable_user_tokens(
                &user,
                &new_auth_context,
                &data,
                client_app,
                UserSessionIssuanceGuard::None,
            )?;
            account.authenticated(&user, AccountAuth::PasswordReset);
            response.access_token = Some(access_token.token);
            response.refresh_token = Some(refresh_token.token);
        }
        PasswordResetV2Outcome::PasskeyLoginRequired => response.passkey_login_required = true,
        PasswordResetV2Outcome::PasskeysRecovered => {}
    }
    encrypt_response(&data, &transport_session, &response).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn reset_completion_reports_database_contention_as_a_retryable_conflict() {
        use crate::models::users::UserError;
        use diesel::result::{DatabaseErrorKind, Error as DieselError};
        let contention = || {
            Error::DatabaseError(DBError::UserError(UserError::DatabaseError(
                DieselError::DatabaseError(
                    DatabaseErrorKind::Unknown,
                    Box::new("deadlock detected".to_owned()),
                ),
            )))
        };
        type Mapper = fn(Error) -> ApiError;
        let mappers: [(&str, Mapper); 3] = [
            ("reset proof", map_reset_proof_error),
            ("preserving completion", map_preserving_completion_error),
            ("legacy confirm", map_legacy_reset_confirm_error),
        ];
        for (name, map) in mappers {
            assert!(
                matches!(map(contention()), ApiError::Conflict),
                "{name} must map contention to 409"
            );
            assert!(
                matches!(
                    map(Error::DatabaseError(DBError::StaleCredentialState)),
                    ApiError::BadRequest
                ),
                "{name} keeps a lost reset race generic"
            );
        }
    }

    fn legacy_confirm_body() -> Value {
        json!({
            "email": "user@example.com",
            "alphanumeric_code": "OABCDE12",
            "plaintext_secret": "reset-secret",
            "new_password": "new-password",
            "client_id": Uuid::new_v4(),
        })
    }

    #[test]
    fn recovery_completion_rejects_ambiguous_or_mistyped_modes() {
        let proof = json!({"email":"user@example.com", "alphanumeric_code":"12345678",
            "plaintext_secret":"secret", "client_id":Uuid::new_v4()});
        for mode in [
            json!(null),
            json!("preserve"),
            json!({}),
            json!({"preserve":{}}),
            json!({"preserve":{"recovery_code":null}}),
            json!({"preserve":{"recovery_code":42}}),
            json!({"destructive":{}}),
            json!({"destructive":{"acknowledge_data_loss":"true"}}),
            json!({"destructive":{"acknowledge_data_loss":true,"recovery_code":"secret"}}),
            json!({"preserve":{"recovery_code":"secret"},"destructive":{"acknowledge_data_loss":true}}),
        ] {
            assert!(
                serde_json::from_value::<CompletePasswordResetV2Request>(json!({
                    "proof":proof,"new_password":"new-password","mode":mode
                }))
                .is_err()
            );
        }
        let mut body = json!({"proof":proof,"new_password":"new-password",
            "mode":{"destructive":{"acknowledge_data_loss":true}}});
        assert!(serde_json::from_value::<CompletePasswordResetV2Request>(body.clone()).is_ok());
        body["recovery_code"] = json!(null);
        assert!(serde_json::from_value::<CompletePasswordResetV2Request>(body).is_err());
    }

    /// The old-client payload shape omits `recovery_code` entirely and must
    /// keep deserializing unchanged.
    #[test]
    fn legacy_confirm_payload_without_recovery_code_deserializes_unchanged() {
        let payload: PasswordResetConfirmPayload = serde_json::from_value(legacy_confirm_body())
            .expect("the old-client payload shape must keep deserializing");
        assert!(payload.recovery_code.is_none());
    }

    /// Any present `recovery_code` — a value, an empty string, or an explicit
    /// `null` — must stay observable so the handler can reject it before any
    /// database work.
    #[test]
    fn legacy_confirm_payload_preserves_recovery_code_presence() {
        for value in [
            json!("MPLRC1-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA-AAAAA"),
            json!(""),
            json!(null),
        ] {
            let mut body = legacy_confirm_body();
            body["recovery_code"] = value.clone();
            let payload: PasswordResetConfirmPayload =
                serde_json::from_value(body).expect("the payload must deserialize");
            assert!(
                payload.recovery_code.is_some(),
                "`recovery_code` present as {value} must stay observable"
            );
        }
    }
}
