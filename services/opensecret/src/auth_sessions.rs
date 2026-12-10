//! Enclave-key AEAD session records, managed-host policy, and Ed25519 PoP
//! verification.
//!
//! Expected `(session_id, user_id, project_id, deployment, category)` come from
//! authenticated request context rather than untrusted SQL lookup columns.
//! Copying or mutating a row in PostgreSQL cannot forge, swap, extend, or
//! un-revoke a session.

use chrono::Utc;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    encrypt::{decrypt_aead_v1, derive_key, encrypt_aead_v1, CanonicalBytes, EncryptError},
    transport_v2::{crypto::SessionId, envelope::RequestId},
    ApiError,
};

const KEY_DOMAIN: &[u8] = b"os.auth-session.aead-key.v1";
const AAD_DOMAIN: &str = "os.auth-session.record.v1";
pub(crate) const AUTH_SESSION_RECORD_VERSION: u8 = 1;
pub(crate) const MAX_ACTIVE_SESSIONS_PER_CATEGORY: i64 = 64;
pub(crate) const STALE_SESSION_RETENTION_SECS: i64 = 90 * 24 * 60 * 60;
pub(crate) const MANAGED_HOST_INACTIVITY_SECS: i64 = 30 * 24 * 60 * 60;
pub(crate) const MANAGED_HOST_ABSOLUTE_SECS: i64 = 90 * 24 * 60 * 60;
pub(crate) const MANAGED_HOST_ACCESS_MAX_SECS: i64 = 60 * 60;
pub(crate) const MAX_DEVICE_NAME_BYTES: usize = 128;
pub(crate) const MAX_CLIENT_APP_BYTES: usize = 64;

const REDEEM_POP_DOMAIN: &[u8] = b"maple.managed-host.redeem.v1\0";
const REFRESH_POP_DOMAIN: &[u8] = b"maple.managed-host.refresh.v1\0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionCategory {
    User,
    ManagedWorkHost,
}

