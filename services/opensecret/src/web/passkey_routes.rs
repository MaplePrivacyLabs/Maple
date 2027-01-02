use std::fmt;
use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, Request},
    middleware::{from_fn, from_fn_with_state, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
    Extension, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::error;
use uuid::Uuid;
use webauthn_rs_core::proto::{
    PublicKeyCredential, PublicKeyCredentialCreationOptions, PublicKeyCredentialRequestOptions,
    RegisterPublicKeyCredential,
};
use zeroize::Zeroizing;

use crate::auth_sessions::{DurableUserSession, PasskeySessionAttribution};
use crate::client_app::ClientApp;
use crate::db::{
    DBError, PasskeyAssertionCommit, PasskeyAssertionPurpose, PasskeyRenameCommit,
    PasskeyStepUpProof,
};
use crate::email::{notify_passkey_changed, PasskeyEvent};
use crate::jwt::{prepare_durable_user_session, sign_durable_user_tokens, AuthContext, AuthMethod};
use crate::models::user_passkeys::{
    find_matching_passkey, validate_passkey_label, NewUserPasskey, UserPasskey, UserPasskeyError,
    MAX_PASSKEYS_PER_USER,
};
use crate::models::users::User;
use crate::passkeys::{
    backup_eligible_is_unchanged, canonical_public_key_bytes, checked_stored_public_key,
    cose_algorithm_name, credential_from_stored_passkey, prepare_authentication_credentials,
    sign_count_is_monotonic, transport_names, transports_for_storage, ChallengeStoreError,
    PendingPasskeyChallenge, PendingRegistrationChallenge, PendingStepUpChallenge,
    RegistrationMode, StepUpAction, StepUpGrant, StepUpGrantError, WebAuthnConfig,
};
use crate::seed_wrapping::{
    compute_password_passkey_auth_binding, decrypt_seed_v1, new_password_passkey_seed_wrapping,
    passkey_credential_lookup_hash, CredentialKind as SeedCredentialKind, PasswordPasskeyFacts,
    SEED_WRAP_VERSION_V1,
};
use crate::web::encryption_middleware::{
    decrypt_request, encrypt_response, Decrypted, TransportSession,
};
use crate::{AccountPasskeyState, ApiError, AppState, Error};

/// Requires a live durable user session on every `/protected/passkeys/*`
/// route, rejecting sideless legacy user tokens even when
/// `ALLOW_LEGACY_STATELESS_USER_TOKENS=true` before request decryption or
/// handler side effects.
async fn require_durable_user_session(req: Request<Body>, next: Next) -> Response {
    if req.extensions().get::<DurableUserSession>().is_none() {
        return ApiError::InvalidJwt.into_response();
    }
    next.run(req).await
}

pub fn router(app_state: Arc<AppState>) -> Router<()> {
    Router::new()
        .route(
            "/protected/passkeys",
            get(list_passkeys).layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/protected/passkeys/step-up/start",
            post(step_up_start).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasskeyStepUpStartRequest>,
            )),
        )
        .route(
            "/protected/passkeys/step-up/finish",
            post(step_up_finish).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasskeyStepUpFinishRequest>,
            )),
        )
        .route(
            "/protected/passkeys/register/start",
            post(register_start).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasskeyRegisterStartRequest>,
            )),
        )
        .route(
            "/protected/passkeys/register/finish",
            post(register_finish).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasskeyRegisterFinishRequest>,
            )),
        )
        .route(
            "/protected/passkeys/:id",
            patch(rename_passkey).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasskeyRenameRequest>,
            )),
        )
        .route(
            "/protected/passkeys/:id",
            delete(delete_passkey).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<PasskeyDeleteRequest>,
            )),
        )
        .route_layer(from_fn(require_durable_user_session))
        .with_state(app_state)
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyStepUpStartRequest {
    pub action: StepUpAction,
    pub current_password: String,
}

impl fmt::Debug for PasskeyStepUpStartRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyStepUpStartRequest")
            .field("action", &self.action)
            .field("current_password", &"[redacted]")
            .finish()
    }
}

#[derive(Serialize)]
pub struct PasskeyStepUpStartResponse {
    pub challenge_id: String,
    pub public_key_options: PublicKeyCredentialRequestOptions,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyStepUpFinishRequest {
    pub challenge_id: String,
    pub credential: PublicKeyCredential,
}

#[derive(Serialize)]
pub struct PasskeyStepUpFinishResponse {
    pub step_up_token: String,
    pub action: StepUpAction,
    pub passkey_id: Uuid,
    pub expires_in_seconds: u64,
}

impl fmt::Debug for PasskeyStepUpFinishResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyStepUpFinishResponse")
            .field("step_up_token", &"[redacted]")
            .field("action", &self.action)
            .field("passkey_id", &self.passkey_id)
            .field("expires_in_seconds", &self.expires_in_seconds)
            .finish()
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyRegisterStartRequest {
    #[serde(default)]
    pub current_password: Option<String>,
    #[serde(default)]
    pub step_up_token: Option<String>,
    pub label: String,
}

impl fmt::Debug for PasskeyRegisterStartRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyRegisterStartRequest")
            .field(
                "current_password",
                &self.current_password.as_ref().map(|_| "[redacted]"),
            )
            .field(
                "step_up_token",
                &self.step_up_token.as_ref().map(|_| "[redacted]"),
            )
            .field("label", &"[redacted]")
            .finish()
    }
}

#[derive(Serialize)]
pub struct PasskeyRegisterStartResponse {
    pub challenge_id: String,
    pub public_key_options: PublicKeyCredentialCreationOptions,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyRegisterFinishRequest {
    pub challenge_id: String,
    pub credential: RegisterPublicKeyCredential,
}

#[derive(Clone, Serialize)]
pub struct PasskeyMetadata {
    pub id: Uuid,
    pub label: String,
    pub cose_alg: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub backup_eligible: bool,
    pub backup_state: bool,
    pub transports: Vec<String>,
}

impl fmt::Debug for PasskeyMetadata {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyMetadata")
            .field("id", &self.id)
            .field("label", &"[redacted]")
            .field("cose_alg", &self.cose_alg)
            .field("created_at", &self.created_at)
            .field("last_used_at", &self.last_used_at)
            .field("backup_eligible", &self.backup_eligible)
            .field("backup_state", &self.backup_state)
            .field("transports", &self.transports)
            .finish()
    }
}

