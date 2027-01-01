use std::{fmt, str::FromStr, sync::Arc};

use axum::{
    extract::{Path, State},
    middleware::from_fn_with_state,
    response::Response,
    routing::{get, post},
    Extension, Router,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::{
    auth_sessions::{
        managed_host_logout_pop_message, managed_host_redeem_pop_message,
        managed_host_refresh_pop_message, new_managed_host_session_record, validate_device_name,
        validate_host_public_key, verify_managed_host_pop, DurableUserSession, HostProofAlgorithm,
        RevocationReason, SessionBinding, SessionCategory, STALE_SESSION_RETENTION_SECS,
    },
    db::DBError,
    jwt::{
        issue_managed_host_handoff_grant, issue_managed_host_tokens, validate_jwt,
        validate_managed_host_handoff_grant, validate_token, TRANSPORT_V2_MANAGED_HOST_REFRESH,
    },
    models::{
        auth_sessions::{
            ManagedHostRefreshOutcome, NewAuthSessionRow, RevokeAnySessionOutcome,
            RevokeSessionOutcome,
        },
        users::User,
    },
    provider_cache::CacheNamespaceRoot,
    transport_v2::{
        account::{AccountAuth, AccountDiagnostic},
        crypto::SessionId,
        envelope::{Credential, CredentialKind, RequestId},
    },
    unreadable_sessions,
    web::encryption_middleware::{decrypt_request, encrypt_response, Decrypted, TransportSession},
    ApiError, AppState,
};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagedHostGrantRequest {
    pub target_session_id: String,
    pub target_request_id: RequestId,
    pub host_public_key: String,
    #[serde(default)]
    pub proof_algorithm: HostProofAlgorithm,
    #[serde(default)]
    pub device_name: Option<String>,
}

#[derive(Serialize)]
pub struct ManagedHostGrantResponse {
    pub grant: String,
    pub session_id: Uuid,
    pub expires_at: u64,
}

impl fmt::Debug for ManagedHostGrantResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedHostGrantResponse")
            .field("grant", &"[redacted]")
            .field("session_id", &self.session_id)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Clone, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct ManagedHostRedeemRequest {
    pub grant: String,
    pub signature: String,
    #[zeroize(skip)]
    #[serde(default)]
    pub proof_algorithm: HostProofAlgorithm,
}

impl fmt::Debug for ManagedHostRedeemRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedHostRedeemRequest")
            .field("grant", &"[redacted]")
            .field("signature", &"[redacted]")
            .field("proof_algorithm", &self.proof_algorithm)
            .finish()
    }
}

#[derive(Serialize)]
pub struct ManagedHostAuthResponse {
    pub id: Uuid,
    pub email: Option<String>,
    pub session_id: Uuid,
    pub category: &'static str,
    pub access_token: String,
    pub refresh_token: String,
    pub inactivity_expires_at: i64,
    pub absolute_expires_at: i64,
}

impl fmt::Debug for ManagedHostAuthResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedHostAuthResponse")
            .field("id", &self.id)
            .field("session_id", &self.session_id)
            .field("category", &self.category)
            .field("access_token", &"[redacted]")
            .field("refresh_token", &"[redacted]")
            .field("inactivity_expires_at", &self.inactivity_expires_at)
            .field("absolute_expires_at", &self.absolute_expires_at)
            .finish()
    }
}

#[derive(Clone, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct ManagedHostRefreshRequest {
    pub signature: String,
    #[zeroize(skip)]
    #[serde(default)]
    pub proof_algorithm: HostProofAlgorithm,
}

impl fmt::Debug for ManagedHostRefreshRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedHostRefreshRequest")
            .field("signature", &"[redacted]")
            .field("proof_algorithm", &self.proof_algorithm)
            .finish()
    }
}

#[derive(Serialize)]
pub struct ManagedHostRefreshResponse {
    pub access_token: String,
    pub refresh_token: String,
    pub inactivity_expires_at: i64,
    pub absolute_expires_at: i64,
}

