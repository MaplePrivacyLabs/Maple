//! Enclave-key AEAD session records, managed-host policy, and Ed25519 PoP
//! verification.
//!
//! Expected `(session_id, user_id, project_id, deployment, category)` come from
//! authenticated request context rather than untrusted SQL lookup columns.
//! Copying or mutating a row in PostgreSQL cannot forge, swap across
//! users/projects/deployments/categories, or extend a session; same-row
//! ciphertext rollback remains a separate PostgreSQL storage-integrity threat.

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
pub(crate) const MANAGED_HOST_REFRESH_GRACE_SECS: i64 = 60;
pub(crate) const USER_REFRESH_GRACE_SECS: i64 = 60;
pub(crate) const MAX_DEVICE_NAME_BYTES: usize = 128;
pub(crate) const MAX_CLIENT_APP_BYTES: usize = 64;

const REDEEM_POP_DOMAIN: &[u8] = b"maple.managed-host.redeem.v1\0";
const REFRESH_POP_DOMAIN: &[u8] = b"maple.managed-host.refresh.v1\0";
const LOGOUT_POP_DOMAIN: &[u8] = b"maple.managed-host.logout.v1\0";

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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostProofAlgorithm {
    #[default]
    Ed25519,
}

impl HostProofAlgorithm {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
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
    SessionLimitEvicted,
    PasskeyEnrolled,
    PasskeyRemoved,
    PasskeyRecovered,
}

/// Authenticated passkey identity stored inside an AEAD-sealed user
/// `AuthSessionRecord`. Keying revocation on `credential_lookup_hash` binds
/// session attribution to the cryptographic credential rather than the
/// mutable `user_passkeys.id` row UUID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PasskeySessionAttribution {
    pub passkey_id: Uuid,
    pub credential_lookup_hash: [u8; 32],
}

impl PasskeySessionAttribution {
    pub const fn new(passkey_id: Uuid, credential_lookup_hash: [u8; 32]) -> Self {
        Self {
            passkey_id,
            credential_lookup_hash,
        }
    }

    pub fn credential_lookup_hash_hex(&self) -> String {
        hex::encode(self.credential_lookup_hash)
    }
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
    #[serde(default)]
    pub proof_algorithm: Option<HostProofAlgorithm>,
    pub revision: u64,
    pub active_refresh_jti: Uuid,
    #[serde(default)]
    pub previous_refresh_jti: Option<Uuid>,
    #[serde(default)]
    pub previous_refresh_grace_until: Option<i64>,
    pub approved_at: i64,
    pub last_refreshed_at: i64,
    pub inactivity_expires_at: i64,
    pub absolute_expires_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub revocation_reason: Option<RevocationReason>,
    pub device_name: Option<String>,
    #[serde(default)]
    pub client_app: Option<String>,
    /// The `user_passkeys.id` this durable session authenticated with. Only
    /// set for `AuthMethod::PasswordPasskey` sessions; `None` on every
    /// pre-passkey record. Omitted from the wire format entirely when unset
    /// so ordinary records stay byte-compatible with pre-passkey servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passkey_id: Option<Uuid>,
    /// Hex-encoded HMAC-SHA256 `credential_lookup_hash` of the passkey this
    /// durable session authenticated with. Always paired with `passkey_id` on
    /// `AuthMethod::PasswordPasskey` sessions and omitted when unset so
    /// ordinary records stay byte-compatible with pre-passkey servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passkey_credential_lookup_hash: Option<String>,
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

    pub fn passkey_attribution(&self) -> Result<Option<PasskeySessionAttribution>, EncryptError> {
        match (
            self.passkey_id,
            self.passkey_credential_lookup_hash.as_deref(),
        ) {
            (None, None) => Ok(None),
            (Some(passkey_id), Some(hash_hex)) => {
                let credential_lookup_hash =
                    parse_lowercase_hex_32(hash_hex).ok_or(EncryptError::FailedToDecrypt)?;
                Ok(Some(PasskeySessionAttribution::new(
                    passkey_id,
                    credential_lookup_hash,
                )))
            }
            _ => Err(EncryptError::FailedToDecrypt),
        }
    }

