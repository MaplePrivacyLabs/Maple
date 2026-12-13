//! Same-account discovery and admission. The service never sees a pairing code
//! or PAKE message and never creates a device's local control grant.
pub(crate) mod relay;
pub(crate) mod types;
use types::*;

use axum::{
    extract::{Request, State},
    middleware::{from_fn_with_state, Next},
    response::Response,
    routing::{get, post},
    Extension, Router,
};
use chrono::Utc;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{net::SocketAddr, sync::Arc, time::Duration};
use uuid::Uuid;

use crate::{
    auth_sessions::ManagedHostContext,
    db::DBError,
    jwt::{validate_jwt, validate_user_or_managed_host_jwt, AuthContext},
    models::{remote_enrollment::Record, users::User},
    remote_enrollment::Binding,
    web::{
        dev_spend_gate::require_internal,
        email_verification_gate::require_verified_user,
        encryption_middleware::{decrypt_request, encrypt_response, Decrypted, TransportSession},
        rate_limit::enforce_user,
    },
    ApiError, AppState,
};

const DEVICE_LEASE: i64 = 900;
const ADMISSION_LEASE: i64 = 120;
// Keep recent tombstones across short interruptions. Local device windows still
// enforce their original deadline and one attempt after service cleanup.
const WINDOW_RETENTION: i64 = 24 * 60 * 60;

/// Remote routes shared across user and managed-host callers, with exact
/// per-method boundaries:
/// - `GET /v1/remote/devices`: strictly user-only (`validate_jwt`)
/// - `POST /v1/remote/devices`: user or managed host (own `host_public_key` only)
/// - `POST /v1/remote/admissions/check`: user or managed host (own `host_public_key` only)
pub(crate) fn host_safe_router(state: Arc<AppState>) -> Router<()> {
    let access = from_fn_with_state(state.clone(), require_remote_access);
    let rate = from_fn_with_state(state.rate_limits.remote.clone(), enforce_user);
    Router::new()
        .route(
            "/v1/remote/devices",
            get(list)
                .layer(access.clone())
                .layer(rate.clone())
                .layer(from_fn_with_state(state.clone(), decrypt_request::<()>))
                .layer(from_fn_with_state(state.clone(), require_internal))
                .layer(from_fn_with_state(state.clone(), validate_jwt))
                .merge(
                    post(register)
                        .layer(access.clone())
                        .layer(rate.clone())
                        .layer(from_fn_with_state(
                            state.clone(),
                            decrypt_request::<RegisterRemoteDevice>,
                        ))
                        .layer(from_fn_with_state(state.clone(), require_internal))
                        .layer(from_fn_with_state(
                            state.clone(),
                            validate_user_or_managed_host_jwt,
                        )),
                ),
        )
        .route(
            "/v1/remote/admissions/check",
            post(check)
                .layer(access)
                .layer(rate)
                .layer(from_fn_with_state(
                    state.clone(),
                    decrypt_request::<CheckRemoteAdmission>,
                ))
                .layer(from_fn_with_state(state.clone(), require_internal))
                .layer(from_fn_with_state(
                    state.clone(),
                    validate_user_or_managed_host_jwt,
                )),
        )
        .with_state(state)
}

/// User-only remote routes: initiating pairing admissions requires a user JWT
/// (managed hosts may never mint pairing admissions).
pub(crate) fn user_only_router(state: Arc<AppState>) -> Router<()> {
    let access = from_fn_with_state(state.clone(), require_remote_access);
    let rate = from_fn_with_state(state.rate_limits.remote.clone(), enforce_user);
    Router::new()
        .route(
            "/v1/remote/admissions",
            post(admit)
                .layer(access)
                .layer(rate)
                .layer(from_fn_with_state(
                    state.clone(),
                    decrypt_request::<RemoteAdmissionRequest>,
                )),
        )
        .with_state(state)
}

async fn require_remote_access(
    State(state): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    require_eligible_account(&state, &user)?;
    require_paid_plan(&state, user.uuid).await?;
    Ok(next.run(request).await)
}

// Both discovery and service admission check the current account. The relay
// does not traverse the JWT router. Never rely on an old lease as proof of
// verification or of a current subscription.
fn require_eligible_account(state: &AppState, user: &User) -> Result<(), ApiError> {
    if !state.allows_project(user.project_id) {
        return Err(ApiError::InvalidJwt);
    }
    require_verified_user(state, user)
}