impl From<&UserPasskey> for PasskeyMetadata {
    fn from(passkey: &UserPasskey) -> Self {
        Self {
            id: passkey.id,
            label: passkey.label.clone(),
            cose_alg: passkey.cose_alg.clone(),
            created_at: passkey.created_at,
            last_used_at: passkey.last_used_at,
            backup_eligible: passkey.backup_eligible,
            backup_state: passkey.backup_state,
            transports: transport_names(&passkey.transports),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct PasskeyListResponse {
    pub passkeys: Vec<PasskeyMetadata>,
}

#[derive(Serialize)]
pub struct PasskeyRegisterFinishResponse {
    pub passkey: PasskeyMetadata,
    pub user_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

impl fmt::Debug for PasskeyRegisterFinishResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyRegisterFinishResponse")
            .field("passkey", &self.passkey)
            .field("user_verified", &self.user_verified)
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "[redacted]"),
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyRenameRequest {
    pub label: String,
}

impl fmt::Debug for PasskeyRenameRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyRenameRequest")
            .field("label", &"[redacted]")
            .finish()
    }
}

#[derive(Debug, Serialize)]
pub struct PasskeyRenameResponse {
    pub passkey: PasskeyMetadata,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyDeleteRequest {
    pub step_up_token: String,
}

impl fmt::Debug for PasskeyDeleteRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyDeleteRequest")
            .field("step_up_token", &"[redacted]")
            .finish()
    }
}

#[derive(Serialize)]
pub struct PasskeyDeleteResponse {
    pub deleted_id: Uuid,
    pub remaining_passkeys: usize,
    pub revoked_sessions: u64,
    /// Whether the deletion revoked the session that sent the request.
    pub current_session_revoked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
}

impl fmt::Debug for PasskeyDeleteResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyDeleteResponse")
            .field("deleted_id", &self.deleted_id)
            .field("remaining_passkeys", &self.remaining_passkeys)
            .field("revoked_sessions", &self.revoked_sessions)
            .field("current_session_revoked", &self.current_session_revoked)
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "[redacted]"),
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

enum PasskeyWrapUnwrapError {
    MissingOrInvalid,
    Internal,
}

fn decrypt_seed_with_passkey(
    data: &AppState,
    user: &User,
    verified_password_verifier: &str,
    rp_id: &str,
    credential_id: &[u8],
    canonical_public_key: &[u8],
) -> Result<Zeroizing<Vec<u8>>, PasskeyWrapUnwrapError> {
    let (login_identifier_kind, normalized_login_identifier) =
        AppState::password_login_identifier_for_user(user);
    let facts = PasswordPasskeyFacts {
        login_identifier_kind,
        normalized_login_identifier: &normalized_login_identifier,
        decrypted_password_verifier: verified_password_verifier,
        rp_id,
        credential_id,
        canonical_public_key,
    };

    let auth_binding = compute_password_passkey_auth_binding(
        &data.enclave_key,
        user.project_id,
        user.uuid,
        &facts,
    )
    .map_err(|_| PasskeyWrapUnwrapError::Internal)?;
    let lookup_hash = passkey_credential_lookup_hash(
        &data.enclave_key,
        user.project_id,
        user.uuid,
        rp_id,
        credential_id,
    )
    .map_err(|_| PasskeyWrapUnwrapError::Internal)?;

    let seed_wrap = data
        .db
        .get_user_seed_wrapping_by_credential(
            user.uuid,
            SeedCredentialKind::PasswordPasskey.as_str(),
            lookup_hash.as_bytes(),
            SEED_WRAP_VERSION_V1,
        )
        .map_err(|e| {
            error!("Failed to load password_passkey wrap: {:?}", e);
            PasskeyWrapUnwrapError::Internal
        })?
        .ok_or(PasskeyWrapUnwrapError::MissingOrInvalid)?;

    decrypt_seed_v1(
        &data.enclave_key,
        &seed_wrap.seed_enc,
        user.uuid,
        user.project_id,
        SeedCredentialKind::PasswordPasskey,
        &auth_binding,
    )
    .map(Zeroizing::new)
    .map_err(|_| PasskeyWrapUnwrapError::MissingOrInvalid)
}

fn load_fresh_user_for_passkeys(data: &AppState, user: &User) -> Result<User, ApiError> {
    let fresh_user = data.db.get_user_by_uuid(user.uuid).map_err(|e| match e {
        DBError::UserNotFound => ApiError::InvalidJwt,
        other => {
            error!("Failed to load account for passkey route: {:?}", other);
            ApiError::InternalServerError
        }
    })?;
    if fresh_user.project_id != user.project_id {
        return Err(ApiError::InvalidJwt);
    }
    Ok(fresh_user)
}