impl fmt::Debug for ManagedHostRefreshResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedHostRefreshResponse")
            .field("access_token", &"[redacted]")
            .field("refresh_token", &"[redacted]")
            .field("inactivity_expires_at", &self.inactivity_expires_at)
            .field("absolute_expires_at", &self.absolute_expires_at)
            .finish()
    }
}

#[derive(Clone, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(deny_unknown_fields)]
pub struct ManagedHostLogoutRequest {
    pub signature: String,
    #[zeroize(skip)]
    #[serde(default)]
    pub proof_algorithm: HostProofAlgorithm,
}

impl fmt::Debug for ManagedHostLogoutRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedHostLogoutRequest")
            .field("signature", &"[redacted]")
            .field("proof_algorithm", &self.proof_algorithm)
            .finish()
    }
}

#[derive(Debug, Serialize)]
pub struct ManagedHostLogoutResponse {
    pub session_id: Uuid,
    pub revoked_at: i64,
}

#[derive(Debug, Serialize)]
pub struct ManagedHostGrantSummary {
    pub session_id: Uuid,
    pub category: &'static str,
    pub host_public_key: String,
    pub device_name: Option<String>,
    pub approved_at: i64,
    pub last_refreshed_at: i64,
    pub inactivity_expires_at: i64,
    pub absolute_expires_at: i64,
    pub revoked_at: Option<i64>,
}

#[derive(Debug, Serialize)]
pub struct ManagedHostListResponse {
    pub hosts: Vec<ManagedHostGrantSummary>,
}

#[derive(Debug, Serialize)]
pub struct RevokeManagedHostResponse {
    pub session_id: Uuid,
    pub revoked_at: i64,
}

#[derive(Debug, Serialize)]
pub struct SessionSummary {
    pub session_id: Uuid,
    pub category: &'static str,
    pub is_current: bool,
    pub is_active: bool,
    pub client_app: Option<String>,
    pub device_name: Option<String>,
    pub host_public_key: Option<String>,
    pub approved_at: i64,
    pub last_refreshed_at: i64,
    pub inactivity_expires_at: i64,
    pub absolute_expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub revocation_reason: Option<RevocationReason>,
}

#[derive(Debug, Serialize)]
pub struct SessionListResponse {
    pub sessions: Vec<SessionSummary>,
}

#[derive(Debug, Serialize)]
pub struct RevokeSessionResponse {
    pub session_id: Uuid,
    pub category: &'static str,
    pub revoked_at: i64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RevokeOtherSessionsRequest {
    #[serde(default)]
    pub include_managed_hosts: bool,
}

#[derive(Debug, Serialize)]
pub struct RevokeOtherSessionsResponse {
    pub revoked_count: u64,
    pub revoked_user_count: u64,
    pub revoked_managed_host_count: u64,
    pub revoked_at: i64,
}

pub(crate) fn router(app_state: Arc<AppState>) -> Router<()> {
    let user_only = Router::new()
        .route(
            "/auth/managed-host/grant",
            post(create_managed_host_grant).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<ManagedHostGrantRequest>,
            )),
        )
        .route(
            "/v1/managed-hosts",
            get(list_managed_hosts)
                .layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/v1/managed-hosts/:session_id/revoke",
            post(revoke_managed_host)
                .layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/v1/sessions",
            get(list_sessions).layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/v1/sessions/revoke-others",
            post(revoke_other_sessions).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<RevokeOtherSessionsRequest>,
            )),
        )
        .route(
            "/v1/sessions/:session_id/revoke",
            post(revoke_session)
                .layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route_layer(from_fn_with_state(app_state.clone(), validate_jwt));

    let guest_auth = Router::new()
        .route(
            "/auth/managed-host/redeem",
            post(redeem_managed_host).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<ManagedHostRedeemRequest>,
            )),
        )
        .route(
            "/auth/managed-host/refresh",
            post(refresh_managed_host).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<ManagedHostRefreshRequest>,
            )),
        )
        .route(
            "/auth/managed-host/logout",
            post(logout_managed_host).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<ManagedHostLogoutRequest>,
            )),
        );

    user_only.merge(guest_auth).with_state(app_state)
}

