//! WebAuthn/FIDO2 passkey policy, challenge store, and ceremony helpers.
//!
//! `WebAuthnConfig::from_app_mode` derives the Relying Party identity and
//! allowed origins from the compiled `AppMode` (decision D-013) and constructs
//! the pinned `webauthn-rs-core` verifier. Verified public keys are
//! canonicalized from parsed `COSEKey` coordinates (decision D-008) so the
//! composite `password_passkey` auth binding never depends on CBOR
//! re-serialization.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;
use uuid::Uuid;
use webauthn_rs_core::proto::{
    AttestationConveyancePreference, AttestationFormat, AuthenticationResult, AuthenticationState,
    AuthenticatorTransport, COSEAlgorithm, COSEEC2Key, COSEKey, COSEKeyType, COSERSAKey,
    Credential, CredentialID, ECDSACurve, ParsedAttestation, PublicKeyCredential,
    PublicKeyCredentialCreationOptions, PublicKeyCredentialRequestOptions,
    RegisterPublicKeyCredential, RegisteredExtensions, RegistrationState, UserVerificationPolicy,
};
use webauthn_rs_core::WebauthnCore;
use zeroize::Zeroizing;

use crate::encrypt::{generate_random, CanonicalBytes};
use crate::models::user_passkeys::UserPasskey;
use crate::transport_v2::crypto::SessionId;
use crate::AppMode;

/// Domain tag for canonical passkey public key bytes. The algorithm name and
/// the parsed COSE coordinates are committed to the composite
/// `password_passkey` auth binding and stored in `user_passkeys.public_key_data`.
pub const PASSKEY_PUBLIC_KEY_DOMAIN: &str = "os.passkey-public-key.v1";

/// Advertised WebAuthn ceremony timeout and matching enclave challenge TTL
/// (decision D-009).
const AUTHENTICATOR_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CHALLENGE_TTL: Duration = AUTHENTICATOR_TIMEOUT;
const CHALLENGE_ID_BYTES: usize = 32;
const MAX_CHALLENGES_PER_USER: usize = 8;
const MAX_CHALLENGES_GLOBAL: usize = 4_096;

/// Short-lived monotonic TTL for single-use action-scoped step-up tokens.
pub(crate) const STEP_UP_GRANT_TTL: Duration = Duration::from_secs(2 * 60);
const STEP_UP_TOKEN_BYTES: usize = 32;
const MAX_STEP_UP_GRANTS_PER_USER: usize = 8;
const MAX_STEP_UP_GRANTS_GLOBAL: usize = 4_096;

/// Advertised `pubKeyCredParams` order (decision D-008): prefer ES384, preserve
/// mandatory ES256 for Apple Secure Enclave, keep RS256 for legacy TPMs, and
/// omit EdDSA in v1.
pub const ADVERTISED_COSE_ALGORITHMS: [COSEAlgorithm; 3] = [
    COSEAlgorithm::ES384,
    COSEAlgorithm::ES256,
    COSEAlgorithm::RS256,
];

const PROD_RP_ID: &str = "maple.ai";
const PROD_RP_NAME: &str = "Maple";
const PROD_ALLOWED_ORIGINS: &[&str] = &["https://app.maple.ai", "https://auth.maple.ai"];

const DEV_RP_ID: &str = "maple.ai";
const DEV_RP_NAME: &str = "Maple (Dev)";
const DEV_ALLOWED_ORIGINS: &[&str] = &["https://app-dev.maple.ai", "https://auth-dev.maple.ai"];

const LOCAL_RP_ID: &str = "localhost";
const LOCAL_RP_NAME: &str = "Maple (Local)";
const DEFAULT_LOCAL_ALLOWED_ORIGINS: &[&str] = &["http://localhost:5173", "http://localhost:5174"];

#[derive(Debug, PartialEq, Error)]
pub enum PasskeyError {
    #[error("WebAuthn passkey operations are not supported in app mode '{app_mode}'")]
    UnsupportedAppMode { app_mode: String },
    #[error(
        "invalid WEBAUTHN_ALLOWED_ORIGINS entry '{entry}'; expected http://localhost or http://localhost:<port>"
    )]
    InvalidLocalOrigin { entry: String },
    #[error("unsupported passkey public key algorithm; expected ES256, ES384, or RS256")]
    UnsupportedPublicKeyAlgorithm,
    #[error("invalid canonical passkey public key encoding")]
    InvalidCanonicalPublicKey,
    #[error("stored passkey credential metadata is invalid")]
    InvalidStoredCredential,
    #[error("WebAuthn ceremony failed")]
    WebAuthn(#[from] webauthn_rs_core::error::WebauthnError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ChallengeStoreError {
    #[error("per-user pending passkey challenge limit reached")]
    UserCapacityReached,
    #[error("global pending passkey challenge limit reached")]
    GlobalCapacityReached,
    #[error("passkey challenge store lock poisoned")]
    LockPoisoned,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum StepUpGrantError {
    #[error("per-user passkey step-up grant limit reached")]
    UserCapacityReached,
    #[error("global passkey step-up grant limit reached")]
    GlobalCapacityReached,
    #[error("passkey step-up grant store lock poisoned")]
    LockPoisoned,
}

/// Sensitive actions gated by the reusable two-step passkey step-up ceremony.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepUpAction {
    RegisterPasskey,
    DeletePasskey,
    ChangePassword,
    RecoveryEnroll,
    RecoveryRotate,
    RecoveryDisable,
}

/// The pinned `webauthn-rs-core` verifier plus the RP identity it was
/// constructed from. Routes reject all passkey operations when no config
/// could be derived from the running `AppMode`.
#[derive(Clone)]
pub struct WebAuthnConfig {
    rp_id: String,
    allowed_origins: Vec<Url>,
    core: WebauthnCore,
}

impl WebAuthnConfig {
    /// Builds the fail-closed verifier for the compiled `AppMode`
    /// (decision D-013). `allowed_origins_env` is the raw
    /// `WEBAUTHN_ALLOWED_ORIGINS` value; it is only honored in
    /// `AppMode::Local` and every entry must be `http://localhost` or
    /// `http://localhost:<port>`. `Preview` and `Custom` modes fail closed.
    pub fn from_app_mode(
        app_mode: &AppMode,
        allowed_origins_env: Option<&str>,
    ) -> Result<Self, PasskeyError> {
        let (rp_id, rp_name, allowed_origins) = match app_mode {
            AppMode::Prod => (
                PROD_RP_ID,
                PROD_RP_NAME,
                parse_static_origins(PROD_ALLOWED_ORIGINS),
            ),
            AppMode::Dev => (
                DEV_RP_ID,
                DEV_RP_NAME,
                parse_static_origins(DEV_ALLOWED_ORIGINS),
            ),
            AppMode::Local => {
                let origins = match allowed_origins_env {
                    None => parse_static_origins(DEFAULT_LOCAL_ALLOWED_ORIGINS),
                    Some(raw) => parse_local_allowed_origins(raw)?,
                };
                (LOCAL_RP_ID, LOCAL_RP_NAME, origins)
            }
            AppMode::Preview | AppMode::Custom(_) => {
                return Err(PasskeyError::UnsupportedAppMode {
                    app_mode: app_mode.to_string(),
                });
            }
        };

        // Strict origin matching: no subdomain or port wildcard relaxation.
        // The allowlist above is exact on purpose (decision D-013).
        let core = WebauthnCore::new_unsafe_experts_only(
            rp_name,
            rp_id,
            allowed_origins.clone(),
            AUTHENTICATOR_TIMEOUT,
            None,
            None,
        );

        Ok(Self {
            rp_id: rp_id.to_owned(),
            allowed_origins,
            core,
        })
    }

    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }

    #[cfg(test)]
    pub fn rp_name(&self) -> &str {
        self.core.rp_name()
    }

    pub fn allowed_origins(&self) -> &[Url] {
        &self.allowed_origins
    }

    pub fn start_registration(
        &self,
        user_id: Uuid,
        user_name: &str,
        user_display_name: &str,
        exclude_credentials: Vec<CredentialID>,
    ) -> Result<(PublicKeyCredentialCreationOptions, RegistrationState), PasskeyError> {
        let builder = self
            .core
            .new_challenge_register_builder(user_id.as_bytes(), user_name, user_display_name)?
            .credential_algorithms(ADVERTISED_COSE_ALGORITHMS.to_vec())
            .attestation(AttestationConveyancePreference::None)
            .user_verification_policy(UserVerificationPolicy::Preferred)
            .exclude_credentials(Some(exclude_credentials))
            .require_resident_key(false);

        let (challenge, state) = self.core.generate_challenge_register(builder)?;
        Ok((challenge.public_key, state))
    }

    pub fn finish_registration(
        &self,
        response: &RegisterPublicKeyCredential,
        state: &RegistrationState,
    ) -> Result<Credential, PasskeyError> {
        self.core
            .register_credential(response, state, None)
            .map_err(PasskeyError::from)
    }

    pub fn start_authentication(
        &self,
        credentials: Vec<Credential>,
    ) -> Result<(PublicKeyCredentialRequestOptions, AuthenticationState), PasskeyError> {
        let builder = self
            .core
            .new_challenge_authenticate_builder(
                credentials,
                Some(UserVerificationPolicy::Preferred),
            )?
            .allow_backup_eligible_upgrade(false);

        let (challenge, state) = self.core.generate_challenge_authenticate(builder)?;
        Ok((challenge.public_key, state))
    }

    pub fn finish_authentication(
        &self,
        response: &PublicKeyCredential,
        state: &AuthenticationState,
    ) -> Result<AuthenticationResult, PasskeyError> {
        self.core
            .authenticate_credential(response, state)
            .map_err(PasskeyError::from)
    }
}

fn parse_static_origins(origins: &[&str]) -> Vec<Url> {
    origins
        .iter()
        .map(|origin| Url::parse(origin).expect("hardcoded WebAuthn origin must parse"))
        .collect()
}

fn parse_local_allowed_origins(raw: &str) -> Result<Vec<Url>, PasskeyError> {
    raw.split(',').map(parse_local_origin).collect()
}