async fn require_paid_plan(state: &AppState, account: Uuid) -> Result<(), ApiError> {
    let billing = state
        .billing_client
        .as_ref()
        .ok_or(ApiError::ServiceUnavailable)?;
    // Remote access is plan-gated. Frontend usage and purchased API credits
    // are separate decisions and must not decide remote eligibility.
    match tokio::time::timeout(Duration::from_secs(2), billing.is_user_paid(account)).await {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(ApiError::RemotePlanRequired),
        Ok(Err(_)) | Err(_) => Err(ApiError::ServiceUnavailable),
    }
}

fn db_error(error: DBError) -> ApiError {
    match error {
        DBError::RemoteEnrollmentCapacity => ApiError::TooManyRequests,
        DBError::RemoteEnrollmentForbidden => ApiError::Forbidden,
        DBError::InvalidSessionState => ApiError::InvalidJwt,
        _ => ApiError::InternalServerError,
    }
}

fn binding<'a>(user: &User, deployment: &'a str, kind: &'a str, id: &'a str) -> Binding<'a> {
    Binding {
        account: user.uuid,
        project: user.project_id,
        deployment,
        kind,
        id,
    }
}

pub(crate) fn read_record<T: serde::de::DeserializeOwned>(
    state: &AppState,
    user: &User,
    kind: &str,
    id: &str,
) -> Result<Option<T>, ApiError> {
    let row = state
        .db
        .get_remote_enrollment(user.uuid, kind, id)
        .map_err(db_error)?;
    row.map(|row| {
        binding(user, &state.app_mode.to_string(), kind, id)
            .open(&state.enclave_key, &row.ciphertext)
            .map_err(|_| ApiError::BadRequest)
    })
    .transpose()
}

#[allow(clippy::too_many_arguments)]
fn save_record<T: Serialize + serde::de::DeserializeOwned>(
    state: &AppState,
    user: &User,
    kind: &str,
    id: &str,
    nonce: Uuid,
    expires_at: i64,
    value: &T,
    managed_host_session_id: Option<Uuid>,
) -> Result<T, ApiError> {
    let deployment = state.app_mode.to_string();
    let expected = binding(user, &deployment, kind, id);
    let ciphertext = expected
        .seal(&state.enclave_key, value)
        .map_err(|_| ApiError::InternalServerError)?;
    let row = state
        .db
        .put_remote_enrollment_guarded(
            Record {
                user_id: user.uuid,
                project_id: user.project_id,
                kind: kind.into(),
                record_id: id.into(),
                nonce,
                expires_at,
                ciphertext,
            },
            Utc::now().timestamp(),
            managed_host_session_id,
            &deployment,
            &state.enclave_key,
        )
        .map_err(db_error)?;
    expected
        .open(&state.enclave_key, &row.ciphertext)
        .map_err(|_| ApiError::BadRequest)
}

fn public_key(text: &str) -> Result<VerifyingKey, ApiError> {
    if text.len() != 64
        || text
            .bytes()
            .any(|c| !c.is_ascii_digit() && !(b'a'..=b'f').contains(&c))
    {
        return Err(ApiError::BadRequest);
    }
    let bytes: [u8; 32] = hex::decode(text)
        .map_err(|_| ApiError::BadRequest)?
        .try_into()
        .map_err(|_| ApiError::BadRequest)?;
    VerifyingKey::from_bytes(&bytes).map_err(|_| ApiError::BadRequest)
}