    pub fn set_passkey_attribution(&mut self, attribution: Option<PasskeySessionAttribution>) {
        match attribution {
            Some(attribution) => {
                self.passkey_id = Some(attribution.passkey_id);
                self.passkey_credential_lookup_hash =
                    Some(attribution.credential_lookup_hash_hex());
            }
            None => {
                self.passkey_id = None;
                self.passkey_credential_lookup_hash = None;
            }
        }
    }
}

fn parse_lowercase_hex_32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64
        || text
            .bytes()
            .any(|c| !c.is_ascii_digit() && !(b'a'..=b'f').contains(&c))
    {
        return None;
    }
    hex::decode(text).ok()?.try_into().ok()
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
            SessionCategory::User => {
                if record.host_public_key.is_some() || record.proof_algorithm.is_some() {
                    return Err(EncryptError::FailedToDecrypt);
                }
                // Passkey attribution must either be completely absent or carry
                // both a row UUID and a valid 32-byte lowercase hex lookup hash.
                record.passkey_attribution()?;
            }
            SessionCategory::ManagedWorkHost => {
                if record.passkey_id.is_some() || record.passkey_credential_lookup_hash.is_some() {
                    return Err(EncryptError::FailedToDecrypt);
                }
                let algorithm = record.proof_algorithm.unwrap_or_default();
                if record
                    .host_public_key
                    .as_deref()
                    .and_then(|key| validate_host_public_key(algorithm, key).ok())
                    .is_none()
                {
                    return Err(EncryptError::FailedToDecrypt);
                }
            }
        }
        Ok(record)
    }
}

/// Request extension inserted exclusively for authenticated `managed_work_host`
/// callers. Managed hosts never receive `AuthContext`; route wiring in
/// `main.rs` and the explicit path allowlist in `openai_auth.rs` enforce which
/// routes accept a managed-host token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedHostContext {
    pub session_id: Uuid,
    pub category: SessionCategory,
    pub host_public_key: String,
}

/// Request extension inserted for authenticated ordinary user callers that
/// carry a durable `auth_sessions` `sid`. Legacy stateless user tokens omit it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DurableUserSession {
    pub session_id: Uuid,
}

pub fn validate_host_public_key(algorithm: HostProofAlgorithm, text: &str) -> Result<(), ApiError> {
    match algorithm {
        HostProofAlgorithm::Ed25519 => parse_ed25519_public_key(text).map(|_| ()),
    }
}