impl SessionCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::ManagedWorkHost => "managed_work_host",
        }
    }

    pub fn from_str_strict(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "managed_work_host" => Some(Self::ManagedWorkHost),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RevocationReason {
    Logout,
    UserRevokedSession,
    UserRevokedHost,
    PasswordChanged,
    RefreshReuseDetected,
    AccountDeleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthSessionRecord {
    pub version: u8,
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub project_id: i32,
    pub deployment: String,
    pub category: SessionCategory,
    pub host_public_key: Option<String>,
    pub revision: u64,
    pub active_refresh_jti: Uuid,
    pub approved_at: i64,
    pub last_refreshed_at: i64,
    pub inactivity_expires_at: i64,
    pub absolute_expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub revocation_reason: Option<RevocationReason>,
    pub device_name: Option<String>,
    #[serde(default)]
    pub client_app: Option<String>,
}

impl AuthSessionRecord {
    pub fn effective_expiry(&self) -> i64 {
        match self.absolute_expires_at {
            Some(absolute) => self.inactivity_expires_at.min(absolute),
            None => self.inactivity_expires_at,
        }
    }

    pub fn is_active(&self, now: i64) -> bool {
        self.revoked_at.is_none() && now < self.effective_expiry()
    }
}

pub struct SessionBinding<'a> {
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub project_id: i32,
    pub deployment: &'a str,
    pub category: SessionCategory,
}

impl SessionBinding<'_> {
    fn aad(&self) -> Vec<u8> {
        let mut aad = CanonicalBytes::new(AAD_DOMAIN);
        aad.append_i16(i16::from(AUTH_SESSION_RECORD_VERSION))
            .append_uuid(self.session_id)
            .append_uuid(self.user_id)
            .append_i32(self.project_id)
            .append_str(self.deployment)
            .append_str(self.category.as_str());
        aad.into_bytes()
    }

    pub fn seal(&self, root: &[u8], record: &AuthSessionRecord) -> Result<Vec<u8>, EncryptError> {
        let key = Zeroizing::new(derive_key(root, KEY_DOMAIN)?);
        let body =
            Zeroizing::new(serde_json::to_vec(record).map_err(|_| EncryptError::FailedToDecrypt)?);
        encrypt_aead_v1(&key, &body, &self.aad())
    }

    pub fn open(&self, root: &[u8], encrypted: &[u8]) -> Result<AuthSessionRecord, EncryptError> {
        let key = Zeroizing::new(derive_key(root, KEY_DOMAIN)?);
        let body = Zeroizing::new(decrypt_aead_v1(&key, encrypted, &self.aad())?);
        let record: AuthSessionRecord =
            serde_json::from_slice(&body).map_err(|_| EncryptError::FailedToDecrypt)?;
        if record.version != AUTH_SESSION_RECORD_VERSION
            || record.session_id != self.session_id
            || record.user_id != self.user_id
            || record.project_id != self.project_id
            || record.deployment != self.deployment
            || record.category != self.category
        {
            return Err(EncryptError::FailedToDecrypt);
        }
        match record.category {
            SessionCategory::User if record.host_public_key.is_some() => {
                return Err(EncryptError::FailedToDecrypt);
            }
            SessionCategory::ManagedWorkHost
                if record
                    .host_public_key
                    .as_deref()
                    .and_then(|key| parse_host_public_key(key).ok())
                    .is_none() =>
            {
                return Err(EncryptError::FailedToDecrypt);
            }
            _ => {}
        }
        Ok(record)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedHostCapability {
    Inference,
    ModelsAndCatalog,
    WebTools,
    UserProfileRead,
    RemoteDeviceRegisterOwn,
    RemoteDeviceList,
    RemoteAdmissionCheckOwn,
}

pub struct ManagedHostPolicy;

impl ManagedHostPolicy {
    pub const fn allows(category: SessionCategory, capability: ManagedHostCapability) -> bool {
        match category {
            SessionCategory::User => true,
            SessionCategory::ManagedWorkHost => matches!(
                capability,
                ManagedHostCapability::Inference
                    | ManagedHostCapability::ModelsAndCatalog
                    | ManagedHostCapability::WebTools
                    | ManagedHostCapability::UserProfileRead
                    | ManagedHostCapability::RemoteDeviceRegisterOwn
                    | ManagedHostCapability::RemoteDeviceList
                    | ManagedHostCapability::RemoteAdmissionCheckOwn
            ),
        }
    }
}

/// Request extension inserted exclusively for authenticated `managed_work_host`
/// callers. Managed hosts never receive `AuthContext`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedHostContext {
    pub session_id: Uuid,
    pub category: SessionCategory,
    pub host_public_key: String,
}

impl ManagedHostContext {
    pub fn allows(&self, capability: ManagedHostCapability) -> bool {
        ManagedHostPolicy::allows(self.category, capability)
    }
}

/// Request extension inserted for authenticated ordinary user callers that
/// carry a durable `auth_sessions` `sid`. Legacy stateless user tokens omit it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DurableUserSession {
    pub session_id: Uuid,
}

pub fn parse_host_public_key(text: &str) -> Result<VerifyingKey, ApiError> {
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

pub fn parse_ed25519_signature(text: &str) -> Result<Signature, ApiError> {
    if text.len() != 128
        || text
            .bytes()
            .any(|c| !c.is_ascii_digit() && !(b'a'..=b'f').contains(&c))
    {
        return Err(ApiError::BadRequest);
    }
    let bytes = hex::decode(text).map_err(|_| ApiError::BadRequest)?;
    Signature::from_slice(&bytes).map_err(|_| ApiError::BadRequest)
}

pub fn sanitize_client_app(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_CLIENT_APP_BYTES
        || !trimmed.is_ascii()
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub fn validate_device_name(name: Option<&str>) -> Result<Option<String>, ApiError> {
    match name {
        None => Ok(None),
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty()
                || trimmed.len() > MAX_DEVICE_NAME_BYTES
                || trimmed.chars().any(char::is_control)
            {
                return Err(ApiError::BadRequest);
            }
            Ok(Some(trimmed.to_owned()))
        }
    }
}

pub fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}

/// Canonical PoP payload for `POST /auth/managed-host/redeem`:
/// `maple.managed-host.redeem.v1\0<sha256_hex(grant)>\0<target_session_id>\0<target_request_id>\0<host_public_key>`
pub fn managed_host_redeem_pop_message(
    grant: &str,
    target_session_id: SessionId,
    target_request_id: RequestId,
    host_public_key: &str,
) -> Vec<u8> {
    let grant_hash = sha256_hex(grant);
    let sid = target_session_id.to_string();
    let rid = target_request_id.to_string();
    let mut message = Vec::with_capacity(
        REDEEM_POP_DOMAIN.len()
            + grant_hash.len()
            + sid.len()
            + rid.len()
            + host_public_key.len()
            + 3,
    );
    message.extend_from_slice(REDEEM_POP_DOMAIN);
    message.extend_from_slice(grant_hash.as_bytes());
    message.push(0);
    message.extend_from_slice(sid.as_bytes());
    message.push(0);
    message.extend_from_slice(rid.as_bytes());
    message.push(0);
    message.extend_from_slice(host_public_key.as_bytes());
    message
}