async fn create_managed_host_grant(
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    durable_session: Option<Extension<DurableUserSession>>,
    Decrypted(request): Decrypted<ManagedHostGrantRequest>,
) -> Result<Response, ApiError> {
    // Issuing a managed-host grant requires a durable user session so
    // redemption can enforce that the issuing session remained active.
    let issuing_user_sid = durable_session
        .map(|Extension(s)| s.session_id)
        .ok_or(ApiError::InvalidJwt)?;
    let target_session_id =
        SessionId::from_str(&request.target_session_id).map_err(|_| ApiError::BadRequest)?;
    validate_host_public_key(request.proof_algorithm, &request.host_public_key)?;
    validate_device_name(request.device_name.as_deref())?;

    let mut issued = issue_managed_host_handoff_grant(
        &user,
        issuing_user_sid,
        target_session_id,
        request.target_request_id,
        request.proof_algorithm,
        &request.host_public_key,
        request.device_name.as_deref(),
        &app_state,
    )?;
    let expires_at =
        u64::try_from(issued.expires_at.timestamp()).map_err(|_| ApiError::InternalServerError)?;
    let response = ManagedHostGrantResponse {
        grant: issued.grant.clone(),
        session_id: issued.session_id,
        expires_at,
    };
    let encrypted = encrypt_response(&app_state, &session, &response).await;
    issued.grant.zeroize();
    encrypted
}

async fn redeem_managed_host(
    account: AccountDiagnostic,
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(request_id): Extension<RequestId>,
    credential: Option<Extension<Credential>>,
    cache_root: Option<Extension<CacheNamespaceRoot>>,
    Decrypted(request): Decrypted<ManagedHostRedeemRequest>,
) -> Result<Response, ApiError> {
    if credential.is_some() || cache_root.is_some() {
        return Err(ApiError::BadRequest);
    }

    let session_id = session.session_id();
    let validated =
        validate_managed_host_handoff_grant(&request.grant, session_id, request_id, &app_state)?;

    if request.proof_algorithm != validated.proof_algorithm {
        return Err(ApiError::InvalidJwt);
    }

    let pop_message = managed_host_redeem_pop_message(
        &request.grant,
        session_id,
        request_id,
        &validated.host_public_key,
    );
    verify_managed_host_pop(
        validated.proof_algorithm,
        &validated.host_public_key,
        &pop_message,
        &request.signature,
    )?;
    if !app_state.allows_project(validated.project_id) {
        return Err(ApiError::InvalidJwt);
    }

    let now = Utc::now().timestamp();
    let refresh_jti = Uuid::new_v4();
    let deployment = app_state.app_mode.to_string();
    let record = new_managed_host_session_record(
        validated.grant_id,
        validated.user_id,
        validated.project_id,
        deployment.clone(),
        validated.proof_algorithm,
        validated.host_public_key.clone(),
        refresh_jti,
        validated.device_name.clone(),
        now,
    );
    let binding = SessionBinding {
        session_id: record.session_id,
        user_id: record.user_id,
        project_id: record.project_id,
        deployment: &deployment,
        category: SessionCategory::ManagedWorkHost,
    };
    let ciphertext = binding
        .seal(&app_state.enclave_key, &record)
        .map_err(|_| ApiError::InternalServerError)?;
    let row = NewAuthSessionRow::from_sealed(&record, ciphertext)
        .map_err(|_| ApiError::InternalServerError)?;

    let worker = app_state.clone();
    let user = tokio::task::spawn_blocking(move || -> Result<User, ApiError> {
        worker
            .db
            .redeem_managed_host_auth_session(
                validated.issuing_user_sid,
                validated.user_id,
                validated.project_id,
                &deployment,
                &worker.enclave_key,
                &row,
                now,
            )
            .map_err(|err| match err {
                DBError::AuthSessionCapacity => ApiError::TooManyRequests,
                DBError::RemoteEnrollmentForbidden => ApiError::Forbidden,
                DBError::AuthSessionAlreadyExists
                | DBError::InvalidSessionState
                | DBError::UserNotFound => ApiError::InvalidJwt,
                _ => ApiError::InternalServerError,
            })?;
        worker.auth_user(validated.user_id)
    })
    .await
    .map_err(|_| ApiError::InternalServerError)??;

    let (access, refresh) = issue_managed_host_tokens(
        &user,
        record.session_id,
        validated.proof_algorithm,
        &validated.host_public_key,
        refresh_jti,
        record.effective_expiry(),
        &app_state,
    )?;

    let absolute_expires_at = record
        .absolute_expires_at
        .ok_or(ApiError::InternalServerError)?;
    account.authenticated(&user, AccountAuth::ManagedHandoff);
    let response = ManagedHostAuthResponse {
        id: user.uuid,
        email: user.email,
        session_id: record.session_id,
        category: SessionCategory::ManagedWorkHost.as_str(),
        access_token: access.token,
        refresh_token: refresh.token,
        inactivity_expires_at: record.inactivity_expires_at,
        absolute_expires_at,
    };
    encrypt_response(&app_state, &session, &response).await
}