fn parse_ed25519_public_key(text: &str) -> Result<VerifyingKey, ApiError> {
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

fn parse_ed25519_signature(text: &str) -> Result<Signature, ApiError> {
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
    managed_host_pop_message(
        REFRESH_POP_DOMAIN,
        refresh_token,
        transport_session_id,
        transport_request_id,
        host_public_key,
    )
}

/// Canonical PoP payload for `POST /auth/managed-host/logout`:
/// `maple.managed-host.logout.v1\0<sha256_hex(refresh_token)>\0<transport_session_id>\0<transport_request_id>\0<host_public_key>`
pub fn managed_host_logout_pop_message(
    refresh_token: &str,
    transport_session_id: SessionId,
    transport_request_id: RequestId,
    host_public_key: &str,
) -> Vec<u8> {
    managed_host_pop_message(
        LOGOUT_POP_DOMAIN,
        refresh_token,
        transport_session_id,
        transport_request_id,
        host_public_key,
    )
}

fn managed_host_pop_message(
    domain: &[u8],
    token: &str,
    transport_session_id: SessionId,
    transport_request_id: RequestId,
    host_public_key: &str,
) -> Vec<u8> {
    let token_hash = sha256_hex(token);
    let sid = transport_session_id.to_string();
    let rid = transport_request_id.to_string();
    let mut message = Vec::with_capacity(
        domain.len() + token_hash.len() + sid.len() + rid.len() + host_public_key.len() + 3,
    );
    message.extend_from_slice(domain);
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
    algorithm: HostProofAlgorithm,
    host_public_key: &str,
    message: &[u8],
    signature_hex: &str,
) -> Result<(), ApiError> {
    match algorithm {
        HostProofAlgorithm::Ed25519 => {
            let verifying_key =
                parse_ed25519_public_key(host_public_key).map_err(|_| ApiError::InvalidJwt)?;
            let signature =
                parse_ed25519_signature(signature_hex).map_err(|_| ApiError::InvalidJwt)?;
            verifying_key
                .verify_strict(message, &signature)
                .map_err(|_| ApiError::InvalidJwt)
        }
    }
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
        proof_algorithm: None,
        revision: 0,
        active_refresh_jti: refresh_jti,
        previous_refresh_jti: None,
        previous_refresh_grace_until: None,
        approved_at: now,
        last_refreshed_at: now,
        inactivity_expires_at: now.saturating_add(refresh_ttl_secs),
        absolute_expires_at: None,
        revoked_at: None,
        revocation_reason: None,
        device_name: None,
        client_app: sanitize_client_app(client_app.as_deref()),
        passkey_id: None,
        passkey_credential_lookup_hash: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub fn new_managed_host_session_record(
    session_id: Uuid,
    user_id: Uuid,
    project_id: i32,
    deployment: String,
    proof_algorithm: HostProofAlgorithm,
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
        proof_algorithm: Some(proof_algorithm),
        revision: 0,
        active_refresh_jti: refresh_jti,
        previous_refresh_jti: None,
        previous_refresh_grace_until: None,
        approved_at: now,
        last_refreshed_at: now,
        inactivity_expires_at: now.saturating_add(MANAGED_HOST_INACTIVITY_SECS),
        absolute_expires_at: Some(now.saturating_add(MANAGED_HOST_ABSOLUTE_SECS)),
        revoked_at: None,
        revocation_reason: None,
        device_name,
        client_app: Some(SessionCategory::ManagedWorkHost.as_str().to_owned()),
        passkey_id: None,
        passkey_credential_lookup_hash: None,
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
            HostProofAlgorithm::Ed25519,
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
        let logout_msg = managed_host_logout_pop_message("grant-token", sid, rid, &host_key);
        assert_ne!(redeem_msg, refresh_msg);
        assert_ne!(redeem_msg, logout_msg);
        assert_ne!(refresh_msg, logout_msg);

        let sig = hex::encode(signing.sign(&redeem_msg).to_bytes());
        assert!(
            verify_managed_host_pop(HostProofAlgorithm::Ed25519, &host_key, &redeem_msg, &sig)
                .is_ok()
        );
        assert!(verify_managed_host_pop(
            HostProofAlgorithm::Ed25519,
            &host_key,
            &refresh_msg,
            &sig
        )
        .is_err());
        assert!(
            verify_managed_host_pop(HostProofAlgorithm::Ed25519, &host_key, &logout_msg, &sig)
                .is_err()
        );
    }

    #[test]
    fn shared_golden_pop_test_vectors_match_sdk() {
        const EXPECTED_PUBKEY: &str =
            "2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12";
        const EXPECTED_REDEEM_MSG_HEX: &str = "6d61706c652e6d616e616765642d686f73742e72656465656d2e763100303934663965383034356664623538653163623932653933366666303562303465366434646631323738633866366162303734633765316362626463356630340030313032303330343035303630373038303930613062306330643065306631300031313132313331343135313631373138313931613162316331643165316632300032313532663864313962373931643234343533323432653135663265616236636237636666613762366135656433303039373936306530363938383164623132";
        const EXPECTED_REDEEM_SIG_HEX: &str = "6757dcaad4e4f68d1b4cd161cedbce16cfb148c60d82e9fc523d1efcec7fe66656061e5df2c6d4f197184cab5c3b27193e499698099e30075b77d9fc85c34a0e";
        const EXPECTED_REFRESH_MSG_HEX: &str = "6d61706c652e6d616e616765642d686f73742e726566726573682e763100303934663965383034356664623538653163623932653933366666303562303465366434646631323738633866366162303734633765316362626463356630340030313032303330343035303630373038303930613062306330643065306631300031313132313331343135313631373138313931613162316331643165316632300032313532663864313962373931643234343533323432653135663265616236636237636666613762366135656433303039373936306530363938383164623132";
        const EXPECTED_REFRESH_SIG_HEX: &str = "6bc11089e58a81c8d174425f68333b1c9ecb1467aeae45c881fd09c677df88269f7c317e234d8ce458f0b9deec3b85c5ba3cabd88147ba9047e8a2ecce8e9808";
        const EXPECTED_LOGOUT_MSG_HEX: &str = "6d61706c652e6d616e616765642d686f73742e6c6f676f75742e763100303934663965383034356664623538653163623932653933366666303562303465366434646631323738633866366162303734633765316362626463356630340030313032303330343035303630373038303930613062306330643065306631300031313132313331343135313631373138313931613162316331643165316632300032313532663864313962373931643234343533323432653135663265616236636237636666613762366135656433303039373936306530363938383164623132";
        const EXPECTED_LOGOUT_SIG_HEX: &str = "15d60534595c84cc36f9a9194ffe81cbb0546657fef5035eac8bdb361719bc4809a5d05c9ec648991078fdd90bf3f6d65e30e9b0a55caa214194a0bf5f6f5907";

        let signing = SigningKey::from_bytes(&[0x42u8; 32]);
        let pubkey = hex::encode(signing.verifying_key().as_bytes());
        assert_eq!(pubkey, EXPECTED_PUBKEY);

        let token = "golden-pop-token-v1";
        let sid = SessionId::from_bytes([
            0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
            0x0f, 0x10,
        ]);
        let rid = RequestId::from_bytes([
            0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d, 0x1e,
            0x1f, 0x20,
        ]);
        assert_eq!(sid.to_string(), "0102030405060708090a0b0c0d0e0f10");
        assert_eq!(rid.to_string(), "1112131415161718191a1b1c1d1e1f20");

        let redeem_msg = managed_host_redeem_pop_message(token, sid, rid, &pubkey);
        let refresh_msg = managed_host_refresh_pop_message(token, sid, rid, &pubkey);
        let logout_msg = managed_host_logout_pop_message(token, sid, rid, &pubkey);

        let redeem_sig = hex::encode(signing.sign(&redeem_msg).to_bytes());
        let refresh_sig = hex::encode(signing.sign(&refresh_msg).to_bytes());
        let logout_sig = hex::encode(signing.sign(&logout_msg).to_bytes());

        assert_eq!(hex::encode(&redeem_msg), EXPECTED_REDEEM_MSG_HEX);
        assert_eq!(redeem_sig, EXPECTED_REDEEM_SIG_HEX);
        assert_eq!(hex::encode(&refresh_msg), EXPECTED_REFRESH_MSG_HEX);
        assert_eq!(refresh_sig, EXPECTED_REFRESH_SIG_HEX);
        assert_eq!(hex::encode(&logout_msg), EXPECTED_LOGOUT_MSG_HEX);
        assert_eq!(logout_sig, EXPECTED_LOGOUT_SIG_HEX);

        assert!(verify_managed_host_pop(
            HostProofAlgorithm::Ed25519,
            &pubkey,
            &redeem_msg,
            &redeem_sig
        )
        .is_ok());
        assert!(verify_managed_host_pop(
            HostProofAlgorithm::Ed25519,
            &pubkey,
            &refresh_msg,
            &refresh_sig
        )
        .is_ok());
        assert!(verify_managed_host_pop(
            HostProofAlgorithm::Ed25519,
            &pubkey,
            &logout_msg,
            &logout_sig
        )
        .is_ok());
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
            HostProofAlgorithm::Ed25519,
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
        assert_eq!(opened.previous_refresh_jti, None);
        assert_eq!(opened.previous_refresh_grace_until, None);
        assert_eq!(opened.passkey_id, None);
        assert_eq!(opened.passkey_credential_lookup_hash, None);
        assert_eq!(opened.passkey_attribution().unwrap(), None);
    }

    #[test]
    fn aead_session_record_round_trips_passkey_attribution_and_rejects_partial_fields() {
        let root = [0x42u8; 32];
        let sid = Uuid::from_u128(41);
        let user_id = Uuid::from_u128(42);
        let passkey_id = Uuid::from_u128(77);
        let lookup_hash = [0x5Au8; 32];
        let attribution = PasskeySessionAttribution::new(passkey_id, lookup_hash);
        let mut record = new_user_session_record(
            sid,
            user_id,
            7,
            "local".into(),
            Uuid::from_u128(43),
            90 * 24 * 60 * 60,
            None,
        );
        record.set_passkey_attribution(Some(attribution));
        record.revoked_at = Some(1_700_000_100);
        record.revocation_reason = Some(RevocationReason::PasskeyEnrolled);

        let binding = SessionBinding {
            session_id: sid,
            user_id,
            project_id: 7,
            deployment: "local",
            category: SessionCategory::User,
        };
        let ciphertext = binding.seal(&root, &record).unwrap();
        let opened = binding.open(&root, &ciphertext).unwrap();
        assert_eq!(opened.passkey_id, Some(passkey_id));
        assert_eq!(
            opened.passkey_credential_lookup_hash.as_deref(),
            Some(hex::encode(lookup_hash).as_str())
        );
        assert_eq!(opened.passkey_attribution().unwrap(), Some(attribution));
        assert_eq!(
            opened.revocation_reason,
            Some(RevocationReason::PasskeyEnrolled)
        );

        // Partial or malformed passkey attribution must fail closed on open.
        let mut id_only = record.clone();
        id_only.passkey_credential_lookup_hash = None;
        let id_only_ct = binding.seal(&root, &id_only).unwrap();
        assert!(binding.open(&root, &id_only_ct).is_err());

        let mut hash_only = record.clone();
        hash_only.passkey_id = None;
        let hash_only_ct = binding.seal(&root, &hash_only).unwrap();
        assert!(binding.open(&root, &hash_only_ct).is_err());

        let mut malformed_hash = record.clone();
        malformed_hash.passkey_credential_lookup_hash = Some("not-hex".to_owned());
        let malformed_ct = binding.seal(&root, &malformed_hash).unwrap();
        assert!(binding.open(&root, &malformed_ct).is_err());

        for reason in [
            RevocationReason::PasskeyEnrolled,
            RevocationReason::PasskeyRemoved,
            RevocationReason::PasskeyRecovered,
        ] {
            let json = serde_json::to_string(&reason).unwrap();
            let parsed: RevocationReason = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, reason);
        }
        assert_eq!(
            serde_json::to_string(&RevocationReason::PasskeyEnrolled).unwrap(),
            "\"passkey_enrolled\""
        );
        assert_eq!(
            serde_json::to_string(&RevocationReason::PasskeyRemoved).unwrap(),
            "\"passkey_removed\""
        );
        assert_eq!(
            serde_json::to_string(&RevocationReason::PasskeyRecovered).unwrap(),
            "\"passkey_recovered\""
        );
    }
}