fn parse_local_origin(entry: &str) -> Result<Url, PasskeyError> {
    let trimmed = entry.trim();
    let invalid = || PasskeyError::InvalidLocalOrigin {
        entry: entry.to_owned(),
    };
    let url = Url::parse(trimmed).map_err(|_| invalid())?;
    if !is_local_http_origin(&url) {
        return Err(invalid());
    }
    Ok(url)
}

/// WebAuthn in `Local` mode trusts only loopback browser origins
/// (decision D-013): `http://localhost` or `http://localhost:<port>` with no
/// credentials, path, query, or fragment.
fn is_local_http_origin(url: &Url) -> bool {
    url.scheme() == "http"
        && url.host_str() == Some("localhost")
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
}

pub fn cose_algorithm_name(algorithm: COSEAlgorithm) -> Result<&'static str, PasskeyError> {
    match algorithm {
        COSEAlgorithm::ES384 => Ok("es384"),
        COSEAlgorithm::ES256 => Ok("es256"),
        COSEAlgorithm::RS256 => Ok("rs256"),
        _ => Err(PasskeyError::UnsupportedPublicKeyAlgorithm),
    }
}

/// Canonicalizes a verified WebAuthn public key into stable bytes for the
/// composite `password_passkey` auth binding and the
/// `user_passkeys.public_key_data` column (decision D-008). Encodes the
/// algorithm name plus the parsed COSE coordinates — never re-serialized
/// CBOR — so the binding cannot drift across `webauthn-rs-core` versions.
/// Rejects every algorithm outside the advertised
/// `[ES384, ES256, RS256]` set and any curve that disagrees with the
/// algorithm.
pub fn canonical_public_key_bytes(key: &COSEKey) -> Result<Vec<u8>, PasskeyError> {
    let mut facts = CanonicalBytes::new(PASSKEY_PUBLIC_KEY_DOMAIN);
    match (&key.type_, &key.key) {
        (COSEAlgorithm::ES384, COSEKeyType::EC_EC2(ec))
            if matches!(ec.curve, ECDSACurve::SECP384R1) =>
        {
            facts
                .append_str("es384")
                .append_bytes(&ec.x)
                .append_bytes(&ec.y);
        }
        (COSEAlgorithm::ES256, COSEKeyType::EC_EC2(ec))
            if matches!(ec.curve, ECDSACurve::SECP256R1) =>
        {
            facts
                .append_str("es256")
                .append_bytes(&ec.x)
                .append_bytes(&ec.y);
        }
        (COSEAlgorithm::RS256, COSEKeyType::RSA(rsa)) => {
            facts
                .append_str("rs256")
                .append_bytes(&rsa.n)
                .append_bytes(&rsa.e);
        }
        _ => return Err(PasskeyError::UnsupportedPublicKeyAlgorithm),
    }
    Ok(facts.into_bytes())
}

/// Decodes a `COSEKey` from canonical bytes previously produced by
/// [`canonical_public_key_bytes`]. Rejects malformed framing, unknown
/// algorithms, mismatched coordinate lengths, and trailing data.
pub fn cose_key_from_canonical_public_key(bytes: &[u8]) -> Result<COSEKey, PasskeyError> {
    let mut cursor = bytes;
    let domain = read_canonical_str(&mut cursor)?;
    if domain != PASSKEY_PUBLIC_KEY_DOMAIN {
        return Err(PasskeyError::InvalidCanonicalPublicKey);
    }

    let algorithm = read_canonical_str(&mut cursor)?;
    let key = match algorithm {
        "es384" => {
            let x = read_canonical_bytes(&mut cursor)?;
            let y = read_canonical_bytes(&mut cursor)?;
            if x.len() != 48 || y.len() != 48 {
                return Err(PasskeyError::InvalidCanonicalPublicKey);
            }
            COSEKey {
                type_: COSEAlgorithm::ES384,
                key: COSEKeyType::EC_EC2(COSEEC2Key {
                    curve: ECDSACurve::SECP384R1,
                    x: x.to_vec(),
                    y: y.to_vec(),
                }),
            }
        }
        "es256" => {
            let x = read_canonical_bytes(&mut cursor)?;
            let y = read_canonical_bytes(&mut cursor)?;
            if x.len() != 32 || y.len() != 32 {
                return Err(PasskeyError::InvalidCanonicalPublicKey);
            }
            COSEKey {
                type_: COSEAlgorithm::ES256,
                key: COSEKeyType::EC_EC2(COSEEC2Key {
                    curve: ECDSACurve::SECP256R1,
                    x: x.to_vec(),
                    y: y.to_vec(),
                }),
            }
        }
        "rs256" => {
            let n = read_canonical_bytes(&mut cursor)?;
            let e_slice = read_canonical_bytes(&mut cursor)?;
            let e: [u8; 3] = e_slice
                .try_into()
                .map_err(|_| PasskeyError::InvalidCanonicalPublicKey)?;
            if n.is_empty() {
                return Err(PasskeyError::InvalidCanonicalPublicKey);
            }
            COSEKey {
                type_: COSEAlgorithm::RS256,
                key: COSEKeyType::RSA(COSERSAKey { n: n.to_vec(), e }),
            }
        }
        _ => return Err(PasskeyError::UnsupportedPublicKeyAlgorithm),
    };

    if !cursor.is_empty() {
        return Err(PasskeyError::InvalidCanonicalPublicKey);
    }

    // Confirm exact round-trip canonical encoding.
    if canonical_public_key_bytes(&key)? != bytes {
        return Err(PasskeyError::InvalidCanonicalPublicKey);
    }
    Ok(key)
}

fn read_canonical_field<'a>(
    cursor: &mut &'a [u8],
    expected_tag: u8,
) -> Result<&'a [u8], PasskeyError> {
    if cursor.len() < 5 || cursor[0] != expected_tag {
        return Err(PasskeyError::InvalidCanonicalPublicKey);
    }
    let len_bytes: [u8; 4] = cursor[1..5]
        .try_into()
        .map_err(|_| PasskeyError::InvalidCanonicalPublicKey)?;
    let len = u32::from_be_bytes(len_bytes) as usize;
    let remaining = &cursor[5..];
    if remaining.len() < len {
        return Err(PasskeyError::InvalidCanonicalPublicKey);
    }
    let (field, rest) = remaining.split_at(len);
    *cursor = rest;
    Ok(field)
}

fn read_canonical_str<'a>(cursor: &mut &'a [u8]) -> Result<&'a str, PasskeyError> {
    let field = read_canonical_field(cursor, b's')?;
    std::str::from_utf8(field).map_err(|_| PasskeyError::InvalidCanonicalPublicKey)
}

fn read_canonical_bytes<'a>(cursor: &mut &'a [u8]) -> Result<&'a [u8], PasskeyError> {
    read_canonical_field(cursor, b'b')
}

/// Converts verified authenticator transport hints into the PostgreSQL
/// `TEXT[]` representation, filtering unknown values and duplicates.
pub fn transports_for_storage(
    transports: Option<&[AuthenticatorTransport]>,
) -> Vec<Option<String>> {
    let Some(transports) = transports else {
        return Vec::new();
    };
    let mut stored: Vec<Option<String>> = Vec::with_capacity(transports.len());
    for transport in transports {
        if matches!(transport, AuthenticatorTransport::Unknown) {
            continue;
        }
        let label = transport.as_ref().to_owned();
        if !stored.iter().any(|item| item.as_deref() == Some(&label)) {
            stored.push(Some(label));
        }
    }
    stored
}

/// Extracts non-empty transport hint strings for API responses.
pub fn transport_names(stored: &[Option<String>]) -> Vec<String> {
    stored
        .iter()
        .flatten()
        .filter(|name| !name.is_empty())
        .cloned()
        .collect()
}

/// Parses stored transport hint names back into `AuthenticatorTransport` values
/// for `allowCredentials`. Unknown DB hint values are ignored.
pub fn parse_stored_transports(stored: &[Option<String>]) -> Option<Vec<AuthenticatorTransport>> {
    let parsed: Vec<AuthenticatorTransport> = stored
        .iter()
        .flatten()
        .filter_map(|name| AuthenticatorTransport::from_str(name).ok())
        .filter(|transport| !matches!(transport, AuthenticatorTransport::Unknown))
        .collect();
    if parsed.is_empty() {
        None
    } else {
        Some(parsed)
    }
}

/// Reconstructs a `webauthn-rs-core` [`Credential`] from a stored `UserPasskey`
/// row, failing closed on RP ID mismatch, algorithm disagreement, invalid
/// counter, or malformed canonical public key bytes.
pub fn credential_from_stored_passkey(
    passkey: &UserPasskey,
    expected_rp_id: &str,
) -> Result<Credential, PasskeyError> {
    if passkey.rp_id != expected_rp_id || passkey.credential_id.is_empty() {
        return Err(PasskeyError::InvalidStoredCredential);
    }
    let cose_key = cose_key_from_canonical_public_key(&passkey.public_key_data)?;
    if cose_algorithm_name(cose_key.type_)? != passkey.cose_alg {
        return Err(PasskeyError::InvalidStoredCredential);
    }
    let counter =
        u32::try_from(passkey.sign_count).map_err(|_| PasskeyError::InvalidStoredCredential)?;

    Ok(Credential {
        cred_id: passkey.credential_id.clone(),
        cred: cose_key,
        counter,
        transports: parse_stored_transports(&passkey.transports),
        // Decision D-007: request UV=preferred with strict UP=1 in v1, so a
        // credential enrolled with UV=1 can still authenticate over a non-UV
        // path as a second factor after password verification.
        user_verified: false,
        backup_eligible: passkey.backup_eligible,
        backup_state: passkey.backup_state,
        registration_policy: UserVerificationPolicy::Preferred,
        extensions: RegisteredExtensions::none(),
        attestation: ParsedAttestation::default(),
        attestation_format: AttestationFormat::None,
    })
}

/// WebAuthn L2/L3 counter monotonicity. Accepts a counter that strictly
/// advances, plus the `(0, 0)` case for authenticators that never report a
/// counter. A counter that resets to zero after advancing, or fails to
/// advance, is rejected.
pub fn sign_count_is_monotonic(stored: u32, asserted: u32) -> bool {
    (stored == 0 && asserted == 0) || asserted > stored
}