async fn refresh_managed_host(
    account: AccountDiagnostic,
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(request_id): Extension<RequestId>,
    credential: Option<Extension<Credential>>,
    Decrypted(request): Decrypted<ManagedHostRefreshRequest>,
) -> Result<Response, ApiError> {
    let refresh_token = credential
        .map(|Extension(c)| c)
        .filter(|c| c.kind() == CredentialKind::Resumption)
        .map(|c| c.value().to_owned())
        .ok_or(ApiError::InvalidJwt)?;

    let claims = validate_token(
        &refresh_token,
        &app_state,
        TRANSPORT_V2_MANAGED_HOST_REFRESH,
    )?;
    if claims.token_format.is_some()
        || claims.auth_method.is_some()
        || claims.auth_binding.is_some()
        || claims.category.as_deref() != Some(SessionCategory::ManagedWorkHost.as_str())
    {
        return Err(ApiError::InvalidJwt);
    }

    let user_id = Uuid::parse_str(&claims.sub).map_err(|_| ApiError::InvalidJwt)?;
    let project_id = claims.project_id.ok_or(ApiError::InvalidJwt)?;
    let sid_str = claims.session_id.as_deref().ok_or(ApiError::InvalidJwt)?;
    let session_id = Uuid::parse_str(sid_str).map_err(|_| ApiError::InvalidJwt)?;
    let jti_str = claims.token_id.as_deref().ok_or(ApiError::InvalidJwt)?;
    let presented_jti = Uuid::parse_str(jti_str).map_err(|_| ApiError::InvalidJwt)?;
    let host_public_key = claims
        .host_public_key
        .as_deref()
        .ok_or(ApiError::InvalidJwt)?
        .to_owned();
    if user_id.is_nil()
        || session_id.is_nil()
        || presented_jti.is_nil()
        || session_id.to_string() != sid_str
        || presented_jti.to_string() != jti_str
    {
        return Err(ApiError::InvalidJwt);
    }

    let proof_algorithm = claims.proof_algorithm.unwrap_or_default();
    if request.proof_algorithm != proof_algorithm {
        return Err(ApiError::InvalidJwt);
    }

    // Verify host PoP BEFORE any database state mutation or reuse revocation,
    // so an attacker without the host key cannot trigger spurious rotation or DoS.
    let pop_message = managed_host_refresh_pop_message(
        &refresh_token,
        session.session_id(),
        request_id,
        &host_public_key,
    );
    verify_managed_host_pop(
        proof_algorithm,
        &host_public_key,
        &pop_message,
        &request.signature,
    )?;

    let user = app_state.auth_user(user_id)?;
    if user.project_id != project_id {
        return Err(ApiError::InvalidJwt);
    }

    let new_refresh_jti = Uuid::new_v4();
    let now = Utc::now().timestamp();
    let deployment = app_state.app_mode.to_string();
    let worker = app_state.clone();
    let host_key_for_db = host_public_key.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        worker.db.refresh_managed_host_auth_session(
            session_id,
            user_id,
            project_id,
            &deployment,
            &worker.enclave_key,
            &host_key_for_db,
            presented_jti,
            new_refresh_jti,
            now,
        )
    })
    .await
    .map_err(|_| ApiError::InternalServerError)?
    .map_err(|err| match err {
        DBError::InvalidSessionState | DBError::UserNotFound => ApiError::InvalidJwt,
        _ => ApiError::InternalServerError,
    })?;

    let updated = match outcome {
        ManagedHostRefreshOutcome::Rotated(record) => record,
        ManagedHostRefreshOutcome::ReuseDetectedRevoked => return Err(ApiError::InvalidJwt),
    };

    let (access, refresh) = issue_managed_host_tokens(
        &user,
        updated.session_id,
        updated.proof_algorithm.unwrap_or_default(),
        &host_public_key,
        new_refresh_jti,
        updated.effective_expiry(),
        &app_state,
    )?;

    let absolute_expires_at = updated
        .absolute_expires_at
        .ok_or(ApiError::InternalServerError)?;
    account.authenticated(&user, AccountAuth::ManagedRefresh);
    let response = ManagedHostRefreshResponse {
        access_token: access.token,
        refresh_token: refresh.token,
        inactivity_expires_at: updated.inactivity_expires_at,
        absolute_expires_at,
    };
    encrypt_response(&app_state, &session, &response).await
}