/// Canonical PoP payload for `POST /auth/managed-host/refresh`:
/// `maple.managed-host.refresh.v1\0<sha256_hex(refresh_token)>\0<transport_session_id>\0<transport_request_id>\0<host_public_key>`
pub fn managed_host_refresh_pop_message(
    refresh_token: &str,
    transport_session_id: SessionId,
    transport_request_id: RequestId,
    host_public_key: &str,
) -> Vec<u8> {
    let token_hash = sha256_hex(refresh_token);
    let sid = transport_session_id.to_string();
    let rid = transport_request_id.to_string();
    let mut message = Vec::with_capacity(
        REFRESH_POP_DOMAIN.len()
            + token_hash.len()
            + sid.len()
            + rid.len()
            + host_public_key.len()
            + 3,
    );
    message.extend_from_slice(REFRESH_POP_DOMAIN);
    message.extend_from_slice(token_hash.as_bytes());
    message.push(0);
    message.extend_from_slice(sid.as_bytes());
    message.push(0);
    message.extend_from_slice(rid.as_bytes());
    message.push(0);
    message.extend_from_slice(host_public_key.as_bytes());
    message
}

pub fn verify_managed_host_pop(
    host_public_key: &str,
    message: &[u8],
    signature_hex: &str,
) -> Result<(), ApiError> {
    let verifying_key = parse_host_public_key(host_public_key).map_err(|_| ApiError::InvalidJwt)?;
    let signature = parse_ed25519_signature(signature_hex).map_err(|_| ApiError::InvalidJwt)?;
    verifying_key
        .verify_strict(message, &signature)
        .map_err(|_| ApiError::InvalidJwt)
}