/// `backup_eligible` is immutable after registration: any change between the
/// stored value and the freshly asserted value is rejected as a
/// storage-integrity failure.
pub fn backup_eligible_is_unchanged(stored: bool, asserted: bool) -> bool {
    stored == asserted
}

pub(crate) struct PreparedAuthenticationCredentials {
    pub(crate) credentials: Vec<Credential>,
    pub(crate) verified_public_keys: HashMap<CredentialID, Vec<u8>>,
}

/// Reconstructs the `webauthn-rs-core` credential list and matching canonical
/// public key map for an authentication or step-up assertion ceremony.
pub(crate) fn prepare_authentication_credentials(
    passkeys: &[UserPasskey],
    expected_rp_id: &str,
) -> Result<PreparedAuthenticationCredentials, PasskeyError> {
    let mut credentials = Vec::with_capacity(passkeys.len());
    let mut verified_public_keys = HashMap::with_capacity(passkeys.len());
    for passkey in passkeys {
        let credential = credential_from_stored_passkey(passkey, expected_rp_id)?;
        let canonical_key = canonical_public_key_bytes(&credential.cred)?;
        verified_public_keys.insert(credential.cred_id.clone(), canonical_key);
        credentials.push(credential);
    }
    Ok(PreparedAuthenticationCredentials {
        credentials,
        verified_public_keys,
    })
}

/// Whether an in-flight registration ceremony is enabling passkey 2FA for the
/// first time or enrolling an additional passkey after step-up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegistrationMode {
    First,
    Additional { step_up_passkey_id: Uuid },
}

/// Enclave-memory state for an in-flight passkey registration ceremony.
pub(crate) struct PendingRegistrationChallenge {
    pub(crate) user_id: Uuid,
    pub(crate) project_id: i32,
    pub(crate) mode: RegistrationMode,
    pub(crate) label: String,
    pub(crate) verified_password_verifier: Zeroizing<String>,
    pub(crate) expected_password_enc: Vec<u8>,
    pub(crate) registration_state: RegistrationState,
}

impl fmt::Debug for PendingRegistrationChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingRegistrationChallenge")
            .field("user_id", &self.user_id)
            .field("project_id", &self.project_id)
            .field("mode", &self.mode)
            .field("label", &"[redacted]")
            .field("verified_password_verifier", &"[redacted]")
            .field("expected_password_enc", &"[redacted]")
            .field("registration_state", &"[redacted]")
            .finish()
    }
}

/// Enclave-memory state for an in-flight `/login/v2` passkey assertion.
pub(crate) struct PendingLoginChallenge {
    pub(crate) user_id: Uuid,
    pub(crate) project_id: i32,
    pub(crate) verified_password_verifier: Zeroizing<String>,
    pub(crate) expected_password_enc: Vec<u8>,
    pub(crate) authentication_state: AuthenticationState,
    /// Canonical public key bytes for each credential passed into
    /// `authentication_state`, keyed by `credential_id`. Ensures the composite
    /// `auth_binding` commits to the exact parsed `COSEKey` that verified the
    /// WebAuthn signature.
    pub(crate) verified_public_keys: HashMap<CredentialID, Vec<u8>>,
}

impl fmt::Debug for PendingLoginChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingLoginChallenge")
            .field("user_id", &self.user_id)
            .field("project_id", &self.project_id)
            .field("verified_password_verifier", &"[redacted]")
            .field("expected_password_enc", &"[redacted]")
            .field("authentication_state", &"[redacted]")
            .field(
                "verified_public_keys_count",
                &self.verified_public_keys.len(),
            )
            .finish()
    }
}

/// Enclave-memory state for an in-flight `/protected/passkeys/step-up/*`
/// assertion ceremony.
pub(crate) struct PendingStepUpChallenge {
    pub(crate) user_id: Uuid,
    pub(crate) project_id: i32,
    pub(crate) action: StepUpAction,
    pub(crate) verified_password_verifier: Zeroizing<String>,
    pub(crate) expected_password_enc: Vec<u8>,
    pub(crate) authentication_state: AuthenticationState,
    /// Canonical public key bytes for each credential passed into
    /// `authentication_state`, keyed by `credential_id`.
    pub(crate) verified_public_keys: HashMap<CredentialID, Vec<u8>>,
}

impl fmt::Debug for PendingStepUpChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingStepUpChallenge")
            .field("user_id", &self.user_id)
            .field("project_id", &self.project_id)
            .field("action", &self.action)
            .field("verified_password_verifier", &"[redacted]")
            .field("expected_password_enc", &"[redacted]")
            .field("authentication_state", &"[redacted]")
            .field(
                "verified_public_keys_count",
                &self.verified_public_keys.len(),
            )
            .finish()
    }
}

pub(crate) enum PendingPasskeyChallenge {
    Registration(Box<PendingRegistrationChallenge>),
    Login(Box<PendingLoginChallenge>),
    StepUp(Box<PendingStepUpChallenge>),
}

impl PendingPasskeyChallenge {
    fn user_id(&self) -> Uuid {
        match self {
            Self::Registration(pending) => pending.user_id,
            Self::Login(pending) => pending.user_id,
            Self::StepUp(pending) => pending.user_id,
        }
    }

    fn kind(&self) -> ChallengeKind {
        match self {
            Self::Registration(_) => ChallengeKind::Registration,
            Self::Login(_) => ChallengeKind::Login,
            Self::StepUp(_) => ChallengeKind::StepUp,
        }
    }
}

impl fmt::Debug for PendingPasskeyChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Registration(pending) => f.debug_tuple("Registration").field(pending).finish(),
            Self::Login(pending) => f.debug_tuple("Login").field(pending).finish(),
            Self::StepUp(pending) => f.debug_tuple("StepUp").field(pending).finish(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChallengeKind {
    Registration,
    Login,
    StepUp,
}

struct StoredPasskeyChallenge {
    session_id: SessionId,
    expires_at: Instant,
    payload: PendingPasskeyChallenge,
}

impl fmt::Debug for StoredPasskeyChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredPasskeyChallenge")
            .field("session_id", &"[redacted]")
            .field("expires_at", &self.expires_at)
            .field("payload", &self.payload)
            .finish()
    }
}

#[derive(Default)]
struct PasskeyChallengeStoreInner {
    entries: HashMap<String, StoredPasskeyChallenge>,
}

/// Bounded enclave-memory store for single-use WebAuthn challenges bound to
/// Transport V2/V3 sessions (decision D-009).
///
/// Enforces:
/// - 5-minute monotonic (`Instant`) TTL;
/// - per-`TransportSession` cap of 1 (inserting a new challenge replaces any
///   prior pending challenge for the same session);
/// - per-`user_id` cap of 8;
/// - global cap of 4,096.
#[derive(Clone)]
pub(crate) struct PasskeyChallengeStore {
    inner: Arc<Mutex<PasskeyChallengeStoreInner>>,
    ttl: Duration,
    max_per_user: usize,
    max_total: usize,
}

impl fmt::Debug for PasskeyChallengeStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pending_count = self.inner.lock().map(|inner| inner.entries.len()).ok();
        f.debug_struct("PasskeyChallengeStore")
            .field("pending_count", &pending_count)
            .field("ttl", &self.ttl)
            .field("max_per_user", &self.max_per_user)
            .field("max_total", &self.max_total)
            .finish()
    }
}

impl Default for PasskeyChallengeStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PasskeyChallengeStore {
    pub(crate) fn new() -> Self {
        Self::with_limits(
            CHALLENGE_TTL,
            MAX_CHALLENGES_PER_USER,
            MAX_CHALLENGES_GLOBAL,
        )
    }

    pub(crate) fn with_limits(ttl: Duration, max_per_user: usize, max_total: usize) -> Self {
        assert!(max_per_user > 0, "per-user challenge cap must be positive");
        assert!(max_total > 0, "global challenge cap must be positive");
        Self {
            inner: Arc::new(Mutex::new(PasskeyChallengeStoreInner::default())),
            ttl,
            max_per_user,
            max_total,
        }
    }

    pub(crate) fn insert(
        &self,
        session_id: SessionId,
        payload: PendingPasskeyChallenge,
    ) -> Result<String, ChallengeStoreError> {
        self.insert_at(session_id, payload, Instant::now())
    }

    fn insert_at(
        &self,
        session_id: SessionId,
        payload: PendingPasskeyChallenge,
        now: Instant,
    ) -> Result<String, ChallengeStoreError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| ChallengeStoreError::LockPoisoned)?;

        // Purge expired challenges before checking caps.
        inner.entries.retain(|_, entry| entry.expires_at > now);

        // Per-session cap of 1: replacing any prior pending challenge for this
        // TransportSession happens before checking user/global caps so a user
        // restarting a prompt on the same session never hits their own slot.
        inner
            .entries
            .retain(|_, entry| entry.session_id != session_id);

        let user_id = payload.user_id();
        let user_count = inner
            .entries
            .values()
            .filter(|entry| entry.payload.user_id() == user_id)
            .count();
        if user_count >= self.max_per_user {
            return Err(ChallengeStoreError::UserCapacityReached);
        }

        if inner.entries.len() >= self.max_total {
            return Err(ChallengeStoreError::GlobalCapacityReached);
        }

        let challenge_id = URL_SAFE_NO_PAD.encode(generate_random::<CHALLENGE_ID_BYTES>());
        let expires_at = now
            .checked_add(self.ttl)
            .expect("passkey challenge TTL must fit in Instant");
        inner.entries.insert(
            challenge_id.clone(),
            StoredPasskeyChallenge {
                session_id,
                expires_at,
                payload,
            },
        );
        Ok(challenge_id)
    }

    pub(crate) fn consume_registration(
        &self,
        challenge_id: &str,
        session_id: SessionId,
        user_id: Uuid,
    ) -> Option<PendingRegistrationChallenge> {
        match self.consume_at(
            challenge_id,
            session_id,
            Some(user_id),
            ChallengeKind::Registration,
            Instant::now(),
        ) {
            Some(PendingPasskeyChallenge::Registration(pending)) => Some(*pending),
            _ => None,
        }
    }

    pub(crate) fn consume_login(
        &self,
        challenge_id: &str,
        session_id: SessionId,
    ) -> Option<PendingLoginChallenge> {
        match self.consume_at(
            challenge_id,
            session_id,
            None,
            ChallengeKind::Login,
            Instant::now(),
        ) {
            Some(PendingPasskeyChallenge::Login(pending)) => Some(*pending),
            _ => None,
        }
    }

    pub(crate) fn consume_step_up(
        &self,
        challenge_id: &str,
        session_id: SessionId,
        user_id: Uuid,
    ) -> Option<PendingStepUpChallenge> {
        match self.consume_at(
            challenge_id,
            session_id,
            Some(user_id),
            ChallengeKind::StepUp,
            Instant::now(),
        ) {
            Some(PendingPasskeyChallenge::StepUp(pending)) => Some(*pending),
            _ => None,
        }
    }

    /// Removes and returns the stored challenge only when the ID, initiating
    /// `TransportSession`, expected user (if any), and challenge kind all match
    /// and the entry has not expired. A session/user/kind mismatch leaves the
    /// challenge in place for its legitimate owner.
    fn consume_at(
        &self,
        challenge_id: &str,
        session_id: SessionId,
        expected_user: Option<Uuid>,
        expected_kind: ChallengeKind,
        now: Instant,
    ) -> Option<PendingPasskeyChallenge> {
        let mut inner = self.inner.lock().ok()?;
        inner.entries.retain(|_, entry| entry.expires_at > now);

        let matches = inner.entries.get(challenge_id).is_some_and(|entry| {
            entry.session_id == session_id
                && entry.payload.kind() == expected_kind
                && expected_user.is_none_or(|uid| entry.payload.user_id() == uid)
        });
        if !matches {
            return None;
        }
        inner
            .entries
            .remove(challenge_id)
            .map(|entry| entry.payload)
    }

    #[cfg(test)]
    fn len_at(&self, now: Instant) -> usize {
        let mut inner = self.inner.lock().unwrap();
        inner.entries.retain(|_, entry| entry.expires_at > now);
        inner.entries.len()
    }
}