async fn logout_managed_host(
    account: AccountDiagnostic,
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(request_id): Extension<RequestId>,
    credential: Option<Extension<Credential>>,
    Decrypted(request): Decrypted<ManagedHostLogoutRequest>,
) -> Result<Response, ApiError> {
    let refresh_token = credential
        .map(|Extension(c)| c)
        .filter(|c| c.kind() == CredentialKind::Resumption)
        .map(|c| c.value().to_owned())
        .ok_or(ApiError::InvalidJwt)?;

    let claims = validate_token(
        &refresh_token,
        &app_state,
        TRANSPORT_V2_MANAGED_HOST_REFRESH,
    )?;
    if claims.token_format.is_some()
        || claims.auth_method.is_some()
        || claims.auth_binding.is_some()
        || claims.category.as_deref() != Some(SessionCategory::ManagedWorkHost.as_str())
    {
        return Err(ApiError::InvalidJwt);
    }

    let user_id = Uuid::parse_str(&claims.sub).map_err(|_| ApiError::InvalidJwt)?;
    let project_id = claims.project_id.ok_or(ApiError::InvalidJwt)?;
    let sid_str = claims.session_id.as_deref().ok_or(ApiError::InvalidJwt)?;
    let session_id = Uuid::parse_str(sid_str).map_err(|_| ApiError::InvalidJwt)?;
    let jti_str = claims.token_id.as_deref().ok_or(ApiError::InvalidJwt)?;
    let presented_jti = Uuid::parse_str(jti_str).map_err(|_| ApiError::InvalidJwt)?;
    let host_public_key = claims
        .host_public_key
        .as_deref()
        .ok_or(ApiError::InvalidJwt)?
        .to_owned();
    if user_id.is_nil()
        || session_id.is_nil()
        || presented_jti.is_nil()
        || session_id.to_string() != sid_str
        || presented_jti.to_string() != jti_str
    {
        return Err(ApiError::InvalidJwt);
    }

    let proof_algorithm = claims.proof_algorithm.unwrap_or_default();
    if request.proof_algorithm != proof_algorithm {
        return Err(ApiError::InvalidJwt);
    }

    let pop_message = managed_host_logout_pop_message(
        &refresh_token,
        session.session_id(),
        request_id,
        &host_public_key,
    );
    verify_managed_host_pop(
        proof_algorithm,
        &host_public_key,
        &pop_message,
        &request.signature,
    )?;

    let user = app_state.auth_user(user_id)?;
    if user.project_id != project_id {
        return Err(ApiError::InvalidJwt);
    }

    let now = Utc::now().timestamp();
    let deployment = app_state.app_mode.to_string();
    let worker = app_state.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        worker.db.revoke_auth_session(
            session_id,
            user.uuid,
            user.project_id,
            &deployment,
            &worker.enclave_key,
            SessionCategory::ManagedWorkHost,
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

    let revoked_at = match outcome {
        RevokeSessionOutcome::Revoked(ts) | RevokeSessionOutcome::AlreadyRevoked(ts) => ts,
        RevokeSessionOutcome::NotFound => return Err(ApiError::InvalidJwt),
    };

    account.authenticated(&user, AccountAuth::ManagedRefresh);
    encrypt_response(
        &app_state,
        &session,
        &ManagedHostLogoutResponse {
            session_id,
            revoked_at,
        },
    )
    .await
}

async fn list_managed_hosts(
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
) -> Result<Response, ApiError> {
    let now = Utc::now().timestamp();
    let worker = app_state.clone();
    let hosts =
        tokio::task::spawn_blocking(move || -> Result<Vec<ManagedHostGrantSummary>, ApiError> {
            let deployment = worker.app_mode.to_string();
            let rows = worker
                .db
                .list_auth_sessions_for_user(user.uuid, SessionCategory::ManagedWorkHost, now)
                .map_err(|_| ApiError::InternalServerError)?;
            let mut summaries = Vec::new();
            for row in rows {
                let binding = SessionBinding {
                    session_id: row.session_id,
                    user_id: user.uuid,
                    project_id: user.project_id,
                    deployment: &deployment,
                    category: SessionCategory::ManagedWorkHost,
                };
                if let Ok(record) = binding.open(&worker.enclave_key, &row.ciphertext) {
                    if let (Some(host_public_key), Some(absolute_expires_at)) =
                        (record.host_public_key, record.absolute_expires_at)
                    {
                        summaries.push(ManagedHostGrantSummary {
                            session_id: record.session_id,
                            category: SessionCategory::ManagedWorkHost.as_str(),
                            host_public_key,
                            device_name: record.device_name,
                            approved_at: record.approved_at,
                            last_refreshed_at: record.last_refreshed_at,
                            inactivity_expires_at: record.inactivity_expires_at,
                            absolute_expires_at,
                            revoked_at: record.revoked_at,
                        });
                    }
                } else {
                    unreadable_sessions::record_unreadable_skipped();
                }
            }
            Ok(summaries)
        })
        .await
        .map_err(|_| ApiError::InternalServerError)??;

    encrypt_response(&app_state, &session, &ManagedHostListResponse { hosts }).await
}

async fn revoke_managed_host(
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    Path(target_session_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let now = Utc::now().timestamp();
    let deployment = app_state.app_mode.to_string();
    let worker = app_state.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        worker.db.revoke_auth_session(
            target_session_id,
            user.uuid,
            user.project_id,
            &deployment,
            &worker.enclave_key,
            SessionCategory::ManagedWorkHost,
            RevocationReason::UserRevokedHost,
            now,
        )
    })
    .await
    .map_err(|_| ApiError::InternalServerError)?
    .map_err(|err| match err {
        DBError::InvalidSessionState => ApiError::NotFound,
        _ => ApiError::InternalServerError,
    })?;

    let revoked_at = match outcome {
        RevokeSessionOutcome::Revoked(ts) | RevokeSessionOutcome::AlreadyRevoked(ts) => ts,
        RevokeSessionOutcome::NotFound => return Err(ApiError::NotFound),
    };

    encrypt_response(
        &app_state,
        &session,
        &RevokeManagedHostResponse {
            session_id: target_session_id,
            revoked_at,
        },
    )
    .await
}