fn validate_registration(
    state: &AppState,
    user: &User,
    request: &RegisterRemoteDevice,
) -> Result<(), ApiError> {
    let registration = &request.registration;
    let project = state
        .db
        .get_org_project_by_id(user.project_id)
        .map_err(db_error)?;
    if registration.account != user.uuid
        || state.hosted.is_some_and(|maple| !maple.matches(&project))
        || registration.project != project.client_id
        || registration.deployment != state.app_mode.to_string()
        || !matches!(registration.channel.as_str(), "unpackaged" | "dev" | "prod")
        || registration.name.is_empty()
        || registration.name.len() > 128
        || registration.name.chars().any(char::is_control)
        || registration.addresses.relays.len() > 4
        || registration.addresses.direct.len() > 16
    {
        return Err(ApiError::BadRequest);
    }
    for address in &registration.addresses.direct {
        address
            .parse::<SocketAddr>()
            .map_err(|_| ApiError::BadRequest)?;
    }
    for address in &registration.addresses.relays {
        let url = url::Url::parse(address).map_err(|_| ApiError::BadRequest)?;
        if address.len() > 512
            || url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(ApiError::BadRequest);
        }
    }
    if let Some(window) = &registration.window {
        if !registration.accepting_connections || !(1..=300).contains(&window.remaining_seconds) {
            return Err(ApiError::BadRequest);
        }
    }
    let key = public_key(&registration.endpoint)?;
    let signature = hex::decode(&request.signature).map_err(|_| ApiError::BadRequest)?;
    let signature = Signature::from_slice(&signature).map_err(|_| ApiError::BadRequest)?;
    key.verify_strict(
        &registration
            .proof_message()
            .map_err(|_| ApiError::BadRequest)?,
        &signature,
    )
    .map_err(|_| ApiError::BadRequest)
}