/// Verified single-use step-up grant held in enclave memory after a successful
/// password + passkey assertion ceremony. Bound to the initiating
/// `TransportSession`, `user_id`, `action`, `passkey_id`, and `users.password_enc`
/// CAS snapshot.
pub(crate) struct StepUpGrant {
    pub(crate) user_id: Uuid,
    pub(crate) project_id: i32,
    pub(crate) action: StepUpAction,
    pub(crate) passkey_id: Uuid,
    pub(crate) verified_password_verifier: Zeroizing<String>,
    pub(crate) expected_password_enc: Vec<u8>,
}

impl fmt::Debug for StepUpGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StepUpGrant")
            .field("user_id", &self.user_id)
            .field("project_id", &self.project_id)
            .field("action", &self.action)
            .field("passkey_id", &self.passkey_id)
            .field("verified_password_verifier", &"[redacted]")
            .field("expected_password_enc", &"[redacted]")
            .finish()
    }
}

struct StoredStepUpGrant {
    session_id: SessionId,
    expires_at: Instant,
    grant: StepUpGrant,
}

#[derive(Default)]
struct StepUpGrantStoreInner {
    entries: HashMap<String, StoredStepUpGrant>,
}

/// Bounded enclave-memory store for single-use, action-scoped `step_up_token`
/// grants issued by `/protected/passkeys/step-up/finish`.
///
/// Enforces:
/// - 2-minute monotonic (`Instant`) TTL;
/// - per-`TransportSession` cap of 1 (issuing a new grant replaces any prior
///   unconsumed grant on the same session);
/// - per-`user_id` cap of 8;
/// - global cap of 4,096.
#[derive(Clone)]
pub(crate) struct StepUpGrantStore {
    inner: Arc<Mutex<StepUpGrantStoreInner>>,
    ttl: Duration,
    max_per_user: usize,
    max_total: usize,
}

impl fmt::Debug for StepUpGrantStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let active_count = self.inner.lock().map(|inner| inner.entries.len()).ok();
        f.debug_struct("StepUpGrantStore")
            .field("active_count", &active_count)
            .field("ttl", &self.ttl)
            .field("max_per_user", &self.max_per_user)
            .field("max_total", &self.max_total)
            .finish()
    }
}

impl Default for StepUpGrantStore {
    fn default() -> Self {
        Self::new()
    }
}

impl StepUpGrantStore {
    pub(crate) fn new() -> Self {
        Self::with_limits(
            STEP_UP_GRANT_TTL,
            MAX_STEP_UP_GRANTS_PER_USER,
            MAX_STEP_UP_GRANTS_GLOBAL,
        )
    }

    pub(crate) fn with_limits(ttl: Duration, max_per_user: usize, max_total: usize) -> Self {
        assert!(
            max_per_user > 0,
            "per-user step-up grant cap must be positive"
        );
        assert!(max_total > 0, "global step-up grant cap must be positive");
        Self {
            inner: Arc::new(Mutex::new(StepUpGrantStoreInner::default())),
            ttl,
            max_per_user,
            max_total,
        }
    }

    pub(crate) fn ttl_secs(&self) -> u64 {
        self.ttl.as_secs()
    }

    pub(crate) fn insert(
        &self,
        session_id: SessionId,
        grant: StepUpGrant,
    ) -> Result<String, StepUpGrantError> {
        self.insert_at(session_id, grant, Instant::now())
    }

    fn insert_at(
        &self,
        session_id: SessionId,
        grant: StepUpGrant,
        now: Instant,
    ) -> Result<String, StepUpGrantError> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StepUpGrantError::LockPoisoned)?;

        inner.entries.retain(|_, entry| entry.expires_at > now);

        // Per-session cap of 1: replacing any prior unconsumed grant for this
        // TransportSession keeps a retry on the same session from exhausting
        // the user's slot budget.
        inner
            .entries
            .retain(|_, entry| entry.session_id != session_id);

        let user_id = grant.user_id;
        let user_count = inner
            .entries
            .values()
            .filter(|entry| entry.grant.user_id == user_id)
            .count();
        if user_count >= self.max_per_user {
            return Err(StepUpGrantError::UserCapacityReached);
        }

        if inner.entries.len() >= self.max_total {
            return Err(StepUpGrantError::GlobalCapacityReached);
        }

        let token = URL_SAFE_NO_PAD.encode(generate_random::<STEP_UP_TOKEN_BYTES>());
        let expires_at = now
            .checked_add(self.ttl)
            .expect("step-up grant TTL must fit in Instant");
        inner.entries.insert(
            token.clone(),
            StoredStepUpGrant {
                session_id,
                expires_at,
                grant,
            },
        );
        Ok(token)
    }

    pub(crate) fn consume(
        &self,
        token: &str,
        session_id: SessionId,
        user_id: Uuid,
        expected_action: StepUpAction,
    ) -> Option<StepUpGrant> {
        self.consume_at(token, session_id, user_id, expected_action, Instant::now())
    }

    /// Removes and returns the stored grant only when the token, initiating
    /// `TransportSession`, `user_id`, and `StepUpAction` all match and the
    /// entry has not expired. A mismatch leaves the grant in place for its
    /// legitimate owner.
    fn consume_at(
        &self,
        token: &str,
        session_id: SessionId,
        user_id: Uuid,
        expected_action: StepUpAction,
        now: Instant,
    ) -> Option<StepUpGrant> {
        let mut inner = self.inner.lock().ok()?;
        inner.entries.retain(|_, entry| entry.expires_at > now);

        let matches = inner.entries.get(token).is_some_and(|entry| {
            entry.session_id == session_id
                && entry.grant.user_id == user_id
                && entry.grant.action == expected_action
        });
        if !matches {
            return None;
        }
        inner.entries.remove(token).map(|entry| entry.grant)
    }

    #[cfg(test)]
    fn len_at(&self, now: Instant) -> usize {
        let mut inner = self.inner.lock().unwrap();
        inner.entries.retain(|_, entry| entry.expires_at > now);
        inner.entries.len()
    }
}

#[cfg(test)]
pub(crate) mod test_authenticator {
    use super::*;
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{
        EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P384_SHA384_ASN1_SIGNING,
    };
    use serde_cbor::Value as CborValue;
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;

    const FLAG_UP: u8 = 0x01;
    const FLAG_UV: u8 = 0x04;
    const FLAG_BE: u8 = 0x08;
    const FLAG_BS: u8 = 0x10;
    const FLAG_AT: u8 = 0x40;

    #[derive(Clone, Copy, Debug)]
    pub(crate) enum SoftwareCurve {
        P256,
        P384,
    }

    /// Real software WebAuthn authenticator backed by `aws-lc-rs` ECDSA keys
    /// (P-256 / P-384) and CBOR attestation encoding. Produces standard
    /// browser JSON payloads verified through `webauthn-rs-core`.
    pub(crate) struct SoftwareAuthenticator {
        curve: SoftwareCurve,
        key_pair: EcdsaKeyPair,
        pub(crate) credential_id: Vec<u8>,
        pub(crate) rp_id: String,
        pub(crate) origin: String,
        pub(crate) user_present: bool,
        pub(crate) user_verified: bool,
        pub(crate) backup_eligible: bool,
        pub(crate) backup_state: bool,
        pub(crate) sign_count: u32,
        pub(crate) transports: Vec<&'static str>,
    }

    impl SoftwareAuthenticator {
        pub(crate) fn new(curve: SoftwareCurve, rp_id: &str, origin: &str) -> Self {
            let rng = SystemRandom::new();
            let alg = match curve {
                SoftwareCurve::P256 => &ECDSA_P256_SHA256_ASN1_SIGNING,
                SoftwareCurve::P384 => &ECDSA_P384_SHA384_ASN1_SIGNING,
            };
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(alg, &rng)
                .expect("software authenticator keypair should generate");
            let key_pair = EcdsaKeyPair::from_pkcs8(alg, pkcs8.as_ref())
                .expect("software authenticator pkcs8 should parse");
            Self {
                curve,
                key_pair,
                credential_id: generate_random::<32>().to_vec(),
                rp_id: rp_id.to_owned(),
                origin: origin.to_owned(),
                user_present: true,
                user_verified: true,
                backup_eligible: true,
                backup_state: false,
                sign_count: 0,
                transports: vec!["internal"],
            }
        }