async fn list_sessions(
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    durable_session: Option<Extension<DurableUserSession>>,
) -> Result<Response, ApiError> {
    let caller_sid = durable_session.map(|Extension(s)| s.session_id);
    let now = Utc::now().timestamp();
    let retention_cutoff = now.saturating_sub(STALE_SESSION_RETENTION_SECS);
    let worker = app_state.clone();
    let sessions = tokio::task::spawn_blocking(move || -> Result<Vec<SessionSummary>, ApiError> {
        let deployment = worker.app_mode.to_string();
        let rows = worker
            .db
            .list_all_auth_sessions_for_user(user.uuid, now)
            .map_err(|_| ApiError::InternalServerError)?;
        let mut entries: Vec<(bool, SessionSummary)> = Vec::new();
        for row in rows {
            let Some(category) = SessionCategory::from_str_strict(&row.category) else {
                continue;
            };
            let binding = SessionBinding {
                session_id: row.session_id,
                user_id: user.uuid,
                project_id: user.project_id,
                deployment: &deployment,
                category,
            };
            let Ok(record) = binding.open(&worker.enclave_key, &row.ciphertext) else {
                unreadable_sessions::record_unreadable_skipped();
                continue;
            };
            if record.effective_expiry() <= retention_cutoff
                || record.revoked_at.is_some_and(|ts| ts <= retention_cutoff)
            {
                continue;
            }
            let is_active = record.is_active(now);
            entries.push((
                is_active,
                SessionSummary {
                    session_id: record.session_id,
                    category: category.as_str(),
                    is_current: caller_sid == Some(record.session_id),
                    is_active,
                    client_app: record.client_app,
                    device_name: record.device_name,
                    host_public_key: record.host_public_key,
                    approved_at: record.approved_at,
                    last_refreshed_at: record.last_refreshed_at,
                    inactivity_expires_at: record.inactivity_expires_at,
                    absolute_expires_at: record.absolute_expires_at,
                    revoked_at: record.revoked_at,
                    revocation_reason: record.revocation_reason,
                },
            ));
        }
        entries.sort_by(|(a_active, a), (b_active, b)| {
            b_active
                .cmp(a_active)
                .then_with(|| b.last_refreshed_at.cmp(&a.last_refreshed_at))
                .then_with(|| b.approved_at.cmp(&a.approved_at))
                .then_with(|| a.session_id.cmp(&b.session_id))
        });
        Ok(entries.into_iter().map(|(_, summary)| summary).collect())
    })
    .await
    .map_err(|_| ApiError::InternalServerError)??;

    encrypt_response(&app_state, &session, &SessionListResponse { sessions }).await
}