fn prune_old_windows(
    state: &AppState,
    user: &User,
    current_endpoint: &str,
    now: i64,
) -> Result<(), ApiError> {
    let deployment = state.app_mode.to_string();
    for row in state
        .db
        .list_remote_enrollment(user.uuid, "window")
        .map_err(db_error)?
    {
        // Never remove the current endpoint's W before save_record compares it.
        if row.record_id == current_endpoint {
            continue;
        }
        let Ok(window) = binding(user, &deployment, "window", &row.record_id)
            .open::<RemoteWindow>(&state.enclave_key, &row.ciphertext)
        else {
            continue;
        };
        if window.expires_at < now.saturating_sub(WINDOW_RETENTION) {
            state
                .db
                .delete_remote_enrollment_unchanged(&row)
                .map_err(db_error)?;
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn register_inner(
    state: &AppState,
    user: &User,
    request: RegisterRemoteDevice,
) -> Result<RemoteDevice, ApiError> {
    register_inner_with_session(state, user, request, None)
}

pub(crate) fn register_inner_with_session(
    state: &AppState,
    user: &User,
    request: RegisterRemoteDevice,
    managed_host_session_id: Option<Uuid>,
) -> Result<RemoteDevice, ApiError> {
    validate_registration(state, user, &request)?;
    let registration = request.registration;
    let now = Utc::now().timestamp();
    if registration.window.is_some() {
        prune_old_windows(state, user, &registration.endpoint, now)?;
    }
    let window = registration
        .window
        .map(|window| {
            let saved = RemoteWindow {
                id: window.id,
                expires_at: now + i64::from(window.remaining_seconds),
            };
            save_record(
                state,
                user,
                "window",
                &registration.endpoint,
                window.id,
                saved.expires_at,
                &saved,
                managed_host_session_id,
            )
        })
        .transpose()?;
    let device = RemoteDevice {
        channel: registration.channel,
        endpoint: registration.endpoint.clone(),
        name: registration.name,
        addresses: registration.addresses,
        accepting_connections: registration.accepting_connections,
        window,
        expires_at: now + DEVICE_LEASE,
    };
    save_record(
        state,
        user,
        "device",
        &registration.endpoint,
        Uuid::new_v4(),
        device.expires_at,
        &device,
        managed_host_session_id,
    )
}

async fn register(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    managed_host: Option<Extension<ManagedHostContext>>,
    Decrypted(request): Decrypted<RegisterRemoteDevice>,
) -> Result<Response, ApiError> {
    let managed_host_session_id = if let Some(Extension(host)) = managed_host {
        if request.registration.endpoint != host.host_public_key {
            return Err(ApiError::InvalidJwt);
        }
        Some(host.session_id)
    } else {
        None
    };
    let worker = state.clone();
    let value = tokio::task::spawn_blocking(move || {
        register_inner_with_session(&worker, &user, request, managed_host_session_id)
    })
    .await
    .map_err(|_| ApiError::InternalServerError)??;
    encrypt_response(&state, &session, &value).await
}

async fn list(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    Extension(_auth_context): Extension<AuthContext>,
) -> Result<Response, ApiError> {
    let worker = state.clone();
    let devices = tokio::task::spawn_blocking(move || {
        let now = Utc::now().timestamp();
        let deployment = worker.app_mode.to_string();
        let rows = worker
            .db
            .list_remote_enrollment(user.uuid, "device")
            .map_err(db_error)?;
        let mut devices = Vec::new();
        for row in rows {
            let expected = binding(&user, &deployment, "device", &row.record_id);
            // A corrupt/foreign row is not an available device. Never use its
            // identity columns as the account authority for decryption.
            if let Ok(mut device) =
                expected.open::<RemoteDevice>(&worker.enclave_key, &row.ciphertext)
            {
                if device.expires_at > now && device.endpoint == row.record_id {
                    if device.window.as_ref().is_some_and(|w| w.expires_at <= now) {
                        device.window = None;
                    }
                    devices.push(device);
                }
            }
        }
        Ok::<_, ApiError>(devices)
    })
    .await
    .map_err(|_| ApiError::InternalServerError)??;
    encrypt_response(&state, &session, &RemoteDeviceList { devices }).await
}

#[derive(Serialize, Deserialize)]
pub(crate) struct AdmissionRecord {
    pub(crate) controller: String,
    pub(crate) execution: String,
    pub(crate) window: Uuid,
    pub(crate) expires_at: i64,
}

fn admission_id(handle: &str) -> Result<String, ApiError> {
    if handle.len() != 64 || !handle.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::BadRequest);
    }
    Ok(hex::encode(Sha256::digest(handle.as_bytes())))
}

pub(crate) fn admit_inner(
    state: &AppState,
    user: &User,
    request: RemoteAdmissionRequest,
) -> Result<RemoteAdmission, ApiError> {
    public_key(&request.controller)?;
    public_key(&request.execution)?;
    if request.controller == request.execution {
        return Err(ApiError::BadRequest);
    }
    let now = Utc::now().timestamp();
    let controller: RemoteDevice =
        read_record(state, user, "device", &request.controller)?.ok_or(ApiError::BadRequest)?;
    let execution: RemoteDevice =
        read_record(state, user, "device", &request.execution)?.ok_or(ApiError::BadRequest)?;
    let window = execution.window.ok_or(ApiError::BadRequest)?;
    if controller.channel != execution.channel
        || controller.expires_at <= now
        || execution.expires_at <= now
        || !execution.accepting_connections
        || window.id != request.window
        || window.expires_at <= now
    {
        return Err(ApiError::BadRequest);
    }
    let expires_at = window.expires_at.min(now + ADMISSION_LEASE);
    let mut random = [0; 32];
    getrandom::getrandom(&mut random).map_err(|_| ApiError::InternalServerError)?;
    let handle = hex::encode(random);
    let id = admission_id(&handle)?;
    let record = AdmissionRecord {
        controller: request.controller,
        execution: request.execution,
        window: request.window,
        expires_at,
    };
    let _: AdmissionRecord = save_record(
        state,
        user,
        "admission",
        &id,
        Uuid::new_v4(),
        expires_at,
        &record,
        None,
    )?;
    Ok(RemoteAdmission { handle, expires_at })
}

async fn admit(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    Decrypted(request): Decrypted<RemoteAdmissionRequest>,
) -> Result<Response, ApiError> {
    let worker = state.clone();
    let value = tokio::task::spawn_blocking(move || admit_inner(&worker, &user, request))
        .await
        .map_err(|_| ApiError::InternalServerError)??;
    encrypt_response(&state, &session, &value).await
}

async fn check(
    State(state): State<Arc<AppState>>,
    Extension(session): Extension<TransportSession>,
    Extension(user): Extension<User>,
    managed_host: Option<Extension<ManagedHostContext>>,
    Decrypted(request): Decrypted<CheckRemoteAdmission>,
) -> Result<Response, ApiError> {
    if let Some(Extension(host)) = managed_host {
        if request.execution != host.host_public_key {
            return Err(ApiError::InvalidJwt);
        }
    }
    let worker = state.clone();
    let valid = tokio::task::spawn_blocking(move || {
        let id = admission_id(&request.handle)?;
        let record: Option<AdmissionRecord> = read_record(&worker, &user, "admission", &id)?;
        Ok::<_, ApiError>(record.is_some_and(|record| {
            record.expires_at > Utc::now().timestamp()
                && record.controller == request.controller
                && record.execution == request.execution
                && record.window == request.window
        }))
    })
    .await
    .map_err(|_| ApiError::InternalServerError)??;
    encrypt_response(&state, &session, &RemoteAdmissionCheck { valid }).await
}