/// Golden tests against a fixture produced by the real `origin/master`
/// (`36cfc232a9ccb33b942ad3bf5e8bd79595383c84`) implementation of
/// `AuthSessionRecord` and `SessionBinding`. The fixture lives at
/// `tests/fixtures/auth_session_record_master.json` and must be regenerated
/// only from that master revision; do not hand-edit it. These tests pin the
/// wire key-set and variant-set of ordinary (non-passkey) records so a
/// silent serialization drift breaks CI before it breaks a rolling upgrade.
#[cfg(test)]
mod master_fixture_tests {
    use super::*;
    use serde_json::Value;

    const MASTER_REVISION: &str = "36cfc232a9ccb33b942ad3bf5e8bd79595383c84";
    const FIXTURE_JSON: &str = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/auth_session_record_master.json"
    ));

    /// Key set of an ordinary record on master. `passkey_id` must never
    /// appear for records that do not use a passkey.
    const MASTER_USER_KEYS: &[&str] = &[
        "version",
        "session_id",
        "user_id",
        "project_id",
        "deployment",
        "category",
        "host_public_key",
        "proof_algorithm",
        "revision",
        "active_refresh_jti",
        "previous_refresh_jti",
        "previous_refresh_grace_until",
        "approved_at",
        "last_refreshed_at",
        "inactivity_expires_at",
        "absolute_expires_at",
        "revoked_at",
        "revocation_reason",
        "device_name",
        "client_app",
    ];

    /// Master's full RevocationReason vocabulary. Candidate adds
    /// passkey_enrolled/passkey_removed/passkey_recovered, which are only
    /// emitted for passkey sessions and are rejected by master readers by
    /// design; ordinary records never serialize them.
    const MASTER_REVOCATION_REASONS: &[&str] = &[
        "logout",
        "user_revoked_session",
        "user_revoked_host",
        "password_changed",
        "refresh_reuse_detected",
        "session_limit_evicted",
    ];

    struct FixtureRecord {
        name: String,
        category: String,
        deployment: String,
        record_json: String,
        sealed_hex: String,
    }

    fn fixture() -> (String, [u8; 32], Vec<FixtureRecord>) {
        let root: Value = serde_json::from_str(FIXTURE_JSON).expect("fixture must be valid JSON");
        assert_eq!(
            root["master_revision"].as_str().unwrap(),
            MASTER_REVISION,
            "fixture must be produced by the pinned origin/master revision"
        );
        let key_bytes = hex::decode(root["enclave_key_hex"].as_str().unwrap())
            .expect("fixture enclave_key_hex must be hex");
        let enclave_key: [u8; 32] = key_bytes.try_into().expect("fixture key must be 32 bytes");
        let records = root["records"]
            .as_array()
            .expect("fixture records must be an array")
            .iter()
            .map(|entry| FixtureRecord {
                name: entry["name"].as_str().unwrap().to_owned(),
                category: entry["category"].as_str().unwrap().to_owned(),
                deployment: entry["deployment"].as_str().unwrap().to_owned(),
                record_json: entry["record_json"].as_str().unwrap().to_owned(),
                sealed_hex: entry["sealed_hex"].as_str().unwrap().to_owned(),
            })
            .collect();
        (
            root["enclave_key_hex"].as_str().unwrap().to_owned(),
            enclave_key,
            records,
        )
    }

    #[test]
    fn master_records_round_trip_byte_identically() {
        let (_, _enclave_key, records) = fixture();
        assert!(!records.is_empty());
        for fixture_record in &records {
            let parsed: AuthSessionRecord = serde_json::from_str(&fixture_record.record_json)
                .expect("candidate must parse master's exact bytes");
            let serialized = serde_json::to_string(&parsed).unwrap();
            assert_eq!(
                serialized, fixture_record.record_json,
                "candidate serialization must be byte-identical to master for `{}`",
                fixture_record.name
            );
        }
    }

    #[test]
    fn master_records_have_exact_key_and_variant_sets() {
        let (_, _, records) = fixture();
        for fixture_record in &records {
            let value: Value = serde_json::from_str(&fixture_record.record_json).unwrap();
            let object = value.as_object().unwrap();
            let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
            keys.sort_unstable();
            let mut expected = MASTER_USER_KEYS.to_vec();
            expected.sort_unstable();
            assert_eq!(
                keys, expected,
                "ordinary record `{}` must serialize exactly the master key set",
                fixture_record.name
            );
            assert!(
                !object.contains_key("passkey_id"),
                "ordinary record `{}` must omit passkey_id entirely",
                fixture_record.name
            );
            assert!(
                !object.contains_key("passkey_credential_lookup_hash"),
                "ordinary record `{}` must omit passkey_credential_lookup_hash entirely",
                fixture_record.name
            );
            if let Some(reason) = object.get("revocation_reason").and_then(Value::as_str) {
                assert!(
                    MASTER_REVOCATION_REASONS.contains(&reason),
                    "ordinary record `{}` must only carry master revocation reasons",
                    fixture_record.name
                );
            }
        }
    }

    #[test]
    fn candidate_opens_master_sealed_records() {
        let (key_hex, enclave_key, records) = fixture();
        assert_eq!(key_hex.len(), 64);
        for fixture_record in &records {
            let category = match fixture_record.category.as_str() {
                "user" => SessionCategory::User,
                "managed_work_host" => SessionCategory::ManagedWorkHost,
                other => panic!("unexpected category in fixture: {other}"),
            };
            let expected: AuthSessionRecord =
                serde_json::from_str(&fixture_record.record_json).unwrap();
            let binding = SessionBinding {
                session_id: expected.session_id,
                user_id: expected.user_id,
                project_id: expected.project_id,
                deployment: &fixture_record.deployment,
                category,
            };
            let ciphertext = hex::decode(&fixture_record.sealed_hex).unwrap();
            let opened = binding.open(&enclave_key, &ciphertext).unwrap_or_else(|_| {
                panic!(
                    "candidate must open master-sealed `{}`",
                    fixture_record.name
                )
            });
            assert_eq!(opened, expected);
        }
    }

    #[test]
    fn candidate_sealed_records_match_master_plaintext_bytes() {
        let (_, enclave_key, records) = fixture();
        for fixture_record in &records {
            let expected: AuthSessionRecord =
                serde_json::from_str(&fixture_record.record_json).unwrap();
            let category = match fixture_record.category.as_str() {
                "user" => SessionCategory::User,
                "managed_work_host" => SessionCategory::ManagedWorkHost,
                other => panic!("unexpected category in fixture: {other}"),
            };
            let binding = SessionBinding {
                session_id: expected.session_id,
                user_id: expected.user_id,
                project_id: expected.project_id,
                deployment: &fixture_record.deployment,
                category,
            };
            // The AAD and record bytes are identical across versions, so a
            // master node can open what the candidate seals (and vice versa).
            let sealed = binding.seal(&enclave_key, &expected).unwrap();
            let opened = binding.open(&enclave_key, &sealed).unwrap();
            assert_eq!(
                serde_json::to_string(&opened).unwrap(),
                fixture_record.record_json
            );
        }
    }

    /// The old-reader boundary: candidates may emit `passkey_id` and the new
    /// `RevocationReason` variants for passkey sessions, which master nodes
    /// reject by design. This test pins that boundary so the rollout gate
    /// keeps first enrollment closed until old readers have drained.
    #[test]
    fn passkey_records_extend_but_do_not_replace_master_vocabulary() {
        let base: AuthSessionRecord = serde_json::from_str(&fixture().2[0].record_json).unwrap();
        let mut passkey_record = base.clone();
        let lookup_hash = [0xABu8; 32];
        passkey_record.set_passkey_attribution(Some(PasskeySessionAttribution::new(
            Uuid::from_u128(0x9999_9999_9999_9999_9999_9999_9999_9999),
            lookup_hash,
        )));
        passkey_record.revocation_reason = Some(RevocationReason::PasskeyEnrolled);
        let serialized = serde_json::to_string(&passkey_record).unwrap();
        assert!(serialized.contains("\"passkey_id\":\"99999999-9999-9999-9999-999999999999\""));
        assert!(serialized.contains(&format!(
            "\"passkey_credential_lookup_hash\":\"{}\"",
            hex::encode(lookup_hash)
        )));
        assert!(serialized.contains("\"revocation_reason\":\"passkey_enrolled\""));

        let master_reasons = serde_json::to_value(MASTER_REVOCATION_REASONS).unwrap();
        for reason in [
            RevocationReason::PasskeyEnrolled,
            RevocationReason::PasskeyRemoved,
            RevocationReason::PasskeyRecovered,
        ] {
            let serialized_reason = serde_json::to_value(reason).unwrap();
            assert!(
                !master_reasons
                    .as_array()
                    .unwrap()
                    .contains(&serialized_reason),
                "passkey revocation reasons must stay outside the master vocabulary"
            );
        }
        let ordinary = serde_json::to_string(&base).unwrap();
        assert!(!ordinary.contains("passkey_id"));
        assert!(!ordinary.contains("passkey_credential_lookup_hash"));
    }
}