async fn revoke_session(
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    Path(target_session_id): Path<Uuid>,
) -> Result<Response, ApiError> {
    let now = Utc::now().timestamp();
    let deployment = app_state.app_mode.to_string();
    let worker = app_state.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        worker.db.revoke_any_auth_session(
            target_session_id,
            user.uuid,
            user.project_id,
            &deployment,
            &worker.enclave_key,
            now,
        )
    })
    .await
    .map_err(|_| ApiError::InternalServerError)?
    .map_err(|err| match err {
        DBError::InvalidSessionState => ApiError::NotFound,
        _ => ApiError::InternalServerError,
    })?;

    let (category, revoked_at) = match outcome {
        RevokeAnySessionOutcome::Revoked {
            category,
            revoked_at,
        }
        | RevokeAnySessionOutcome::AlreadyRevoked {
            category,
            revoked_at,
        } => (category.as_str(), revoked_at),
        RevokeAnySessionOutcome::NotFound => return Err(ApiError::NotFound),
    };

    encrypt_response(
        &app_state,
        &session,
        &RevokeSessionResponse {
            session_id: target_session_id,
            category,
            revoked_at,
        },
    )
    .await
}

async fn revoke_other_sessions(
    State(app_state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    durable_session: Option<Extension<DurableUserSession>>,
    Decrypted(request): Decrypted<RevokeOtherSessionsRequest>,
) -> Result<Response, ApiError> {
    let caller_sid = durable_session.map(|Extension(s)| s.session_id);
    let now = Utc::now().timestamp();
    let deployment = app_state.app_mode.to_string();
    let worker = app_state.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        worker.db.revoke_other_auth_sessions(
            user.uuid,
            user.project_id,
            &deployment,
            &worker.enclave_key,
            caller_sid,
            request.include_managed_hosts,
            now,
        )
    })
    .await
    .map_err(|_| ApiError::InternalServerError)?
    .map_err(|_| ApiError::InternalServerError)?;

    encrypt_response(
        &app_state,
        &session,
        &RevokeOtherSessionsResponse {
            revoked_count: outcome.revoked_count,
            revoked_user_count: outcome.revoked_user_count,
            revoked_managed_host_count: outcome.revoked_managed_host_count,
            revoked_at: outcome.revoked_at,
        },
    )
    .await
}
