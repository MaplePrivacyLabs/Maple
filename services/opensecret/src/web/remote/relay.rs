//! Stock iroh-relay 1.3 HTTP admission. This service credential is never in a
//! desktop build. The relay supplies the endpoint identity it authenticated.
use crate::{
    auth_sessions::{SessionBinding, SessionCategory},
    db::DBConnection,
    models::users::User,
    remote_enrollment::Binding,
    web::dev_spend_gate::verified_user_is_internal,
    AppMode, AppState, AwsCredentialManager, Error,
};
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::post,
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, sync::Arc, time::Duration};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use uuid::Uuid;
use zeroize::Zeroizing;

const PURPOSE: &str = "maple-remote-relay-admission-v1";
const RELAY_TIMEOUT: Duration = Duration::from_secs(2);
static RELAY_CAPACITY: Semaphore = Semaphore::const_new(16);

pub(crate) fn router(state: Arc<AppState>) -> Router<()> {
    Router::new()
        .route("/v1/remote/relay-access", post(access))
        .with_state(state)
}

pub(crate) async fn load_token(
    mode: &AppMode,
    credentials: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<Option<Zeroizing<String>>, Error> {
    if *mode == AppMode::Local {
        return std::env::var("MAPLE_REMOTE_RELAY_AUTH_TOKEN")
            .ok()
            .map(validate_token)
            .transpose();
    }
    let Some(row) = db.get_enclave_secret_by_key("maple_remote_relay_auth_v1")? else {
        return Ok(None);
    };
    let manager = credentials
        .read()
        .await
        .clone()
        .ok_or(Error::SecretParsingError)?;
    let credentials = manager
        .get_credentials()
        .await
        .ok_or(Error::SecretParsingError)?;
    let plaintext = Zeroizing::new(
        crate::decrypt_with_kms(
            &credentials.region,
            &credentials.access_key_id,
            &credentials.secret_access_key,
            &credentials.token,
            &STANDARD.encode(row.value),
        )
        .map_err(|_| Error::SecretParsingError)?,
    );
    decode_token(&plaintext, &mode.to_string()).map(Some)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Credential {
    purpose: String,
    deployment: String,
    token: Zeroizing<String>,
}

fn validate_token(token: String) -> Result<Zeroizing<String>, Error> {
    let token = Zeroizing::new(token);
    if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Error::SecretParsingError);
    }
    Ok(token)
}

fn decode_token(plaintext: &[u8], deployment: &str) -> Result<Zeroizing<String>, Error> {
    // Bind the KMS-authenticated plaintext itself, not the attacker-controlled
    // DB key label. A valid credential for another purpose/environment fails.
    let credential: Credential =
        serde_json::from_slice(plaintext).map_err(|_| Error::SecretParsingError)?;
    if credential.purpose != PURPOSE
        || credential.deployment != deployment
        || credential.token.len() != 64
        || !credential.token.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Error::SecretParsingError);
    }
    Ok(credential.token)
}

fn authorized(headers: &HeaderMap, expected: Option<&str>) -> bool {
    let Some(expected) = expected else {
        return false;
    };
    let Some(provided) = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|h| h.strip_prefix("Bearer "))
    else {
        return false;
    };
    provided.len() == 64
        && bool::from(
            Sha256::digest(provided.as_bytes()).ct_eq(&Sha256::digest(expected.as_bytes())),
        )
}

