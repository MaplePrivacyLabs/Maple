use std::fmt;
use std::sync::Arc;

use axum::{
    extract::State, http::HeaderMap, middleware::from_fn_with_state, response::Response,
    routing::post, Extension, Router,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tracing::error;
use uuid::Uuid;
use webauthn_rs_core::proto::{PublicKeyCredentialCreationOptions, RegisterPublicKeyCredential};
use zeroize::Zeroizing;

use crate::client_app::ClientApp;
use crate::db::DBError;
use crate::jwt::{prepare_durable_user_session, sign_durable_user_tokens, AuthContext, AuthMethod};
use crate::models::user_passkeys::{
    validate_passkey_label, NewUserPasskey, UserPasskey, UserPasskeyError,
};
use crate::models::users::User;
use crate::passkeys::{
    canonical_public_key_bytes, cose_algorithm_name, transport_names, transports_for_storage,
    ChallengeStoreError, PendingPasskeyChallenge, PendingRegistrationChallenge,
};
use crate::seed_wrapping::{
    compute_password_passkey_auth_binding, new_password_passkey_seed_wrapping, PasswordPasskeyFacts,
};
use crate::web::encryption_middleware::{
    decrypt_request, encrypt_response, Decrypted, TransportSession,
};
use crate::{ApiError, AppState, Error};

pub fn router(app_state: Arc<AppState>) -> Router<()> {
    Router::new()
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
        .with_state(app_state)
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeyRegisterStartRequest {
    pub current_password: String,
    pub label: String,
}

impl fmt::Debug for PasskeyRegisterStartRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyRegisterStartRequest")
            .field("current_password", &"[redacted]")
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

#[derive(Debug, Clone, Serialize)]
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

#[derive(Serialize)]
pub struct PasskeyRegisterFinishResponse {
    pub passkey: PasskeyMetadata,
    pub user_verified: bool,
    pub access_token: String,
    pub refresh_token: String,
}

impl fmt::Debug for PasskeyRegisterFinishResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasskeyRegisterFinishResponse")
            .field("passkey", &self.passkey)
            .field("user_verified", &self.user_verified)
            .field("access_token", &"[redacted]")
            .field("refresh_token", &"[redacted]")
            .finish()
    }
}