        pub(crate) fn expected_cose_key(&self) -> COSEKey {
            let uncompressed = self.key_pair.public_key().as_ref();
            let (coord_len, alg, curve) = match self.curve {
                SoftwareCurve::P256 => (32, COSEAlgorithm::ES256, ECDSACurve::SECP256R1),
                SoftwareCurve::P384 => (48, COSEAlgorithm::ES384, ECDSACurve::SECP384R1),
            };
            assert_eq!(uncompressed[0], 0x04, "expected uncompressed SEC1 EC point");
            assert_eq!(uncompressed.len(), 1 + 2 * coord_len);
            let x = uncompressed[1..1 + coord_len].to_vec();
            let y = uncompressed[1 + coord_len..].to_vec();
            COSEKey {
                type_: alg,
                key: COSEKeyType::EC_EC2(COSEEC2Key { curve, x, y }),
            }
        }

        fn cose_public_key_cbor(&self) -> Vec<u8> {
            let COSEKey {
                type_: alg,
                key: COSEKeyType::EC_EC2(ec),
            } = self.expected_cose_key()
            else {
                unreachable!("software authenticator only generates EC2 keys");
            };
            let mut map = BTreeMap::new();
            map.insert(CborValue::Integer(1), CborValue::Integer(2)); // kty: EC2
            map.insert(CborValue::Integer(3), CborValue::Integer(alg as i128));
            map.insert(CborValue::Integer(-1), CborValue::Integer(ec.curve as i128));
            map.insert(CborValue::Integer(-2), CborValue::Bytes(ec.x));
            map.insert(CborValue::Integer(-3), CborValue::Bytes(ec.y));
            serde_cbor::to_vec(&CborValue::Map(map)).expect("COSE key CBOR should encode")
        }

        fn flags(&self, include_attested_data: bool) -> u8 {
            let mut flags = 0u8;
            if self.user_present {
                flags |= FLAG_UP;
            }
            if self.user_verified {
                flags |= FLAG_UV;
            }
            if self.backup_eligible {
                flags |= FLAG_BE;
            }
            if self.backup_state {
                flags |= FLAG_BS;
            }
            if include_attested_data {
                flags |= FLAG_AT;
            }
            flags
        }

        pub(crate) fn registration_response_json(&self, challenge_b64: &str) -> serde_json::Value {
            let client_data_json = serde_json::json!({
                "type": "webauthn.create",
                "challenge": challenge_b64,
                "origin": self.origin,
                "crossOrigin": false,
            })
            .to_string();

            let rp_id_hash = Sha256::digest(self.rp_id.as_bytes());
            let cose_key_bytes = self.cose_public_key_cbor();
            let cred_id_len = u16::try_from(self.credential_id.len()).unwrap();

            let mut auth_data = Vec::new();
            auth_data.extend_from_slice(&rp_id_hash);
            auth_data.push(self.flags(true));
            auth_data.extend_from_slice(&self.sign_count.to_be_bytes());
            auth_data.extend_from_slice(&[0u8; 16]); // AAGUID
            auth_data.extend_from_slice(&cred_id_len.to_be_bytes());
            auth_data.extend_from_slice(&self.credential_id);
            auth_data.extend_from_slice(&cose_key_bytes);

            let mut attestation_map = BTreeMap::new();
            attestation_map.insert(
                CborValue::Text("fmt".to_owned()),
                CborValue::Text("none".to_owned()),
            );
            attestation_map.insert(
                CborValue::Text("attStmt".to_owned()),
                CborValue::Map(BTreeMap::new()),
            );
            attestation_map.insert(
                CborValue::Text("authData".to_owned()),
                CborValue::Bytes(auth_data),
            );
            let attestation_object = serde_cbor::to_vec(&CborValue::Map(attestation_map))
                .expect("attestationObject CBOR should encode");

            let cred_id_b64 = URL_SAFE_NO_PAD.encode(&self.credential_id);
            serde_json::json!({
                "id": cred_id_b64,
                "rawId": cred_id_b64,
                "type": "public-key",
                "response": {
                    "attestationObject": URL_SAFE_NO_PAD.encode(&attestation_object),
                    "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data_json.as_bytes()),
                    "transports": self.transports,
                },
                "extensions": {},
            })
        }

        pub(crate) fn registration_response(
            &self,
            options: &PublicKeyCredentialCreationOptions,
        ) -> RegisterPublicKeyCredential {
            let challenge_b64 = URL_SAFE_NO_PAD.encode(options.challenge.as_slice());
            serde_json::from_value(self.registration_response_json(&challenge_b64))
                .expect("registration response JSON should deserialize")
        }

        pub(crate) fn assertion_response_json(
            &self,
            challenge_b64: &str,
            user_handle: Option<&[u8]>,
        ) -> serde_json::Value {
            let client_data_json = serde_json::json!({
                "type": "webauthn.get",
                "challenge": challenge_b64,
                "origin": self.origin,
                "crossOrigin": false,
            })
            .to_string();

            let rp_id_hash = Sha256::digest(self.rp_id.as_bytes());
            let mut auth_data = Vec::with_capacity(37);
            auth_data.extend_from_slice(&rp_id_hash);
            auth_data.push(self.flags(false));
            auth_data.extend_from_slice(&self.sign_count.to_be_bytes());

            let client_data_hash = Sha256::digest(client_data_json.as_bytes());
            let mut signed_payload = Vec::with_capacity(auth_data.len() + client_data_hash.len());
            signed_payload.extend_from_slice(&auth_data);
            signed_payload.extend_from_slice(&client_data_hash);

            let rng = SystemRandom::new();
            let signature = self
                .key_pair
                .sign(&rng, &signed_payload)
                .expect("software authenticator should sign assertion");

            let cred_id_b64 = URL_SAFE_NO_PAD.encode(&self.credential_id);
            let mut response = serde_json::json!({
                "authenticatorData": URL_SAFE_NO_PAD.encode(&auth_data),
                "clientDataJSON": URL_SAFE_NO_PAD.encode(client_data_json.as_bytes()),
                "signature": URL_SAFE_NO_PAD.encode(signature.as_ref()),
            });
            if let Some(handle) = user_handle {
                response["userHandle"] = serde_json::Value::String(URL_SAFE_NO_PAD.encode(handle));
            }
            serde_json::json!({
                "id": cred_id_b64,
                "rawId": cred_id_b64,
                "type": "public-key",
                "response": response,
                "extensions": {},
            })
        }

        pub(crate) fn assertion_response(
            &self,
            options: &PublicKeyCredentialRequestOptions,
            user_handle: Option<&[u8]>,
        ) -> PublicKeyCredential {
            let challenge_b64 = URL_SAFE_NO_PAD.encode(options.challenge.as_slice());
            serde_json::from_value(self.assertion_response_json(&challenge_b64, user_handle))
                .expect("assertion response JSON should deserialize")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_authenticator::{SoftwareAuthenticator, SoftwareCurve};
    use super::*;

    fn origin_strings(origins: &[Url]) -> Vec<String> {
        origins.iter().map(|url| url.to_string()).collect()
    }

    #[test]
    fn prod_hardcodes_maple_ai_relying_party_and_ignores_env_origins() {
        let config =
            WebAuthnConfig::from_app_mode(&AppMode::Prod, Some("http://evil.example")).unwrap();
        assert_eq!(config.rp_id(), "maple.ai");
        assert_eq!(config.rp_name(), "Maple");
        assert_eq!(
            origin_strings(config.allowed_origins()),
            vec!["https://app.maple.ai/", "https://auth.maple.ai/"]
        );
    }

    #[test]
    fn dev_hardcodes_maple_ai_relying_party_and_ignores_env_origins() {
        let config =
            WebAuthnConfig::from_app_mode(&AppMode::Dev, Some("http://evil.example")).unwrap();
        assert_eq!(config.rp_id(), "maple.ai");
        assert_eq!(config.rp_name(), "Maple (Dev)");
        assert_eq!(
            origin_strings(config.allowed_origins()),
            vec!["https://app-dev.maple.ai/", "https://auth-dev.maple.ai/"]
        );
    }

    #[test]
    fn local_defaults_to_vite_dev_origins() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        assert_eq!(config.rp_id(), "localhost");
        assert_eq!(config.rp_name(), "Maple (Local)");
        assert_eq!(
            origin_strings(config.allowed_origins()),
            vec!["http://localhost:5173/", "http://localhost:5174/"]
        );
    }

    #[test]
    fn local_accepts_env_configured_localhost_ports() {
        let config = WebAuthnConfig::from_app_mode(
            &AppMode::Local,
            Some("http://localhost:5173, http://localhost:9173,http://localhost"),
        )
        .unwrap();
        assert_eq!(
            origin_strings(config.allowed_origins()),
            vec![
                "http://localhost:5173/",
                "http://localhost:9173/",
                "http://localhost/"
            ]
        );
    }

    #[test]
    fn local_rejects_non_localhost_or_non_http_origins() {
        for bad in [
            "https://localhost:5173",
            "http://127.0.0.1:5173",
            "http://example.com",
            "http://sub.localhost:5173",
            "http://localhost:5173/console",
            "http://localhost:5173?x=1",
            "http://localhost:5173#frag",
            "http://user:pass@localhost:5173",
            "ftp://localhost",
            "http://localhost:99999",
            "http://localhost:5173,http://evil.example",
            "http://localhost:5173,,http://localhost:5174",
            "",
        ] {
            assert!(
                WebAuthnConfig::from_app_mode(&AppMode::Local, Some(bad)).is_err(),
                "expected Local to reject WEBAUTHN_ALLOWED_ORIGINS entry {bad:?}"
            );
        }
    }

    #[test]
    fn preview_and_custom_fail_closed() {
        assert!(matches!(
            WebAuthnConfig::from_app_mode(&AppMode::Preview, None),
            Err(PasskeyError::UnsupportedAppMode { .. })
        ));
        assert!(matches!(
            WebAuthnConfig::from_app_mode(&AppMode::Custom("staging".to_owned()), None),
            Err(PasskeyError::UnsupportedAppMode { .. })
        ));
    }