/// Authenticate the bounded candidate set before looking up any account.
/// The relay proves one endpoint, not which owner to charge if it is ambiguous.
pub(crate) fn registered_owner(state: &AppState, endpoint: &str) -> Option<(User, i64)> {
    super::public_key(endpoint).ok()?;
    let deployment = state.app_mode.to_string();
    let now = chrono::Utc::now().timestamp();
    let host_sessions = state
        .db
        .list_auth_sessions_by_host_public_key(endpoint)
        .ok()?;
    let mut any_managed_host_record = false;
    let mut all_owner_user_ids: HashSet<Uuid> = HashSet::new();
    let mut active_owner_user_ids: HashSet<Uuid> = HashSet::new();
    for session_row in host_sessions {
        let session_binding = SessionBinding {
            session_id: session_row.session_id,
            user_id: session_row.user_id,
            project_id: session_row.project_id,
            deployment: &deployment,
            category: SessionCategory::ManagedWorkHost,
        };
        if let Ok(record) = session_binding.open(&state.enclave_key, &session_row.ciphertext) {
            if record.host_public_key.as_deref() == Some(endpoint) {
                any_managed_host_record = true;
                all_owner_user_ids.insert(record.user_id);
                if record.is_active(now) {
                    active_owner_user_ids.insert(record.user_id);
                }
            }
        }
    }

    let rows = state.db.remote_relay_candidates(endpoint).ok()?;
    let mut leases = rows.iter().filter_map(|row| {
        if any_managed_host_record
            && (!active_owner_user_ids.contains(&row.user_id)
                || all_owner_user_ids.iter().any(|uid| *uid != row.user_id))
        {
            return None;
        }
        let expected = Binding {
            account: row.user_id,
            project: row.project_id,
            deployment: &deployment,
            kind: "device",
            id: endpoint,
        };
        let device = expected
            .open::<super::types::RemoteDevice>(&state.enclave_key, &row.ciphertext)
            .ok()?;
        (device.endpoint == endpoint && device.expires_at > now).then_some((
            row.user_id,
            row.project_id,
            device.expires_at,
        ))
    });
    let (owner, project, expires_at) = leases.next()?;
    if leases.next().is_some() {
        return None;
    }

    let user = state.auth_user(owner).ok()?;
    (user.uuid == owner && user.project_id == project).then_some((user, expires_at))
}

async fn registered(state: Arc<AppState>, endpoint: String) -> bool {
    let Ok(permit) = RELAY_CAPACITY.try_acquire() else {
        return false;
    };
    // Keep the permit in the blocking task if a slow DB outlives the request.
    let worker = state.clone();
    let Ok(Some((user, expires_at, _permit))) = tokio::task::spawn_blocking(move || {
        let (user, expires_at) = registered_owner(&worker, &endpoint)?;
        worker.rate_limits.relay_account.check(user.uuid).ok()?;
        super::require_eligible_account(&worker, &user).ok()?;
        Some((user, expires_at, permit))
    })
    .await
    else {
        return false;
    };
    if state.app_mode == AppMode::Dev && !verified_user_is_internal(&state, &user).await {
        return false;
    }
    super::require_paid_plan(&state, user.uuid).await.is_ok()
        && expires_at > chrono::Utc::now().timestamp()
}

async fn access(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> (StatusCode, &'static str) {
    if !authorized(
        &headers,
        state.remote_relay_token.as_deref().map(|s| s.as_str()),
    ) || state.rate_limits.relay_service.check(Uuid::nil()).is_err()
    {
        return (StatusCode::FORBIDDEN, "false");
    }
    // Pinned to the actual 1.3.0 executable, whose header is X-Iroh-NodeId.
    let Some(endpoint) = headers
        .get("X-Iroh-NodeId")
        .and_then(|v| v.to_str().ok())
        .filter(|endpoint| super::public_key(endpoint).is_ok())
    else {
        return (StatusCode::FORBIDDEN, "false");
    };
    let allowed = tokio::time::timeout(RELAY_TIMEOUT, registered(state, endpoint.to_owned()))
        .await
        .unwrap_or(false);
    if allowed {
        (StatusCode::OK, "true")
    } else {
        (StatusCode::FORBIDDEN, "false")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn relay_credential_is_bound_and_missing_configuration_denies() {
        let token = "a".repeat(64);
        let credential =
            serde_json::json!({"purpose": PURPOSE, "deployment": "prod", "token": token});
        let bytes = serde_json::to_vec(&credential).unwrap();
        assert!(decode_token(&bytes, "prod").is_ok());
        assert!(decode_token(&bytes, "dev").is_err());
        assert!(decode_token(
            br#"{"purpose":"billing","deployment":"prod","token":"secret"}"#,
            "prod"
        )
        .is_err());
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::AUTHORIZATION,
            format!("Bearer {token}").parse().unwrap(),
        );
        assert!(!authorized(&headers, None));
        assert!(authorized(&headers, Some(&token)));
        assert!(!authorized(&headers, Some(&"b".repeat(64))));
    }
}