pub async fn list_passkeys(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    data.rate_limits.storage_crud.check(user.uuid)?;
    let fresh_user = load_fresh_user_for_passkeys(&data, &user)?;

    let passkeys = match data.inspect_account_passkey_state(&fresh_user) {
        Ok(AccountPasskeyState::Disabled) => Vec::new(),
        Ok(AccountPasskeyState::Enabled { passkeys }) => {
            let mut metadata = Vec::with_capacity(passkeys.len());
            for passkey in &passkeys {
                checked_stored_public_key(passkey).map_err(|_| ApiError::InternalServerError)?;
                metadata.push(PasskeyMetadata::from(passkey));
            }
            metadata
        }
        Err(e) => {
            error!("Passkey state integrity error on list: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    };

    let response = PasskeyListResponse { passkeys };
    encrypt_response(&data, &session_id, &response).await
}

pub async fn step_up_start(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Extension(durable_session): Extension<DurableUserSession>,
    Decrypted(request): Decrypted<PasskeyStepUpStartRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
    let caller_session_id = durable_session.session_id;
    if auth_context.method != AuthMethod::PasswordPasskey {
        return Err(ApiError::BadRequest);
    }

    let fresh_user = load_fresh_user_for_passkeys(&data, &user)?;
    if fresh_user.is_guest() || fresh_user.password_enc.is_none() {
        return Err(ApiError::BadRequest);
    }

    let passkeys = match data.inspect_account_passkey_state(&fresh_user) {
        Ok(AccountPasskeyState::Enabled { passkeys }) => passkeys,
        Ok(AccountPasskeyState::Disabled) => return Err(ApiError::BadRequest),
        Err(e) => {
            error!("Passkey state integrity error on step-up start: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    };

    data.rate_limits
        .passkey_auth_challenge
        .check(fresh_user.uuid)?;
    let pw_reservation = data.rate_limits.password_stepup.reserve(fresh_user.uuid)?;

    let snapshot = match data
        .verify_user_password(&fresh_user, request.current_password)
        .await
    {
        Ok(Some(snapshot)) => {
            pw_reservation.release();
            snapshot
        }
        Ok(None) => return Err(ApiError::InvalidUsernameOrPassword),
        Err(Error::PasswordHashBusy) => {
            pw_reservation.release();
            return Err(ApiError::ServiceUnavailable);
        }
        Err(other) => {
            pw_reservation.release();
            error!("Passkey step-up password verification failed: {:?}", other);
            return Err(ApiError::InternalServerError);
        }
    };

    let prepared =
        prepare_authentication_credentials(&passkeys, webauthn.rp_id()).map_err(|_| {
            error!("Stored passkey metadata failed validation on step-up start");
            ApiError::InternalServerError
        })?;

    let (public_key_options, authentication_state) = webauthn
        .start_authentication(prepared.credentials)
        .map_err(|e| {
            error!("Failed to build WebAuthn step-up challenge: {:?}", e);
            ApiError::InternalServerError
        })?;

    let challenge_id = data
        .passkey_challenges()
        .insert(
            session_id.session_id(),
            PendingPasskeyChallenge::StepUp(Box::new(PendingStepUpChallenge {
                user_id: fresh_user.uuid,
                project_id: fresh_user.project_id,
                caller_session_id,
                action: request.action,
                expected_email: fresh_user.email.clone(),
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

    let response = PasskeyStepUpStartResponse {
        challenge_id,
        public_key_options,
    };
    encrypt_response(&data, &session_id, &response).await
}

pub async fn step_up_finish(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Extension(durable_session): Extension<DurableUserSession>,
    Decrypted(request): Decrypted<PasskeyStepUpFinishRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
    let caller_session_id = durable_session.session_id;
    if auth_context.method != AuthMethod::PasswordPasskey {
        return Err(ApiError::BadRequest);
    }

    // Reserve before consuming so a throttled attempt keeps its challenge.
    let reservation = data.rate_limits.passkey_auth_assertion.reserve(user.uuid)?;
    let outcome = verify_step_up_assertion(
        &data,
        webauthn,
        &user,
        caller_session_id,
        request,
        &session_id,
    )
    .await;
    reservation.settle(&outcome);
    outcome
}

async fn verify_step_up_assertion(
    data: &Arc<AppState>,
    webauthn: &WebAuthnConfig,
    user: &User,
    caller_session_id: Uuid,
    request: PasskeyStepUpFinishRequest,
    session_id: &TransportSession,
) -> Result<Response, ApiError> {
    let pending = data
        .passkey_challenges()
        .consume_step_up(
            &request.challenge_id,
            session_id.session_id(),
            user.uuid,
            caller_session_id,
        )
        .ok_or(ApiError::BadRequest)?;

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

    let fresh_user = load_fresh_user_for_passkeys(data, user)?;
    if fresh_user.project_id != pending.project_id
        || fresh_user.email != pending.expected_email
        || fresh_user.password_enc.as_deref() != Some(pending.expected_password_enc.as_slice())
    {
        return Err(ApiError::Conflict);
    }

    let passkeys = match data.inspect_account_passkey_state(&fresh_user) {
        Ok(AccountPasskeyState::Enabled { passkeys }) => passkeys,
        Ok(AccountPasskeyState::Disabled) => return Err(ApiError::Conflict),
        Err(e) => {
            error!("Passkey state integrity error on step-up finish: {:?}", e);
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

    // Authenticate the composite seed wrap BEFORE mutating passkey usage
    // metadata (sign_count, backup_state, last_used_at).
    let _verified_seed = decrypt_seed_with_passkey(
        data,
        &fresh_user,
        &pending.verified_password_verifier,
        webauthn.rp_id(),
        auth_result.cred_id(),
        verified_canonical_public_key,
    )
    .map_err(|err| match err {
        PasskeyWrapUnwrapError::MissingOrInvalid => ApiError::Unauthorized,
        PasskeyWrapUnwrapError::Internal => ApiError::InternalServerError,
    })?;

    let matched_lookup_hash = passkey_credential_lookup_hash(
        &data.enclave_key,
        fresh_user.project_id,
        fresh_user.uuid,
        &matched_passkey.rp_id,
        &matched_passkey.credential_id,
    )
    .map_err(|_| ApiError::InternalServerError)?;

    // Recheck the caller session, credential snapshot, and matched key under
    // the user lock while recording usage, so an invalidation that commits
    // first leaves no advanced counter and no grant.
    data.db
        .commit_passkey_assertion_atomic(
            PasskeyAssertionCommit {
                user_id: fresh_user.uuid,
                project_id: fresh_user.project_id,
                expected_password_enc: &pending.expected_password_enc,
                passkey_id: matched_passkey.id,
                credential_lookup_hash: matched_lookup_hash.as_bytes(),
                sign_count: auth_result.counter(),
                asserted_backup_eligible: auth_result.backup_eligible(),
                backup_state: auth_result.backup_state(),
            },
            PasskeyAssertionPurpose::StepUp {
                caller_session_id,
                expected_email: pending.expected_email.as_deref(),
            },
            &data.app_mode.to_string(),
            &data.enclave_key,
            Utc::now().timestamp(),
        )
        .map_err(map_step_up_commit_error)?;

    let step_up_token = data
        .passkey_step_up_grants()
        .insert(
            session_id.session_id(),
            StepUpGrant {
                user_id: fresh_user.uuid,
                project_id: fresh_user.project_id,
                caller_session_id,
                action: pending.action,
                passkey_id: matched_passkey.id,
                credential_lookup_hash: *matched_lookup_hash.as_bytes(),
                expected_email: pending.expected_email,
                verified_password_verifier: pending.verified_password_verifier,
                expected_password_enc: pending.expected_password_enc,
            },
        )
        .map_err(|err| match err {
            StepUpGrantError::UserCapacityReached | StepUpGrantError::GlobalCapacityReached => {
                ApiError::TooManyRequests
            }
            StepUpGrantError::LockPoisoned => ApiError::InternalServerError,
        })?;

    let response = PasskeyStepUpFinishResponse {
        step_up_token,
        action: pending.action,
        passkey_id: matched_passkey.id,
        expires_in_seconds: data.passkey_step_up_grants().ttl_secs(),
    };
    encrypt_response(data, session_id, &response).await
}

pub async fn register_start(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Extension(durable_session): Extension<DurableUserSession>,
    Decrypted(request): Decrypted<PasskeyRegisterStartRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
    let caller_session_id = durable_session.session_id;
    let validated_label =
        validate_passkey_label(&request.label).map_err(|_| ApiError::BadRequest)?;

    let has_password = request.current_password.is_some();
    let has_step_up = request.step_up_token.is_some();
    if has_password == has_step_up {
        return Err(ApiError::BadRequest);
    }

    let fresh_user = load_fresh_user_for_passkeys(&data, &user)?;
    if fresh_user.is_guest() || fresh_user.password_enc.is_none() {
        return Err(ApiError::BadRequest);
    }

    let has_oauth = data
        .user_has_any_oauth_state(fresh_user.uuid)
        .map_err(|_| ApiError::InternalServerError)?;
    if has_oauth {
        return Err(ApiError::BadRequest);
    }

    let passkey_state = data
        .inspect_account_passkey_state(&fresh_user)
        .map_err(|e| {
            error!(
                "Passkey state integrity error on registration start: {:?}",
                e
            );
            ApiError::InternalServerError
        })?;

    let (mode, verified_password_verifier, expected_password_enc, exclude_credentials) =
        match passkey_state {
            AccountPasskeyState::Disabled => {
                let Some(current_password) = request.current_password else {
                    return Err(ApiError::BadRequest);
                };
                if auth_context.method != AuthMethod::Password {
                    return Err(ApiError::BadRequest);
                }

                data.rate_limits
                    .passkey_auth_challenge
                    .check(fresh_user.uuid)?;
                if !data
                    .is_passkey_first_enrollment_enabled_short_ttl(fresh_user.uuid)
                    .await
                {
                    return Err(ApiError::PasskeyFirstEnrollmentDisabled);
                }
                let pw_reservation = data.rate_limits.password_stepup.reserve(fresh_user.uuid)?;

                let snapshot = match data
                    .verify_user_password(&fresh_user, current_password)
                    .await
                {
                    Ok(Some(snapshot)) => snapshot,
                    Ok(None) => return Err(ApiError::InvalidUsernameOrPassword),
                    Err(Error::PasswordHashBusy) => {
                        pw_reservation.release();
                        return Err(ApiError::ServiceUnavailable);
                    }
                    Err(other) => {
                        pw_reservation.release();
                        error!("Passkey registration password step-up failed: {:?}", other);
                        return Err(ApiError::InternalServerError);
                    }
                };

                // Confirm the verified password snapshot still opens the
                // standalone password wrap before issuing a WebAuthn challenge.
                let step1_context =
                    match data.password_auth_context_for_user(&fresh_user, &snapshot.verifier) {
                        Ok(context) => context,
                        Err(_) => {
                            pw_reservation.release();
                            return Err(ApiError::InternalServerError);
                        }
                    };
                match data.verify_seed_wrap_for_auth_context(&fresh_user, &step1_context) {
                    Ok(()) => pw_reservation.release(),
                    Err(Error::AuthenticationError) => {
                        return Err(ApiError::InvalidUsernameOrPassword);
                    }
                    Err(other) => {
                        pw_reservation.release();
                        error!(
                            "Passkey registration failed to verify standalone seed wrap: {:?}",
                            other
                        );
                        return Err(ApiError::InternalServerError);
                    }
                }

                (
                    RegistrationMode::First,
                    snapshot.verifier,
                    snapshot.password_enc,
                    Vec::new(),
                )
            }
            AccountPasskeyState::Enabled { passkeys } => {
                let Some(step_up_token) = request.step_up_token else {
                    return Err(ApiError::BadRequest);
                };
                if auth_context.method != AuthMethod::PasswordPasskey {
                    return Err(ApiError::BadRequest);
                }

                data.rate_limits
                    .passkey_auth_challenge
                    .check(fresh_user.uuid)?;

                let grant = data
                    .passkey_step_up_grants()
                    .consume(
                        &step_up_token,
                        session_id.session_id(),
                        fresh_user.uuid,
                        caller_session_id,
                        StepUpAction::RegisterPasskey,
                    )
                    .ok_or(ApiError::Unauthorized)?;

                if fresh_user.project_id != grant.project_id
                    || fresh_user.email != grant.expected_email
                    || fresh_user.password_enc.as_deref()
                        != Some(grant.expected_password_enc.as_slice())
                {
                    return Err(ApiError::Conflict);
                }

                let step_up_passkey_exists = find_matching_passkey(
                    &passkeys,
                    fresh_user.uuid,
                    fresh_user.project_id,
                    &data.enclave_key,
                    grant.passkey_id,
                    &grant.credential_lookup_hash,
                )
                .map_err(|_| ApiError::InternalServerError)?
                .is_some();
                if !step_up_passkey_exists {
                    return Err(ApiError::Conflict);
                }

                let at_passkey_cap =
                    i64::try_from(passkeys.len()).unwrap_or(i64::MAX) >= MAX_PASSKEYS_PER_USER;
                if at_passkey_cap {
                    return Err(ApiError::Conflict);
                }

                let exclude_credentials = passkeys.into_iter().map(|pk| pk.credential_id).collect();
                let verified_password_verifier = grant.verified_password_verifier.clone();
                let expected_password_enc = grant.expected_password_enc.clone();

                (
                    RegistrationMode::Additional {
                        step_up_grant: Box::new(grant),
                    },
                    verified_password_verifier,
                    expected_password_enc,
                    exclude_credentials,
                )
            }
        };

    let email = fresh_user.get_email().ok_or(ApiError::BadRequest)?;
    let display_name = fresh_user
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(email);

    let (public_key_options, registration_state) = webauthn
        .start_registration(fresh_user.uuid, email, display_name, exclude_credentials)
        .map_err(|e| {
            error!("Failed to build WebAuthn registration challenge: {:?}", e);
            ApiError::InternalServerError
        })?;

    let challenge_id = data
        .passkey_challenges()
        .insert(
            session_id.session_id(),
            PendingPasskeyChallenge::Registration(Box::new(PendingRegistrationChallenge {
                user_id: fresh_user.uuid,
                project_id: fresh_user.project_id,
                caller_session_id,
                mode,
                label: validated_label,
                expected_email: fresh_user.email.clone(),
                verified_password_verifier,
                expected_password_enc,
                registration_state,
            })),
        )
        .map_err(|err| match err {
            ChallengeStoreError::UserCapacityReached
            | ChallengeStoreError::GlobalCapacityReached => ApiError::TooManyRequests,
            ChallengeStoreError::LockPoisoned => ApiError::InternalServerError,
        })?;

    let response = PasskeyRegisterStartResponse {
        challenge_id,
        public_key_options,
    };
    encrypt_response(&data, &session_id, &response).await
}

pub async fn register_finish(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Extension(durable_session): Extension<DurableUserSession>,
    headers: HeaderMap,
    Decrypted(request): Decrypted<PasskeyRegisterFinishRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
    let caller_session_id = durable_session.session_id;
    let is_password_session = matches!(
        auth_context.method,
        AuthMethod::Password | AuthMethod::PasswordPasskey
    );
    if !is_password_session || user.is_guest() {
        return Err(ApiError::BadRequest);
    }

    // Reserve before consuming so a throttled attempt keeps its challenge.
    let reservation = data.rate_limits.passkey_auth_assertion.reserve(user.uuid)?;
    let outcome = complete_registration(
        &data,
        webauthn,
        &user,
        &auth_context,
        caller_session_id,
        &headers,
        request,
        &session_id,
    )
    .await;
    reservation.settle(&outcome);
    outcome
}

#[allow(clippy::too_many_arguments)]
async fn complete_registration(
    data: &Arc<AppState>,
    webauthn: &WebAuthnConfig,
    user: &User,
    auth_context: &AuthContext,
    caller_session_id: Uuid,
    headers: &HeaderMap,
    request: PasskeyRegisterFinishRequest,
    session_id: &TransportSession,
) -> Result<Response, ApiError> {
    // Consume atomically before verifying the attestation so a failed or
    // replayed response can never reuse the challenge.
    let pending = data
        .passkey_challenges()
        .consume_registration(
            &request.challenge_id,
            session_id.session_id(),
            user.uuid,
            caller_session_id,
        )
        .ok_or(ApiError::BadRequest)?;

    let credential = webauthn
        .finish_registration(&request.credential, &pending.registration_state)
        .map_err(|_| ApiError::BadRequest)?;

    let canonical_public_key =
        canonical_public_key_bytes(&credential.cred).map_err(|_| ApiError::BadRequest)?;
    let cose_alg = cose_algorithm_name(credential.cred.type_).map_err(|_| ApiError::BadRequest)?;
    // With no attestation the verifier drops browser hints. Keep them only
    // for credential selection, outside the verified key and seed binding.
    let transports = transports_for_storage(request.credential.response.transports.as_deref());

    let fresh_user = load_fresh_user_for_passkeys(data, user)?;
    if fresh_user.project_id != pending.project_id
        || fresh_user.email != pending.expected_email
        || fresh_user.password_enc.as_deref() != Some(pending.expected_password_enc.as_slice())
    {
        return Err(ApiError::Conflict);
    }

    let plaintext_seed = match &pending.mode {
        RegistrationMode::First => {
            if auth_context.method != AuthMethod::Password {
                return Err(ApiError::BadRequest);
            }
            let step1_auth_context = data
                .password_auth_context_for_user(&fresh_user, &pending.verified_password_verifier)
                .map_err(|_| ApiError::InternalServerError)?;
            data.decrypt_seed_for_auth_context(&fresh_user, &step1_auth_context)
                .map_err(|_| ApiError::Conflict)?
        }
        RegistrationMode::Additional { step_up_grant } => {
            if auth_context.method != AuthMethod::PasswordPasskey {
                return Err(ApiError::BadRequest);
            }
            let passkeys = match data.inspect_account_passkey_state(&fresh_user) {
                Ok(AccountPasskeyState::Enabled { passkeys }) => passkeys,
                Ok(AccountPasskeyState::Disabled) => return Err(ApiError::Conflict),
                Err(e) => {
                    error!(
                        "Passkey state integrity error on additional registration finish: {:?}",
                        e
                    );
                    return Err(ApiError::InternalServerError);
                }
            };
            let step_up_passkey = find_matching_passkey(
                &passkeys,
                fresh_user.uuid,
                fresh_user.project_id,
                &data.enclave_key,
                step_up_grant.passkey_id,
                &step_up_grant.credential_lookup_hash,
            )
            .map_err(|_| ApiError::InternalServerError)?
            .ok_or(ApiError::Conflict)?;

            let step_up_seed = decrypt_seed_with_passkey(
                data,
                &fresh_user,
                &pending.verified_password_verifier,
                &step_up_passkey.rp_id,
                &step_up_passkey.credential_id,
                &step_up_passkey.public_key_data,
            )
            .map_err(|err| match err {
                PasskeyWrapUnwrapError::MissingOrInvalid => ApiError::Conflict,
                PasskeyWrapUnwrapError::Internal => ApiError::InternalServerError,
            })?;
            let session_seed = data
                .decrypt_seed_for_auth_context(&fresh_user, auth_context)
                .map_err(|_| ApiError::Conflict)?;
            if *step_up_seed != *session_seed {
                error!("Step-up passkey seed wrap disagreed with active session seed wrap");
                return Err(ApiError::InternalServerError);
            }
            step_up_seed
        }
    };

    let (login_identifier_kind, normalized_login_identifier) =
        AppState::password_login_identifier_for_user(&fresh_user);
    let facts = PasswordPasskeyFacts {
        login_identifier_kind,
        normalized_login_identifier: &normalized_login_identifier,
        decrypted_password_verifier: &pending.verified_password_verifier,
        rp_id: webauthn.rp_id(),
        credential_id: &credential.cred_id,
        canonical_public_key: &canonical_public_key,
    };

    let new_wrapping =
        new_password_passkey_seed_wrapping(&data.enclave_key, &fresh_user, &facts, &plaintext_seed)
            .map_err(|_| ApiError::InternalServerError)?;

    let passkey_id = Uuid::new_v4();
    let new_passkey = NewUserPasskey {
        id: passkey_id,
        project_id: fresh_user.project_id,
        user_id: fresh_user.uuid,
        rp_id: webauthn.rp_id().to_owned(),
        credential_id: credential.cred_id.clone(),
        cose_alg: cose_alg.to_owned(),
        public_key_data: canonical_public_key.clone(),
        sign_count: i64::from(credential.counter),
        transports,
        backup_eligible: credential.backup_eligible,
        backup_state: credential.backup_state,
        label: pending.label,
    };

    // Reload parity: the row must reconstruct into a verifiable credential
    // before any of `user_passkeys` or `user_seed_wrappings` is written.
    credential_from_stored_passkey(&new_passkey.as_stored_row(), webauthn.rp_id())
        .map_err(|_| ApiError::BadRequest)?;

    let deployment = data.app_mode.to_string();
    let response = match pending.mode {
        RegistrationMode::First => {
            // Start the cumulative execution deadline and increment the
            // in-flight drain guard BEFORE the uncached os-flags lookup so
            // operators waiting for drain observe every request that might
            // still admit a write, and move the guard into the blocking DB
            // task so it stays held through actual PostgreSQL commit or
            // rollback even if the HTTP client disconnects.
            let budget = data.new_first_enrollment_budget();
            let drain_guard = data.enter_first_enrollment_in_flight();

            let Some(flag_timeout) = budget.flag_lookup_timeout() else {
                return Err(ApiError::ServiceUnavailable);
            };
            if !data
                .is_passkey_first_enrollment_enabled_uncached(fresh_user.uuid, flag_timeout)
                .await
            {
                return Err(ApiError::PasskeyFirstEnrollmentDisabled);
            }

            let auth_binding = compute_password_passkey_auth_binding(
                &data.enclave_key,
                fresh_user.project_id,
                fresh_user.uuid,
                &facts,
            )
            .map_err(|_| ApiError::InternalServerError)?;
            let new_lookup_hash = passkey_credential_lookup_hash(
                &data.enclave_key,
                fresh_user.project_id,
                fresh_user.uuid,
                webauthn.rp_id(),
                &credential.cred_id,
            )
            .map_err(|_| ApiError::InternalServerError)?;
            let new_auth_context = AuthContext::new(
                AuthMethod::PasswordPasskey,
                fresh_user.project_id,
                *auth_binding.as_bytes(),
            );

            let client_app = ClientApp::from_headers(headers).map(|app| app.as_str().to_owned());
            let prepared_session = prepare_durable_user_session(
                &fresh_user,
                &new_auth_context,
                data,
                client_app,
                Some(PasskeySessionAttribution::new(
                    passkey_id,
                    *new_lookup_hash.as_bytes(),
                )),
            )?;

            let now = prepared_session.approved_at;
            let db = Arc::clone(&data.db);
            let user_id = fresh_user.uuid;
            let project_id = fresh_user.project_id;
            let expected_email = pending.expected_email;
            let expected_password_enc = pending.expected_password_enc;
            let new_session_row = prepared_session.row.clone();
            let enclave_key = data.enclave_key.clone();
            let enrolled = tokio::task::spawn_blocking(move || {
                let _drain_guard = drain_guard;
                db.enroll_first_passkey_atomic(
                    user_id,
                    project_id,
                    caller_session_id,
                    expected_email.as_deref(),
                    &expected_password_enc,
                    new_passkey,
                    new_wrapping,
                    &new_session_row,
                    &deployment,
                    &enclave_key,
                    now,
                    &budget,
                )
            })
            .await
            .map_err(|e| {
                error!("First passkey enrollment task failed: {:?}", e);
                ApiError::InternalServerError
            })?
            .map_err(map_enroll_db_error)?;

            notify_passkey_changed(data, &fresh_user, PasskeyEvent::Enrolled);

            let (_sid, access_token, refresh_token) =
                sign_durable_user_tokens(&fresh_user, &new_auth_context, data, &prepared_session)?;

            PasskeyRegisterFinishResponse {
                passkey: PasskeyMetadata::from(&enrolled),
                user_verified: credential.user_verified,
                access_token: Some(access_token.token),
                refresh_token: Some(refresh_token.token),
            }
        }
        RegistrationMode::Additional { step_up_grant } => {
            let now = Utc::now().timestamp();
            let deployment = data.app_mode.to_string();
            let proof = PasskeyStepUpProof {
                grant: &step_up_grant,
                enclave_key: &data.enclave_key,
                seed: &plaintext_seed,
                deployment: &deployment,
            };
            let enrolled = data
                .db
                .enroll_additional_passkey_atomic(
                    fresh_user.uuid,
                    fresh_user.project_id,
                    caller_session_id,
                    pending.expected_email.as_deref(),
                    proof,
                    new_passkey,
                    new_wrapping,
                    &deployment,
                    now,
                )
                .map_err(map_enroll_db_error)?;

            notify_passkey_changed(data, &fresh_user, PasskeyEvent::Enrolled);

            PasskeyRegisterFinishResponse {
                passkey: PasskeyMetadata::from(&enrolled),
                user_verified: credential.user_verified,
                access_token: None,
                refresh_token: None,
            }
        }
    };

    encrypt_response(data, session_id, &response).await
}

fn map_step_up_commit_error(err: DBError) -> ApiError {
    if err.is_retryable_conflict() {
        return ApiError::Conflict;
    }
    match err {
        DBError::InvalidSessionState | DBError::UserNotFound => ApiError::InvalidJwt,
        DBError::StaleCredentialState => ApiError::Conflict,
        DBError::UserPasskeyError(
            UserPasskeyError::SignCountNotMonotonic
            | UserPasskeyError::BackupEligibleChanged
            | UserPasskeyError::NotFound,
        ) => ApiError::Unauthorized,
        other => {
            error!(
                "Failed to commit passkey step-up authentication: {:?}",
                other
            );
            ApiError::InternalServerError
        }
    }
}

fn map_enroll_db_error(err: DBError) -> ApiError {
    if err.is_retryable_conflict() {
        return ApiError::Conflict;
    }
    if err.is_timeout() {
        return ApiError::ServiceUnavailable;
    }
    match err {
        DBError::InvalidSessionState | DBError::UserNotFound => ApiError::InvalidJwt,
        DBError::StaleCredentialState
        | DBError::UserPasskeyError(UserPasskeyError::CredentialAlreadyEnrolled)
        | DBError::UserPasskeyError(UserPasskeyError::LimitExceeded) => ApiError::Conflict,
        DBError::UserPasskeyError(UserPasskeyError::InvalidLabel) => ApiError::BadRequest,
        DBError::AuthSessionCapacity => ApiError::TooManyRequests,
        other => {
            error!("Failed to commit passkey enrollment: {:?}", other);
            ApiError::InternalServerError
        }
    }
}

pub async fn rename_passkey(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Extension(durable_session): Extension<DurableUserSession>,
    Path(passkey_id): Path<Uuid>,
    Decrypted(request): Decrypted<PasskeyRenameRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let _webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
    data.rate_limits.storage_crud.check(user.uuid)?;

    if auth_context.method != AuthMethod::PasswordPasskey {
        return Err(ApiError::BadRequest);
    }

    let validated_label =
        validate_passkey_label(&request.label).map_err(|_| ApiError::BadRequest)?;
    let fresh_user = load_fresh_user_for_passkeys(&data, &user)?;
    if fresh_user.is_guest() || fresh_user.password_enc.is_none() {
        return Err(ApiError::BadRequest);
    }

    let has_oauth = data
        .user_has_any_oauth_state(fresh_user.uuid)
        .map_err(|_| ApiError::InternalServerError)?;
    if has_oauth {
        return Err(ApiError::BadRequest);
    }

    let passkeys = match data.inspect_account_passkey_state(&fresh_user) {
        Ok(AccountPasskeyState::Enabled { passkeys }) => passkeys,
        Ok(AccountPasskeyState::Disabled) => return Err(ApiError::NotFound),
        Err(e) => {
            error!("Passkey state integrity error on rename: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    };
    if !passkeys.iter().any(|pk| pk.id == passkey_id) {
        return Err(ApiError::NotFound);
    }

    let deployment = data.app_mode.to_string();
    let updated = data
        .db
        .rename_passkey_atomic(
            PasskeyRenameCommit {
                user_id: fresh_user.uuid,
                project_id: fresh_user.project_id,
                caller_session_id: durable_session.session_id,
                passkey_id,
                new_label: &validated_label,
            },
            &deployment,
            &data.enclave_key,
            Utc::now().timestamp(),
        )
        .map_err(map_rename_db_error)?;

    let response = PasskeyRenameResponse {
        passkey: PasskeyMetadata::from(&updated),
    };
    encrypt_response(&data, &session_id, &response).await
}

fn map_rename_db_error(err: DBError) -> ApiError {
    if err.is_retryable_conflict() {
        return ApiError::Conflict;
    }
    match err {
        DBError::InvalidSessionState | DBError::UserNotFound => ApiError::InvalidJwt,
        DBError::StaleCredentialState => ApiError::Conflict,
        DBError::UserPasskeyError(UserPasskeyError::NotFound) => ApiError::NotFound,
        DBError::UserPasskeyError(UserPasskeyError::InvalidLabel) => ApiError::BadRequest,
        other => {
            error!("Failed to rename passkey: {:?}", other);
            ApiError::InternalServerError
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn delete_passkey(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Extension(durable_session): Extension<DurableUserSession>,
    headers: HeaderMap,
    Path(passkey_id): Path<Uuid>,
    Decrypted(request): Decrypted<PasskeyDeleteRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let _webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
    let caller_session_id = durable_session.session_id;
    data.rate_limits.storage_crud.check(user.uuid)?;

    if auth_context.method != AuthMethod::PasswordPasskey {
        return Err(ApiError::BadRequest);
    }

    let grant = data
        .passkey_step_up_grants()
        .consume(
            &request.step_up_token,
            session_id.session_id(),
            user.uuid,
            caller_session_id,
            StepUpAction::DeletePasskey,
        )
        .ok_or(ApiError::Unauthorized)?;

    let fresh_user = load_fresh_user_for_passkeys(&data, &user)?;
    if fresh_user.project_id != grant.project_id
        || fresh_user.email != grant.expected_email
        || fresh_user.password_enc.as_deref() != Some(grant.expected_password_enc.as_slice())
    {
        return Err(ApiError::Conflict);
    }

    let passkeys = match data.inspect_account_passkey_state(&fresh_user) {
        Ok(AccountPasskeyState::Enabled { passkeys }) => passkeys,
        Ok(AccountPasskeyState::Disabled) => return Err(ApiError::NotFound),
        Err(e) => {
            error!("Passkey state integrity error on delete: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    };

    let step_up_passkey_exists = find_matching_passkey(
        &passkeys,
        fresh_user.uuid,
        fresh_user.project_id,
        &data.enclave_key,
        grant.passkey_id,
        &grant.credential_lookup_hash,
    )
    .map_err(|_| ApiError::InternalServerError)?
    .is_some();
    if !step_up_passkey_exists {
        return Err(ApiError::Conflict);
    }

    let target_passkey = passkeys
        .iter()
        .find(|pk| pk.id == passkey_id)
        .ok_or(ApiError::NotFound)?;

    let target_lookup_hash = passkey_credential_lookup_hash(
        &data.enclave_key,
        fresh_user.project_id,
        fresh_user.uuid,
        &target_passkey.rp_id,
        &target_passkey.credential_id,
    )
    .map_err(|_| ApiError::InternalServerError)?;

    let deployment = data.app_mode.to_string();
    let is_last_passkey = passkeys.len() == 1;

    let response = if !is_last_passkey {
        let now = Utc::now().timestamp();
        let outcome = data
            .db
            .delete_passkey_atomic(
                fresh_user.uuid,
                fresh_user.project_id,
                caller_session_id,
                grant.expected_email.as_deref(),
                &grant.expected_password_enc,
                grant.passkey_id,
                &grant.credential_lookup_hash,
                passkey_id,
                target_lookup_hash.as_bytes(),
                &deployment,
                &data.enclave_key,
                now,
            )
            .map_err(map_delete_db_error)?;

        notify_passkey_changed(&data, &fresh_user, PasskeyEvent::Removed);

        PasskeyDeleteResponse {
            deleted_id: passkey_id,
            remaining_passkeys: outcome.remaining_passkeys,
            revoked_sessions: outcome.revoked_sessions,
            current_session_revoked: outcome.current_session_revoked,
            access_token: None,
            refresh_token: None,
        }
    } else {
        // Removing the final passkey disables 2FA: verify the seed through
        // both the verified step-up password snapshot and the active session,
        // re-seal a standalone `password` wrap, and mint fresh `Password` tokens.
        let target_seed = decrypt_seed_with_passkey(
            &data,
            &fresh_user,
            &grant.verified_password_verifier,
            &target_passkey.rp_id,
            &target_passkey.credential_id,
            &target_passkey.public_key_data,
        )
        .map_err(|err| match err {
            PasskeyWrapUnwrapError::MissingOrInvalid => ApiError::Conflict,
            PasskeyWrapUnwrapError::Internal => ApiError::InternalServerError,
        })?;
        let session_seed = data
            .decrypt_seed_for_auth_context(&fresh_user, &auth_context)
            .map_err(|_| ApiError::Conflict)?;
        if *target_seed != *session_seed {
            error!("Last passkey seed wrap disagreed with active session seed wrap");
            return Err(ApiError::InternalServerError);
        }

        let new_password_wrapping = data
            .new_password_seed_wrapping_for_user(
                &fresh_user,
                &grant.verified_password_verifier,
                &target_seed,
            )
            .map_err(|e| {
                error!(
                    "Failed to re-seal standalone password wrap on last-passkey delete: {:?}",
                    e
                );
                ApiError::InternalServerError
            })?;

        let new_auth_context = data
            .password_auth_context_for_user(&fresh_user, &grant.verified_password_verifier)
            .map_err(|_| ApiError::InternalServerError)?;

        let client_app = ClientApp::from_headers(&headers).map(|app| app.as_str().to_owned());
        let prepared_session =
            prepare_durable_user_session(&fresh_user, &new_auth_context, &data, client_app, None)?;

        let now = prepared_session.approved_at;
        let outcome = data
            .db
            .delete_last_passkey_atomic(
                fresh_user.uuid,
                fresh_user.project_id,
                caller_session_id,
                grant.expected_email.as_deref(),
                &grant.expected_password_enc,
                grant.passkey_id,
                &grant.credential_lookup_hash,
                passkey_id,
                target_lookup_hash.as_bytes(),
                new_password_wrapping,
                &prepared_session.row,
                &deployment,
                &data.enclave_key,
                now,
            )
            .map_err(map_delete_db_error)?;

        notify_passkey_changed(&data, &fresh_user, PasskeyEvent::Disabled);

        let (_sid, access_token, refresh_token) =
            sign_durable_user_tokens(&fresh_user, &new_auth_context, &data, &prepared_session)?;

        PasskeyDeleteResponse {
            deleted_id: passkey_id,
            remaining_passkeys: 0,
            revoked_sessions: outcome.revoked_sessions,
            current_session_revoked: outcome.current_session_revoked,
            access_token: Some(access_token.token),
            refresh_token: Some(refresh_token.token),
        }
    };

    encrypt_response(&data, &session_id, &response).await
}

fn map_delete_db_error(err: DBError) -> ApiError {
    if err.is_retryable_conflict() {
        return ApiError::Conflict;
    }
    match err {
        DBError::InvalidSessionState | DBError::UserNotFound => ApiError::InvalidJwt,
        DBError::UserPasskeyError(UserPasskeyError::NotFound) => ApiError::NotFound,
        DBError::StaleCredentialState => ApiError::Conflict,
        DBError::AuthSessionCapacity => ApiError::TooManyRequests,
        other => {
            error!("Failed to delete passkey: {:?}", other);
            ApiError::InternalServerError
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passkey_rename_maps_caller_session_contention_and_inventory_errors() {
        use diesel::result::{DatabaseErrorKind, Error as DieselError};
        let deadlock = DBError::QueryError(DieselError::DatabaseError(
            DatabaseErrorKind::Unknown,
            Box::new("deadlock detected".to_owned()),
        ));
        let serialization = DBError::QueryError(DieselError::DatabaseError(
            DatabaseErrorKind::SerializationFailure,
            Box::new("could not serialize access".to_owned()),
        ));
        assert!(matches!(map_rename_db_error(deadlock), ApiError::Conflict));
        assert!(matches!(
            map_rename_db_error(serialization),
            ApiError::Conflict
        ));
        assert!(matches!(
            map_rename_db_error(DBError::StaleCredentialState),
            ApiError::Conflict
        ));
        assert!(matches!(
            map_rename_db_error(DBError::InvalidSessionState),
            ApiError::InvalidJwt
        ));
        assert!(matches!(
            map_rename_db_error(DBError::UserNotFound),
            ApiError::InvalidJwt
        ));
        assert!(matches!(
            map_rename_db_error(DBError::UserPasskeyError(UserPasskeyError::NotFound)),
            ApiError::NotFound
        ));
        assert!(matches!(
            map_rename_db_error(DBError::UserPasskeyError(UserPasskeyError::InvalidLabel)),
            ApiError::BadRequest
        ));
    }

    #[test]
    fn passkey_delete_reports_contention_as_a_retryable_conflict() {
        use crate::models::users::UserError;
        use diesel::result::{DatabaseErrorKind, Error as DieselError};
        let deadlock = DBError::UserError(UserError::DatabaseError(DieselError::DatabaseError(
            DatabaseErrorKind::Unknown,
            Box::new("deadlock detected".to_owned()),
        )));
        assert!(matches!(map_delete_db_error(deadlock), ApiError::Conflict));
        assert!(matches!(
            map_delete_db_error(DBError::StaleCredentialState),
            ApiError::Conflict
        ));
    }

    #[test]
    fn step_up_commit_never_reports_contention_as_an_auth_failure() {
        use diesel::result::{DatabaseErrorKind, Error as DieselError};
        let deadlock = DBError::QueryError(DieselError::DatabaseError(
            DatabaseErrorKind::Unknown,
            Box::new("deadlock detected".to_owned()),
        ));
        let serialization = DBError::QueryError(DieselError::DatabaseError(
            DatabaseErrorKind::SerializationFailure,
            Box::new("could not serialize access".to_owned()),
        ));
        assert!(matches!(
            map_step_up_commit_error(deadlock),
            ApiError::Conflict
        ));
        assert!(matches!(
            map_step_up_commit_error(serialization),
            ApiError::Conflict
        ));
        assert!(matches!(
            map_step_up_commit_error(DBError::StaleCredentialState),
            ApiError::Conflict
        ));
        assert!(matches!(
            map_step_up_commit_error(DBError::InvalidSessionState),
            ApiError::InvalidJwt
        ));
    }

    #[test]
    fn enroll_db_error_maps_deadline_and_pg_timeouts_to_service_unavailable() {
        use diesel::result::{DatabaseErrorKind, Error as DieselError};
        let lock_timeout = DBError::QueryError(DieselError::DatabaseError(
            DatabaseErrorKind::Unknown,
            Box::new("canceling statement due to lock timeout".to_owned()),
        ));
        let statement_timeout = DBError::QueryError(DieselError::DatabaseError(
            DatabaseErrorKind::Unknown,
            Box::new("canceling statement due to statement timeout".to_owned()),
        ));
        assert!(matches!(
            map_enroll_db_error(DBError::DeadlineExceeded),
            ApiError::ServiceUnavailable
        ));
        assert!(matches!(
            map_enroll_db_error(lock_timeout),
            ApiError::ServiceUnavailable
        ));
        assert!(matches!(
            map_enroll_db_error(statement_timeout),
            ApiError::ServiceUnavailable
        ));
    }

    fn sample_metadata(label: &str) -> PasskeyMetadata {
        let timestamp = DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        PasskeyMetadata {
            id: Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap(),
            label: label.to_owned(),
            cose_alg: "es256".to_owned(),
            created_at: timestamp,
            last_used_at: Some(timestamp),
            backup_eligible: true,
            backup_state: false,
            transports: vec!["internal".to_owned()],
        }
    }

    #[test]
    fn passkey_metadata_and_rename_request_redact_labels_in_debug() {
        let metadata_label = "personal-macbook-touch-id-marker";
        let rename_label = "renamed-hardware-key-marker";
        let access_marker = "register-finish-access-marker";
        let refresh_marker = "register-finish-refresh-marker";

        let metadata = sample_metadata(metadata_label);
        let list_response = PasskeyListResponse {
            passkeys: vec![metadata.clone()],
        };
        let rename_response = PasskeyRenameResponse {
            passkey: metadata.clone(),
        };
        let register_response = PasskeyRegisterFinishResponse {
            passkey: metadata.clone(),
            user_verified: true,
            access_token: Some(access_marker.to_owned()),
            refresh_token: Some(refresh_marker.to_owned()),
        };
        let rename_request = PasskeyRenameRequest {
            label: rename_label.to_owned(),
        };

        for formatted in [
            format!("{metadata:?}"),
            format!("{metadata:#?}"),
            format!("{list_response:?}"),
            format!("{list_response:#?}"),
            format!("{rename_response:?}"),
            format!("{rename_response:#?}"),
            format!("{register_response:?}"),
            format!("{register_response:#?}"),
            format!("{rename_request:?}"),
            format!("{rename_request:#?}"),
        ] {
            assert!(!formatted.contains(metadata_label));
            assert!(!formatted.contains(rename_label));
            assert!(!formatted.contains(access_marker));
            assert!(!formatted.contains(refresh_marker));
            assert!(formatted.contains("[redacted]"));
        }
    }

    #[test]
    fn passkey_metadata_and_rename_request_preserve_json_wire_format() {
        let label = "Work YubiKey 5";
        let metadata = sample_metadata(label);
        let encoded = serde_json::to_value(&metadata).unwrap();
        assert_eq!(encoded["id"], "11111111-2222-3333-4444-555555555555");
        assert_eq!(encoded["label"], label);
        assert_eq!(encoded["cose_alg"], "es256");
        assert_eq!(encoded["backup_eligible"], true);
        assert_eq!(encoded["backup_state"], false);
        assert_eq!(encoded["transports"], serde_json::json!(["internal"]));

        let decoded: PasskeyRenameRequest =
            serde_json::from_value(serde_json::json!({ "label": label })).unwrap();
        assert_eq!(decoded.label, label);
    }
}