    fn cose_ec2_key(algorithm: COSEAlgorithm, curve: ECDSACurve, coordinate: u8) -> COSEKey {
        let size = match curve {
            ECDSACurve::SECP256R1 => 32,
            ECDSACurve::SECP384R1 => 48,
            ECDSACurve::SECP521R1 => 66,
        };
        COSEKey {
            type_: algorithm,
            key: COSEKeyType::EC_EC2(webauthn_rs_core::proto::COSEEC2Key {
                curve,
                x: vec![coordinate; size],
                y: vec![coordinate.wrapping_add(1); size],
            }),
        }
    }

    fn cose_rsa_key(algorithm: COSEAlgorithm) -> COSEKey {
        COSEKey {
            type_: algorithm,
            key: COSEKeyType::RSA(webauthn_rs_core::proto::COSERSAKey {
                n: vec![0xAB; 256],
                e: [0x01, 0x00, 0x01],
            }),
        }
    }

    #[test]
    fn canonical_public_key_accepts_the_advertised_algorithms() {
        let es384 = canonical_public_key_bytes(&cose_ec2_key(
            COSEAlgorithm::ES384,
            ECDSACurve::SECP384R1,
            0x11,
        ))
        .unwrap();
        let es256 = canonical_public_key_bytes(&cose_ec2_key(
            COSEAlgorithm::ES256,
            ECDSACurve::SECP256R1,
            0x22,
        ))
        .unwrap();
        let rs256 = canonical_public_key_bytes(&cose_rsa_key(COSEAlgorithm::RS256)).unwrap();

        // Each encoding is non-empty and keyed by its algorithm tag, so the
        // three advertised algorithms never collide.
        assert!(!es384.is_empty() && !es256.is_empty() && !rs256.is_empty());
        assert_ne!(es256, es384);
        assert_ne!(rs256, es384);
        assert_ne!(rs256, es256);
    }

    #[test]
    fn canonical_public_key_is_deterministic_and_keyed_by_coordinates() {
        let base = canonical_public_key_bytes(&cose_ec2_key(
            COSEAlgorithm::ES256,
            ECDSACurve::SECP256R1,
            0x22,
        ))
        .unwrap();
        let same = canonical_public_key_bytes(&cose_ec2_key(
            COSEAlgorithm::ES256,
            ECDSACurve::SECP256R1,
            0x22,
        ))
        .unwrap();
        let changed_x = canonical_public_key_bytes(&cose_ec2_key(
            COSEAlgorithm::ES256,
            ECDSACurve::SECP256R1,
            0x33,
        ))
        .unwrap();

        assert_eq!(base, same);
        assert_ne!(base, changed_x);
    }

    #[test]
    fn canonical_public_key_rejects_unsupported_algorithms_and_curve_mismatches() {
        let eddsa = COSEKey {
            type_: COSEAlgorithm::EDDSA,
            key: COSEKeyType::EC_OKP(webauthn_rs_core::proto::COSEOKPKey {
                curve: webauthn_rs_core::proto::EDDSACurve::ED25519,
                x: vec![0x44; 32],
            }),
        };
        assert!(matches!(
            canonical_public_key_bytes(&eddsa),
            Err(PasskeyError::UnsupportedPublicKeyAlgorithm)
        ));

        assert!(matches!(
            canonical_public_key_bytes(&cose_rsa_key(COSEAlgorithm::PS256)),
            Err(PasskeyError::UnsupportedPublicKeyAlgorithm)
        ));

        assert!(matches!(
            canonical_public_key_bytes(&cose_ec2_key(
                COSEAlgorithm::ES521,
                ECDSACurve::SECP521R1,
                0x55
            )),
            Err(PasskeyError::UnsupportedPublicKeyAlgorithm)
        ));

        // Curve must agree with the algorithm: a P-384 key labeled ES256
        // never verified and must not canonicalize.
        assert!(matches!(
            canonical_public_key_bytes(&cose_ec2_key(
                COSEAlgorithm::ES256,
                ECDSACurve::SECP384R1,
                0x66
            )),
            Err(PasskeyError::UnsupportedPublicKeyAlgorithm)
        ));
        assert!(matches!(
            canonical_public_key_bytes(&cose_ec2_key(
                COSEAlgorithm::ES384,
                ECDSACurve::SECP256R1,
                0x77
            )),
            Err(PasskeyError::UnsupportedPublicKeyAlgorithm)
        ));
    }

    #[test]
    fn sign_count_allows_zero_start_and_strict_advances_only() {
        assert!(sign_count_is_monotonic(0, 0));
        assert!(sign_count_is_monotonic(0, 1));
        assert!(sign_count_is_monotonic(5, 6));
        assert!(sign_count_is_monotonic(5, u32::MAX));
    }

    #[test]
    fn sign_count_rejects_resets_and_non_advancing_values() {
        assert!(!sign_count_is_monotonic(5, 0));
        assert!(!sign_count_is_monotonic(5, 5));
        assert!(!sign_count_is_monotonic(5, 4));
        assert!(!sign_count_is_monotonic(1, 0));
    }

    #[test]
    fn backup_eligible_must_never_change() {
        assert!(backup_eligible_is_unchanged(true, true));
        assert!(backup_eligible_is_unchanged(false, false));
        assert!(!backup_eligible_is_unchanged(true, false));
        assert!(!backup_eligible_is_unchanged(false, true));
    }

    #[test]
    fn canonical_public_key_round_trips_for_all_advertised_algorithms() {
        for key in [
            cose_ec2_key(COSEAlgorithm::ES384, ECDSACurve::SECP384R1, 0x11),
            cose_ec2_key(COSEAlgorithm::ES256, ECDSACurve::SECP256R1, 0x22),
            cose_rsa_key(COSEAlgorithm::RS256),
        ] {
            let encoded = canonical_public_key_bytes(&key).unwrap();
            let decoded = cose_key_from_canonical_public_key(&encoded).unwrap();
            assert_eq!(decoded, key);
        }
    }

    #[test]
    fn canonical_public_key_decoder_rejects_malformed_or_trailing_bytes() {
        let valid = canonical_public_key_bytes(&cose_ec2_key(
            COSEAlgorithm::ES256,
            ECDSACurve::SECP256R1,
            0x22,
        ))
        .unwrap();

        let mut with_trailing = valid.clone();
        with_trailing.push(0x00);
        assert!(matches!(
            cose_key_from_canonical_public_key(&with_trailing),
            Err(PasskeyError::InvalidCanonicalPublicKey)
        ));

        let truncated = &valid[..valid.len() - 1];
        assert!(matches!(
            cose_key_from_canonical_public_key(truncated),
            Err(PasskeyError::InvalidCanonicalPublicKey)
        ));

        let mut wrong_domain = CanonicalBytes::new("os.other-domain.v1");
        wrong_domain
            .append_str("es256")
            .append_bytes(&[1u8; 32])
            .append_bytes(&[2u8; 32]);
        assert!(matches!(
            cose_key_from_canonical_public_key(&wrong_domain.into_bytes()),
            Err(PasskeyError::InvalidCanonicalPublicKey)
        ));
    }

    #[test]
    fn software_authenticator_round_trips_es256_and_es384_through_webauthn_core() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let user_id = Uuid::new_v4();

        for (curve, expected_alg) in [
            (SoftwareCurve::P256, "es256"),
            (SoftwareCurve::P384, "es384"),
        ] {
            let (creation_opts, reg_state) = config
                .start_registration(user_id, "alice@example.com", "Alice", Vec::new())
                .unwrap();

            // Advertised order matches D-008: [ES384, ES256, RS256].
            let advertised: Vec<i64> = creation_opts
                .pub_key_cred_params
                .iter()
                .map(|param| param.alg)
                .collect();
            assert_eq!(advertised, vec![-35, -7, -257]);
            assert_eq!(creation_opts.user.id, user_id.as_bytes());
            assert!(matches!(
                creation_opts.attestation,
                Some(AttestationConveyancePreference::None)
            ));
            assert_eq!(
                creation_opts
                    .authenticator_selection
                    .as_ref()
                    .unwrap()
                    .user_verification,
                UserVerificationPolicy::Preferred
            );

            let mut authenticator =
                SoftwareAuthenticator::new(curve, config.rp_id(), "http://localhost:5173");
            let reg_response = authenticator.registration_response(&creation_opts);
            let credential = config
                .finish_registration(&reg_response, &reg_state)
                .unwrap();

            let expected_canonical =
                canonical_public_key_bytes(&authenticator.expected_cose_key()).unwrap();
            let verified_canonical = canonical_public_key_bytes(&credential.cred).unwrap();
            assert_eq!(verified_canonical, expected_canonical);
            assert_eq!(
                cose_algorithm_name(credential.cred.type_).unwrap(),
                expected_alg
            );

            // Reconstruct the Credential from stored DB columns and verify login.
            let stored = UserPasskey {
                id: Uuid::new_v4(),
                project_id: 1,
                user_id,
                rp_id: config.rp_id().to_owned(),
                credential_id: credential.cred_id.clone(),
                cose_alg: expected_alg.to_owned(),
                public_key_data: verified_canonical,
                sign_count: i64::from(credential.counter),
                transports: transports_for_storage(credential.transports.as_deref()),
                backup_eligible: credential.backup_eligible,
                backup_state: credential.backup_state,
                label: "Test key".to_owned(),
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
                last_used_at: None,
            };
            let reconstructed = credential_from_stored_passkey(&stored, config.rp_id()).unwrap();
            let (auth_opts, auth_state) = config.start_authentication(vec![reconstructed]).unwrap();

            // D-007: even when registered with UV=1, an assertion with UP=1 and
            // UV=0 still verifies under UV=preferred.
            authenticator.user_verified = false;
            authenticator.sign_count = 1;
            let assertion = authenticator.assertion_response(&auth_opts, Some(user_id.as_bytes()));
            let auth_result = config
                .finish_authentication(&assertion, &auth_state)
                .unwrap();
            assert_eq!(auth_result.cred_id(), &credential.cred_id);
            assert_eq!(auth_result.counter(), 1);
            assert!(!auth_result.user_verified());
        }
    }