pub async fn register_start(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Decrypted(request): Decrypted<PasskeyRegisterStartRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
    let validated_label =
        validate_passkey_label(&request.label).map_err(|_| ApiError::BadRequest)?;

    if auth_context.method != AuthMethod::Password {
        return Err(ApiError::BadRequest);
    }

    let fresh_user = data.db.get_user_by_uuid(user.uuid).map_err(|e| match e {
        DBError::UserNotFound => ApiError::InvalidJwt,
        other => {
            error!(
                "Failed to load account for passkey registration start: {:?}",
                other
            );
            ApiError::InternalServerError
        }
    })?;
    if fresh_user.project_id != user.project_id
        || fresh_user.is_guest()
        || fresh_user.password_enc.is_none()
    {
        return Err(ApiError::BadRequest);
    }

    let has_oauth = data
        .user_has_any_oauth_state(fresh_user.uuid)
        .map_err(|_| ApiError::InternalServerError)?;
    if has_oauth {
        return Err(ApiError::BadRequest);
    }

    // Until ticket 004 adds 2nd+ passkey step-up, only first-passkey
    // enrollment is accepted on this route.
    let has_passkeys = data
        .user_has_any_passkey_state(fresh_user.uuid)
        .map_err(|_| ApiError::InternalServerError)?;
    if has_passkeys {
        return Err(ApiError::Conflict);
    }

    data.rate_limits.passkey_challenge.check(fresh_user.uuid)?;
    let pw_reservation = data.rate_limits.password_stepup.reserve(fresh_user.uuid)?;

    let snapshot = match data
        .verify_user_password(&fresh_user, request.current_password)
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

    // Confirm the verified password snapshot still opens the account's
    // standalone password wrap before issuing a WebAuthn registration challenge.
    let step1_context = match data.password_auth_context_for_user(&fresh_user, &snapshot.verifier) {
        Ok(context) => context,
        Err(_) => {
            pw_reservation.release();
            return Err(ApiError::InternalServerError);
        }
    };
    match data.verify_seed_wrap_for_auth_context(&fresh_user, &step1_context) {
        Ok(()) => pw_reservation.release(),
        Err(Error::AuthenticationError) => return Err(ApiError::InvalidUsernameOrPassword),
        Err(other) => {
            pw_reservation.release();
            error!(
                "Passkey registration failed to verify standalone seed wrap: {:?}",
                other
            );
            return Err(ApiError::InternalServerError);
        }
    }

    let email = fresh_user.get_email().ok_or(ApiError::BadRequest)?;
    let display_name = fresh_user
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(email);

    let (public_key_options, registration_state) = webauthn
        .start_registration(fresh_user.uuid, email, display_name, Vec::new())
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
                label: validated_label,
                verified_password_verifier: snapshot.verifier,
                expected_password_enc: snapshot.password_enc,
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
    headers: HeaderMap,
    Decrypted(request): Decrypted<PasskeyRegisterFinishRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let webauthn = data.webauthn().ok_or(ApiError::ServiceUnavailable)?;
    data.rate_limits.passkey_assertion.check(user.uuid)?;

    // Consume atomically before verifying the attestation so a failed or
    // replayed response can never reuse the challenge.
    let pending = data
        .passkey_challenges()
        .consume_registration(&request.challenge_id, session_id.session_id(), user.uuid)
        .ok_or(ApiError::BadRequest)?;

    let credential = webauthn
        .finish_registration(&request.credential, &pending.registration_state)
        .map_err(|_| ApiError::BadRequest)?;

    let canonical_public_key =
        canonical_public_key_bytes(&credential.cred).map_err(|_| ApiError::BadRequest)?;
    let cose_alg = cose_algorithm_name(credential.cred.type_).map_err(|_| ApiError::BadRequest)?;
    let transports = transports_for_storage(credential.transports.as_deref());

    let fresh_user = data.db.get_user_by_uuid(user.uuid).map_err(|e| match e {
        DBError::UserNotFound => ApiError::InvalidJwt,
        other => {
            error!(
                "Failed to load account for passkey registration finish: {:?}",
                other
            );
            ApiError::InternalServerError
        }
    })?;
    if fresh_user.project_id != pending.project_id
        || fresh_user.password_enc.as_deref() != Some(pending.expected_password_enc.as_slice())
    {
        return Err(ApiError::Conflict);
    }

    let step1_auth_context = data
        .password_auth_context_for_user(&fresh_user, &pending.verified_password_verifier)
        .map_err(|_| ApiError::InternalServerError)?;
    let plaintext_seed = Zeroizing::new(
        data.decrypt_seed_for_auth_context(&fresh_user, &step1_auth_context)
            .map_err(|_| ApiError::Conflict)?,
    );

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
    let auth_binding = compute_password_passkey_auth_binding(
        &data.enclave_key,
        fresh_user.project_id,
        fresh_user.uuid,
        &facts,
    )
    .map_err(|_| ApiError::InternalServerError)?;
    let new_auth_context = AuthContext::new(
        AuthMethod::PasswordPasskey,
        fresh_user.project_id,
        *auth_binding.as_bytes(),
    );

    let passkey_id = Uuid::new_v4();
    let new_passkey = NewUserPasskey {
        id: passkey_id,
        project_id: fresh_user.project_id,
        user_id: fresh_user.uuid,
        rp_id: webauthn.rp_id().to_owned(),
        credential_id: credential.cred_id,
        cose_alg: cose_alg.to_owned(),
        public_key_data: canonical_public_key,
        sign_count: i64::from(credential.counter),
        transports,
        backup_eligible: credential.backup_eligible,
        backup_state: credential.backup_state,
        label: pending.label,
    };

    let client_app = ClientApp::from_headers(&headers).map(|app| app.as_str().to_owned());
    let prepared_session = prepare_durable_user_session(
        &fresh_user,
        &new_auth_context,
        &data,
        client_app,
        Some(passkey_id),
    )?;

    let deployment = data.app_mode.to_string();
    let now = prepared_session.approved_at;
    let enrolled = data
        .db
        .enroll_first_passkey_atomic(
            fresh_user.uuid,
            fresh_user.project_id,
            &pending.expected_password_enc,
            new_passkey,
            new_wrapping,
            &prepared_session.row,
            &deployment,
            &data.enclave_key,
            now,
        )
        .map_err(|err| match err {
            DBError::StaleCredentialState
            | DBError::UserPasskeyError(UserPasskeyError::CredentialAlreadyEnrolled)
            | DBError::UserPasskeyError(UserPasskeyError::LimitExceeded) => ApiError::Conflict,
            DBError::UserPasskeyError(UserPasskeyError::InvalidLabel) => ApiError::BadRequest,
            DBError::AuthSessionCapacity => ApiError::TooManyRequests,
            other => {
                error!("Failed to commit first passkey enrollment: {:?}", other);
                ApiError::InternalServerError
            }
        })?;

    let (_sid, access_token, refresh_token) =
        sign_durable_user_tokens(&fresh_user, &new_auth_context, &data, &prepared_session)?;

    let response = PasskeyRegisterFinishResponse {
        passkey: PasskeyMetadata::from(&enrolled),
        user_verified: credential.user_verified,
        access_token: access_token.token,
        refresh_token: refresh_token.token,
    };
    encrypt_response(&data, &session_id, &response).await
}