pub fn new_user_session_record(
    session_id: Uuid,
    user_id: Uuid,
    project_id: i32,
    deployment: String,
    refresh_jti: Uuid,
    refresh_ttl_secs: i64,
    client_app: Option<String>,
) -> AuthSessionRecord {
    let now = Utc::now().timestamp();
    AuthSessionRecord {
        version: AUTH_SESSION_RECORD_VERSION,
        session_id,
        user_id,
        project_id,
        deployment,
        category: SessionCategory::User,
        host_public_key: None,
        revision: 0,
        active_refresh_jti: refresh_jti,
        approved_at: now,
        last_refreshed_at: now,
        inactivity_expires_at: now.saturating_add(refresh_ttl_secs),
        absolute_expires_at: None,
        revoked_at: None,
        revocation_reason: None,
        device_name: None,
        client_app: sanitize_client_app(client_app.as_deref()),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn new_managed_host_session_record(
    session_id: Uuid,
    user_id: Uuid,
    project_id: i32,
    deployment: String,
    host_public_key: String,
    refresh_jti: Uuid,
    device_name: Option<String>,
    now: i64,
) -> AuthSessionRecord {
    AuthSessionRecord {
        version: AUTH_SESSION_RECORD_VERSION,
        session_id,
        user_id,
        project_id,
        deployment,
        category: SessionCategory::ManagedWorkHost,
        host_public_key: Some(host_public_key),
        revision: 0,
        active_refresh_jti: refresh_jti,
        approved_at: now,
        last_refreshed_at: now,
        inactivity_expires_at: now.saturating_add(MANAGED_HOST_INACTIVITY_SECS),
        absolute_expires_at: Some(now.saturating_add(MANAGED_HOST_ABSOLUTE_SECS)),
        revoked_at: None,
        revocation_reason: None,
        device_name,
        client_app: Some(SessionCategory::ManagedWorkHost.as_str().to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};

    fn sample_host_key() -> (SigningKey, String) {
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let public = hex::encode(signing.verifying_key().as_bytes());
        (signing, public)
    }

    #[test]
    fn aead_session_binding_rejects_foreign_context_and_tampering() {
        let root = [0x42u8; 32];
        let (_signing, host_key) = sample_host_key();
        let sid = Uuid::from_u128(1);
        let user_id = Uuid::from_u128(2);
        let record = new_managed_host_session_record(
            sid,
            user_id,
            7,
            "local".into(),
            host_key,
            Uuid::from_u128(3),
            Some("My Sandbox".into()),
            1_700_000_000,
        );
        let expected = SessionBinding {
            session_id: sid,
            user_id,
            project_id: 7,
            deployment: "local",
            category: SessionCategory::ManagedWorkHost,
        };
        let ciphertext = expected.seal(&root, &record).unwrap();
        assert_eq!(expected.open(&root, &ciphertext).unwrap(), record);

        for field in 0..5 {
            let mut foreign = SessionBinding {
                session_id: sid,
                user_id,
                project_id: 7,
                deployment: "local",
                category: SessionCategory::ManagedWorkHost,
            };
            match field {
                0 => foreign.session_id = Uuid::from_u128(99),
                1 => foreign.user_id = Uuid::from_u128(98),
                2 => foreign.project_id = 8,
                3 => foreign.deployment = "prod",
                _ => foreign.category = SessionCategory::User,
            }
            assert!(foreign.open(&root, &ciphertext).is_err());
        }

        let mut tampered = ciphertext;
        *tampered.last_mut().unwrap() ^= 1;
        assert!(expected.open(&root, &tampered).is_err());
    }

    #[test]
    fn pop_messages_use_domain_separation_and_verify_strict() {
        let (signing, host_key) = sample_host_key();
        let sid = SessionId::from_bytes([0x11; 16]);
        let rid = RequestId::from_bytes([0x22; 16]);

        let redeem_msg = managed_host_redeem_pop_message("grant-token", sid, rid, &host_key);
        let refresh_msg = managed_host_refresh_pop_message("grant-token", sid, rid, &host_key);
        assert_ne!(redeem_msg, refresh_msg);

        let sig = hex::encode(signing.sign(&redeem_msg).to_bytes());
        assert!(verify_managed_host_pop(&host_key, &redeem_msg, &sig).is_ok());
        assert!(verify_managed_host_pop(&host_key, &refresh_msg, &sig).is_err());
    }

    #[test]
    fn managed_host_deadlines_enforce_both_inactivity_and_absolute_caps() {
        let (_signing, host_key) = sample_host_key();
        let now = 1_700_000_000;
        let record = new_managed_host_session_record(
            Uuid::from_u128(10),
            Uuid::from_u128(20),
            1,
            "local".into(),
            host_key,
            Uuid::from_u128(30),
            None,
            now,
        );
        assert!(record.is_active(now));
        assert!(record.is_active(now + MANAGED_HOST_INACTIVITY_SECS - 1));
        assert!(!record.is_active(now + MANAGED_HOST_INACTIVITY_SECS));

        let mut refreshed = record.clone();
        refreshed.inactivity_expires_at = now + MANAGED_HOST_ABSOLUTE_SECS + 1000;
        assert_eq!(
            refreshed.effective_expiry(),
            now + MANAGED_HOST_ABSOLUTE_SECS
        );
        assert!(!refreshed.is_active(now + MANAGED_HOST_ABSOLUTE_SECS));
    }

    #[test]
    fn aead_session_record_defaults_missing_client_app_for_pre_existing_rows() {
        let root = [0x42u8; 32];
        let sid = Uuid::from_u128(11);
        let user_id = Uuid::from_u128(22);
        let legacy_json = serde_json::json!({
            "version": AUTH_SESSION_RECORD_VERSION,
            "session_id": sid,
            "user_id": user_id,
            "project_id": 7,
            "deployment": "local",
            "category": "user",
            "host_public_key": null,
            "revision": 0,
            "active_refresh_jti": Uuid::from_u128(33),
            "approved_at": 1_700_000_000,
            "last_refreshed_at": 1_700_000_000,
            "inactivity_expires_at": 1_702_592_000,
            "absolute_expires_at": null,
            "revoked_at": null,
            "revocation_reason": null,
            "device_name": null
        });
        let binding = SessionBinding {
            session_id: sid,
            user_id,
            project_id: 7,
            deployment: "local",
            category: SessionCategory::User,
        };
        let key = Zeroizing::new(derive_key(&root, KEY_DOMAIN).unwrap());
        let body = Zeroizing::new(serde_json::to_vec(&legacy_json).unwrap());
        let ciphertext = encrypt_aead_v1(&key, &body, &binding.aad()).unwrap();
        let opened = binding.open(&root, &ciphertext).unwrap();
        assert_eq!(opened.client_app, None);
    }
}