    #[test]
    fn real_yubikey_vector_public_key_canonicalizes_and_round_trips() {
        // Real YubiKey 5 WebAuthn registration fixture from webauthn-rs-core's
        // test suite (challenge = 32 zero bytes, origin = http://127.0.0.1:8080).
        let core = WebauthnCore::new_unsafe_experts_only(
            "http://127.0.0.1:8080/auth",
            "127.0.0.1",
            vec![Url::parse("http://127.0.0.1:8080").unwrap()],
            AUTHENTICATOR_TIMEOUT,
            None,
            None,
        );
        let reg_state: RegistrationState = serde_json::from_value(serde_json::json!({
            "policy": "preferred",
            "exclude_credentials": [],
            "challenge": URL_SAFE_NO_PAD.encode([0u8; 32]),
            "credential_algorithms": ["ES256"],
            "require_resident_key": false,
            "authenticator_attachment": null,
            "extensions": {},
            "allow_synchronised_authenticators": true
        }))
        .unwrap();
        let response: RegisterPublicKeyCredential = serde_json::from_str(
            r#"{
                "id":"0xYE4bQ_HZM51-XYwp7WHJu8RfeA2Oz3_9HnNIZAKqRTz9gsUlF3QO7EqcJ0pgLSwDcq6cL1_aQpTtKLeGu6Ig",
                "rawId":"0xYE4bQ_HZM51-XYwp7WHJu8RfeA2Oz3_9HnNIZAKqRTz9gsUlF3QO7EqcJ0pgLSwDcq6cL1_aQpTtKLeGu6Ig",
                "response":{
                     "attestationObject":"o2NmbXRoZmlkby11MmZnYXR0U3RtdKJjc2lnWEcwRQIhALjRb43YFcbJ3V9WiYPpIrZkhgzAM6KTR8KIjwCXejBCAiAO5Lvp1VW4dYBhBDv7HZIrxZb1SwKKYOLfFRXykRxMqGN4NWOBWQLBMIICvTCCAaWgAwIBAgIEGKxGwDANBgkqhkiG9w0BAQsFADAuMSwwKgYDVQQDEyNZdWJpY28gVTJGIFJvb3QgQ0EgU2VyaWFsIDQ1NzIwMDYzMTAgFw0xNDA4MDEwMDAwMDBaGA8yMDUwMDkwNDAwMDAwMFowbjELMAkGA1UEBhMCU0UxEjAQBgNVBAoMCVl1YmljbyBBQjEiMCAGA1UECwwZQXV0aGVudGljYXRvciBBdHRlc3RhdGlvbjEnMCUGA1UEAwweWXViaWNvIFUyRiBFRSBTZXJpYWwgNDEzOTQzNDg4MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAEeeo7LHxJcBBiIwzSP-tg5SkxcdSD8QC-hZ1rD4OXAwG1Rs3Ubs_K4-PzD4Hp7WK9Jo1MHr03s7y-kqjCrutOOqNsMGowIgYJKwYBBAGCxAoCBBUxLjMuNi4xLjQuMS40MTQ4Mi4xLjcwEwYLKwYBBAGC5RwCAQEEBAMCBSAwIQYLKwYBBAGC5RwBAQQEEgQQy2lIHo_3QDmT7AonKaFUqDAMBgNVHRMBAf8EAjAAMA0GCSqGSIb3DQEBCwUAA4IBAQCXnQOX2GD4LuFdMRx5brr7Ivqn4ITZurTGG7tX8-a0wYpIN7hcPE7b5IND9Nal2bHO2orh_tSRKSFzBY5e4cvda9rAdVfGoOjTaCW6FZ5_ta2M2vgEhoz5Do8fiuoXwBa1XCp61JfIlPtx11PXm5pIS2w3bXI7mY0uHUMGvxAzta74zKXLslaLaSQibSKjWKt9h-SsXy4JGqcVefOlaQlJfXL1Tga6wcO0QTu6Xq-Uw7ZPNPnrpBrLauKDd202RlN4SP7ohL3d9bG6V5hUz_3OusNEBZUn5W3VmPj1ZnFavkMB3RkRMOa58MZAORJT4imAPzrvJ0vtv94_y71C6tZ5aGF1dGhEYXRhWMQSyhe0mvIolDbzA-AWYDCiHlJdJm4gkmdDOAGo_UBxoEEAAAAAAAAAAAAAAAAAAAAAAAAAAABA0xYE4bQ_HZM51-XYwp7WHJu8RfeA2Oz3_9HnNIZAKqRTz9gsUlF3QO7EqcJ0pgLSwDcq6cL1_aQpTtKLeGu6IqUBAgMmIAEhWCCe1KvqpcVWN416_QZc8vJynt3uo3_WeJ2R4uj6kJbaiiJYIDC5ssxxummKviGgLoP9ZLFb836A9XfRO7op18QY3i5m",
                     "clientDataJSON":"eyJjaGFsbGVuZ2UiOiJBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBQUFBIiwiY2xpZW50RXh0ZW5zaW9ucyI6e30sImhhc2hBbGdvcml0aG0iOiJTSEEtMjU2Iiwib3JpZ2luIjoiaHR0cDovLzEyNy4wLjAuMTo4MDgwIiwidHlwZSI6IndlYmF1dGhuLmNyZWF0ZSJ9"
                },
                "type":"public-key"
            }"#,
        )
        .unwrap();

        let credential = core
            .register_credential(&response, &reg_state, None)
            .unwrap();
        let canonical = canonical_public_key_bytes(&credential.cred).unwrap();
        let decoded = cose_key_from_canonical_public_key(&canonical).unwrap();
        assert_eq!(decoded, credential.cred);
        assert_eq!(cose_algorithm_name(credential.cred.type_).unwrap(), "es256");
    }

    #[test]
    fn webauthn_rejects_wrong_origin_up_zero_sign_count_downgrade_and_backup_eligible_change() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let user_id = Uuid::new_v4();

        // Wrong origin rejected on registration.
        let (creation_opts, reg_state) = config
            .start_registration(user_id, "alice@example.com", "Alice", Vec::new())
            .unwrap();
        let wrong_origin =
            SoftwareAuthenticator::new(SoftwareCurve::P256, config.rp_id(), "http://evil.example");
        assert!(config
            .finish_registration(
                &wrong_origin.registration_response(&creation_opts),
                &reg_state
            )
            .is_err());

        // UP=0 rejected on registration.
        let mut up_zero = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        up_zero.user_present = false;
        assert!(config
            .finish_registration(&up_zero.registration_response(&creation_opts), &reg_state)
            .is_err());

        // Valid registration with sign_count=2, backup_eligible=false.
        let mut authenticator = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        authenticator.backup_eligible = false;
        authenticator.sign_count = 2;
        let mut credential = config
            .finish_registration(
                &authenticator.registration_response(&creation_opts),
                &reg_state,
            )
            .unwrap();
        credential.user_verified = false;

        let (auth_opts, auth_state) = config
            .start_authentication(vec![credential.clone()])
            .unwrap();

        // Wrong origin rejected on authentication.
        authenticator.origin = "http://localhost:9999".to_owned();
        authenticator.sign_count = 3;
        assert!(config
            .finish_authentication(
                &authenticator.assertion_response(&auth_opts, None),
                &auth_state
            )
            .is_err());
        authenticator.origin = "http://localhost:5173".to_owned();

        // UP=0 rejected on authentication.
        authenticator.user_present = false;
        assert!(config
            .finish_authentication(
                &authenticator.assertion_response(&auth_opts, None),
                &auth_state
            )
            .is_err());
        authenticator.user_present = true;

        // Sign-count downgrade / stagnation rejected (2 -> 2 and 2 -> 1).
        authenticator.sign_count = 2;
        assert!(config
            .finish_authentication(
                &authenticator.assertion_response(&auth_opts, None),
                &auth_state
            )
            .is_err());
        authenticator.sign_count = 1;
        assert!(config
            .finish_authentication(
                &authenticator.assertion_response(&auth_opts, None),
                &auth_state
            )
            .is_err());
        authenticator.sign_count = 3;

        // backup_eligible flip (false -> true) rejected.
        authenticator.backup_eligible = true;
        assert!(config
            .finish_authentication(
                &authenticator.assertion_response(&auth_opts, None),
                &auth_state
            )
            .is_err());
        authenticator.backup_eligible = false;

        // Valid assertion succeeds.
        assert!(config
            .finish_authentication(
                &authenticator.assertion_response(&auth_opts, None),
                &auth_state
            )
            .is_ok());
    }

    fn dummy_registration_challenge(
        config: &WebAuthnConfig,
        user_id: Uuid,
        verifier: &str,
    ) -> PendingPasskeyChallenge {
        let (_, registration_state) = config
            .start_registration(user_id, "alice@example.com", "Alice", Vec::new())
            .unwrap();
        PendingPasskeyChallenge::Registration(Box::new(PendingRegistrationChallenge {
            user_id,
            project_id: 1,
            mode: RegistrationMode::First,
            label: "SecretLabel".to_owned(),
            verified_password_verifier: Zeroizing::new(verifier.to_owned()),
            expected_password_enc: b"encrypted-pw-secret".to_vec(),
            registration_state,
        }))
    }

    #[test]
    fn challenge_store_enforces_caps_replacement_ttl_and_single_use() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let ttl = Duration::from_secs(300);
        let store = PasskeyChallengeStore::with_limits(ttl, 2, 3);
        let now = Instant::now();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let s1 = SessionId::from_bytes([1u8; 16]);
        let s2 = SessionId::from_bytes([2u8; 16]);
        let s3 = SessionId::from_bytes([3u8; 16]);
        let s4 = SessionId::from_bytes([4u8; 16]);
        let s5 = SessionId::from_bytes([5u8; 16]);

        // Per-session cap of 1 replaces prior pending challenge on the same session.
        let first_id = store
            .insert_at(s1, dummy_registration_challenge(&config, alice, "v1"), now)
            .unwrap();
        let replaced_id = store
            .insert_at(s1, dummy_registration_challenge(&config, alice, "v2"), now)
            .unwrap();
        assert_ne!(first_id, replaced_id);
        assert_eq!(store.len_at(now), 1);
        assert!(store
            .consume_at(&first_id, s1, Some(alice), ChallengeKind::Registration, now)
            .is_none());

        // Per-user cap of 2 allows a 2nd session for Alice, then rejects a 3rd.
        let _s2_id = store
            .insert_at(s2, dummy_registration_challenge(&config, alice, "v3"), now)
            .unwrap();
        assert_eq!(
            store.insert_at(s3, dummy_registration_challenge(&config, alice, "v4"), now),
            Err(ChallengeStoreError::UserCapacityReached)
        );

        // Global cap of 3 accepts Bob on s4, then rejects a 4th global entry.
        let _bob_id = store
            .insert_at(s4, dummy_registration_challenge(&config, bob, "v5"), now)
            .unwrap();
        assert_eq!(
            store.insert_at(s5, dummy_registration_challenge(&config, bob, "v6"), now),
            Err(ChallengeStoreError::GlobalCapacityReached)
        );

        // Wrong session or wrong user does not consume the legitimate challenge.
        assert!(store
            .consume_at(
                &replaced_id,
                s2,
                Some(alice),
                ChallengeKind::Registration,
                now
            )
            .is_none());
        assert!(store
            .consume_at(
                &replaced_id,
                s1,
                Some(bob),
                ChallengeKind::Registration,
                now
            )
            .is_none());
        assert!(store
            .consume_at(&replaced_id, s1, Some(alice), ChallengeKind::Login, now)
            .is_none());

        // Legitimate owner consumes once; replay fails.
        assert!(store
            .consume_at(
                &replaced_id,
                s1,
                Some(alice),
                ChallengeKind::Registration,
                now + ttl - Duration::from_millis(1)
            )
            .is_some());
        assert!(store
            .consume_at(
                &replaced_id,
                s1,
                Some(alice),
                ChallengeKind::Registration,
                now
            )
            .is_none());

        // Expiration purges old entries and frees global capacity.
        let after_ttl = now + ttl;
        assert_eq!(store.len_at(after_ttl), 0);
        assert!(store
            .insert_at(
                s5,
                dummy_registration_challenge(&config, bob, "v7"),
                after_ttl
            )
            .is_ok());
    }

    #[test]
    fn challenge_store_debug_redacts_verifier_and_challenge_fields() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let store = PasskeyChallengeStore::new();
        let user_id = Uuid::new_v4();
        let secret_verifier = "$argon2id$super-secret-verifier-sentinel";
        let payload = dummy_registration_challenge(&config, user_id, secret_verifier);
        let payload_debug = format!("{payload:?}");
        assert!(!payload_debug.contains(secret_verifier));
        assert!(!payload_debug.contains("SecretLabel"));
        assert!(!payload_debug.contains("encrypted-pw-secret"));
        assert!(payload_debug.contains("[redacted]"));

        let challenge_id = store
            .insert(SessionId::from_bytes([9u8; 16]), payload)
            .unwrap();
        let store_debug = format!("{store:?}");
        assert!(!store_debug.contains(secret_verifier));
        assert!(!store_debug.contains(&challenge_id));
        assert!(!store_debug.contains("SecretLabel"));
        assert!(store_debug.contains("pending_count: Some(1)"));
    }

    #[test]
    fn step_up_action_serializes_with_expected_wire_names() {
        for (action, expected_json) in [
            (StepUpAction::RegisterPasskey, "\"register_passkey\""),
            (StepUpAction::DeletePasskey, "\"delete_passkey\""),
            (StepUpAction::ChangePassword, "\"change_password\""),
            (StepUpAction::RecoveryEnroll, "\"recovery_enroll\""),
            (StepUpAction::RecoveryRotate, "\"recovery_rotate\""),
            (StepUpAction::RecoveryDisable, "\"recovery_disable\""),
        ] {
            let encoded = serde_json::to_string(&action).unwrap();
            assert_eq!(encoded, expected_json);
            let decoded: StepUpAction = serde_json::from_str(&encoded).unwrap();
            assert_eq!(decoded, action);
        }

        assert!(serde_json::from_str::<StepUpAction>("\"unknown_action\"").is_err());
    }

    fn dummy_step_up_grant(
        user_id: Uuid,
        action: StepUpAction,
        passkey_id: Uuid,
        verifier: &str,
    ) -> StepUpGrant {
        StepUpGrant {
            user_id,
            project_id: 1,
            action,
            passkey_id,
            verified_password_verifier: Zeroizing::new(verifier.to_owned()),
            expected_password_enc: b"step-up-pw-enc-secret".to_vec(),
        }
    }

    #[test]
    fn step_up_grant_store_enforces_binding_single_use_ttl_and_caps() {
        let ttl = Duration::from_secs(120);
        let store = StepUpGrantStore::with_limits(ttl, 2, 3);
        let now = Instant::now();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let pk_alice = Uuid::new_v4();
        let pk_bob = Uuid::new_v4();
        let s1 = SessionId::from_bytes([11u8; 16]);
        let s2 = SessionId::from_bytes([12u8; 16]);
        let s3 = SessionId::from_bytes([13u8; 16]);
        let s4 = SessionId::from_bytes([14u8; 16]);
        let s5 = SessionId::from_bytes([15u8; 16]);

        // Per-session cap of 1 replaces prior grant on the same TransportSession.
        let first_token = store
            .insert_at(
                s1,
                dummy_step_up_grant(alice, StepUpAction::RegisterPasskey, pk_alice, "v1"),
                now,
            )
            .unwrap();
        let active_token = store
            .insert_at(
                s1,
                dummy_step_up_grant(alice, StepUpAction::DeletePasskey, pk_alice, "v2"),
                now,
            )
            .unwrap();
        assert_ne!(first_token, active_token);
        assert_eq!(store.len_at(now), 1);
        assert!(store
            .consume_at(&first_token, s1, alice, StepUpAction::RegisterPasskey, now)
            .is_none());

        // Per-user cap of 2 allows a 2nd session for Alice, then rejects a 3rd.
        let _alice_s2 = store
            .insert_at(
                s2,
                dummy_step_up_grant(alice, StepUpAction::ChangePassword, pk_alice, "v3"),
                now,
            )
            .unwrap();
        assert_eq!(
            store.insert_at(
                s3,
                dummy_step_up_grant(alice, StepUpAction::RecoveryEnroll, pk_alice, "v4"),
                now,
            ),
            Err(StepUpGrantError::UserCapacityReached)
        );

        // Global cap of 3 accepts Bob on s4, then rejects a 4th global grant.
        let _bob_s4 = store
            .insert_at(
                s4,
                dummy_step_up_grant(bob, StepUpAction::DeletePasskey, pk_bob, "v5"),
                now,
            )
            .unwrap();
        assert_eq!(
            store.insert_at(
                s5,
                dummy_step_up_grant(bob, StepUpAction::DeletePasskey, pk_bob, "v6"),
                now,
            ),
            Err(StepUpGrantError::GlobalCapacityReached)
        );

        // Wrong session, wrong user, or wrong action is rejected without
        // consuming the legitimate owner's grant.
        assert!(store
            .consume_at(&active_token, s2, alice, StepUpAction::DeletePasskey, now)
            .is_none());
        assert!(store
            .consume_at(&active_token, s1, bob, StepUpAction::DeletePasskey, now)
            .is_none());
        assert!(store
            .consume_at(&active_token, s1, alice, StepUpAction::RegisterPasskey, now)
            .is_none());

        // Legitimate owner consumes once just before TTL; replay fails.
        let consumed = store
            .consume_at(
                &active_token,
                s1,
                alice,
                StepUpAction::DeletePasskey,
                now + ttl - Duration::from_millis(1),
            )
            .expect("matching owner should consume grant");
        assert_eq!(consumed.user_id, alice);
        assert_eq!(consumed.passkey_id, pk_alice);
        assert_eq!(consumed.action, StepUpAction::DeletePasskey);
        assert_eq!(consumed.verified_password_verifier.as_str(), "v2");
        assert!(store
            .consume_at(&active_token, s1, alice, StepUpAction::DeletePasskey, now)
            .is_none());

        // Monotonic TTL expiry purges remaining entries and frees capacity.
        let after_ttl = now + ttl;
        assert_eq!(store.len_at(after_ttl), 0);
        assert!(store
            .insert_at(
                s5,
                dummy_step_up_grant(bob, StepUpAction::RecoveryRotate, pk_bob, "v7"),
                after_ttl,
            )
            .is_ok());
    }

    #[test]
    fn step_up_grant_and_challenge_debug_redacts_secrets() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let user_id = Uuid::new_v4();
        let passkey_id = Uuid::new_v4();
        let secret_verifier = "$argon2id$step-up-secret-verifier-sentinel";

        let authenticator = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        let (creation_opts, reg_state) = config
            .start_registration(user_id, "alice@example.com", "Alice", Vec::new())
            .unwrap();
        let cred = config
            .finish_registration(
                &authenticator.registration_response(&creation_opts),
                &reg_state,
            )
            .unwrap();
        let (_, auth_state) = config.start_authentication(vec![cred]).unwrap();

        let pending = PendingPasskeyChallenge::StepUp(Box::new(PendingStepUpChallenge {
            user_id,
            project_id: 1,
            action: StepUpAction::DeletePasskey,
            verified_password_verifier: Zeroizing::new(secret_verifier.to_owned()),
            expected_password_enc: b"pending-step-up-enc-secret".to_vec(),
            authentication_state: auth_state,
            verified_public_keys: HashMap::new(),
        }));
        let pending_debug = format!("{pending:?}");
        assert!(!pending_debug.contains(secret_verifier));
        assert!(!pending_debug.contains("pending-step-up-enc-secret"));
        assert!(pending_debug.contains("[redacted]"));

        let grant = dummy_step_up_grant(
            user_id,
            StepUpAction::ChangePassword,
            passkey_id,
            secret_verifier,
        );
        let grant_debug = format!("{grant:?}");
        assert!(!grant_debug.contains(secret_verifier));
        assert!(!grant_debug.contains("step-up-pw-enc-secret"));
        assert!(grant_debug.contains("[redacted]"));

        let store = StepUpGrantStore::new();
        let token = store
            .insert(SessionId::from_bytes([19u8; 16]), grant)
            .unwrap();
        let store_debug = format!("{store:?}");
        assert!(!store_debug.contains(secret_verifier));
        assert!(!store_debug.contains(&token));
        assert!(store_debug.contains("active_count: Some(1)"));
    }
}
