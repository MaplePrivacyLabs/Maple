//! WebAuthn/FIDO2 passkey policy, challenge store, and ceremony helpers.
//!
//! `WebAuthnConfig::from_app_mode` derives the Relying Party identity and
//! allowed origins from the compiled `AppMode` (Prod/Dev origins are hardcoded;
//! only Local reads `WEBAUTHN_ALLOWED_ORIGINS`) and constructs
//! the pinned `webauthn-rs-core` verifier. Verified public keys are
//! canonicalized from parsed `COSEKey` coordinates so the
//! composite `password_passkey` auth binding never depends on CBOR
//! re-serialization.

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use p256::elliptic_curve::sec1::{FromSec1Point, ModulusSize, ToSec1Point};
use p256::elliptic_curve::{
    AffinePoint, CurveArithmetic, FieldBytesSize, PublicKey as CurvePublicKey,
};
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
use crate::models::user_passkeys::{UserPasskey, KNOWN_PASSKEY_TRANSPORTS, MAX_PASSKEY_TRANSPORTS};
use crate::transport_v2::crypto::SessionId;
use crate::AppMode;

/// Domain tag for canonical passkey public key bytes. The algorithm name and
/// the parsed COSE coordinates are committed to the composite
/// `password_passkey` auth binding and stored in `user_passkeys.public_key_data`.
pub const PASSKEY_PUBLIC_KEY_DOMAIN: &str = "os.passkey-public-key.v1";

/// Largest byte length [`canonical_public_key_bytes`] can produce: the
/// 24-byte domain tag, a 5-byte algorithm name, a 4096-bit (512-byte) RSA
/// modulus, and a 3-byte exponent, each prefixed by the 5-byte
/// `CanonicalBytes` field header. EC2 encodings are far smaller. This bounds
/// the `user_passkeys.public_key_data` column and its reads.
pub const MAX_CANONICAL_PUBLIC_KEY_BYTES: usize = 24 + 5 + 512 + 3 + 4 * 5;

/// Advertised WebAuthn ceremony timeout and matching enclave challenge TTL.
const AUTHENTICATOR_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const CHALLENGE_TTL: Duration = AUTHENTICATOR_TIMEOUT;
const CHALLENGE_ID_BYTES: usize = 32;
/// Challenge caps, applied separately to each [`ChallengePool`].
const MAX_CHALLENGES_PER_USER: usize = 8;
const MAX_CHALLENGES_GLOBAL: usize = 4_096;

/// Short-lived monotonic TTL for single-use action-scoped step-up tokens.
pub(crate) const STEP_UP_GRANT_TTL: Duration = Duration::from_secs(2 * 60);
const STEP_UP_TOKEN_BYTES: usize = 32;
const MAX_STEP_UP_GRANTS_PER_USER: usize = 8;
const MAX_STEP_UP_GRANTS_GLOBAL: usize = 4_096;

/// Advertised `pubKeyCredParams` order: prefer ES384, preserve
/// mandatory ES256 for Apple Secure Enclave, keep RS256 for legacy TPMs, and
/// omit EdDSA in v1.
pub const ADVERTISED_COSE_ALGORITHMS: [COSEAlgorithm; 3] = [
    COSEAlgorithm::ES384,
    COSEAlgorithm::ES256,
    COSEAlgorithm::RS256,
];

/// WebAuthn credential IDs are opaque authenticator-chosen byte strings,
/// bounded to 1..=1023 bytes (the WebAuthn level 3 maximum) so a single
/// enrolled key can never pin unbounded storage. The pinned
/// `webauthn-rs-core` attestation parser accepts IDs up to 4096 bytes and
/// does not reject an empty one, so the bound is enforced on every verified
/// credential before it can reach storage.
pub const MAX_CREDENTIAL_ID_BYTES: usize = 1023;

/// RSA moduli accepted for RS256 credentials, in bits.
const RSA_MODULUS_MIN_BITS: usize = 2048;
const RSA_MODULUS_MAX_BITS: usize = 4096;

/// Coordinate width in bytes for the two advertised EC2 curves.
const P256_COORDINATE_BYTES: usize = 32;
const P384_COORDINATE_BYTES: usize = 48;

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
    #[error("passkey public key failed cryptographic validation")]
    InvalidPublicKey,
    #[error("passkey credential id must be between 1 and 1023 bytes")]
    InvalidCredentialId,
    #[error("WebAuthn client data must come from a top-level context")]
    NonTopLevelClientData,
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
    /// `allowed_origins_env` is the raw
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
        // The allowlist above is exact on purpose.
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
        require_top_level_client_data(&response.response.client_data_json)?;
        let credential = self
            .core
            .register_credential(response, state, None)
            .map_err(PasskeyError::from)?;
        validate_credential_id_bounds(&credential.cred_id)?;
        Ok(credential)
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
        require_top_level_client_data(&response.response.client_data_json)?;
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
/// `http://localhost` or `http://localhost:<port>` with no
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
/// `user_passkeys.public_key_data` column. Encodes the algorithm name plus
/// normalized, cryptographically validated key parameters — never
/// re-serialized CBOR — so the binding cannot drift across
/// `webauthn-rs-core` versions and every accepted credential reloads.
///
/// EC2 coordinates are normalized to exact unsigned big-endian field width
/// (32 bytes for P-256, 48 for P-384): excess leading zero bytes are stripped,
/// short coordinates are left-padded, and values wider than the field are
/// rejected. The normalized point must be on its curve. RSA moduli are
/// reduced to minimal unsigned big-endian within a 2048..=4096-bit range,
/// the exponent must be odd and at least 3, and both are validated with
/// `rsa::RsaPublicKey::new`. Rejects every algorithm outside the advertised
/// `[ES384, ES256, RS256]` set and any curve that disagrees with the
/// algorithm.
pub fn canonical_public_key_bytes(key: &COSEKey) -> Result<Vec<u8>, PasskeyError> {
    let mut facts = CanonicalBytes::new(PASSKEY_PUBLIC_KEY_DOMAIN);
    match (&key.type_, &key.key) {
        (COSEAlgorithm::ES384, COSEKeyType::EC_EC2(ec))
            if matches!(ec.curve, ECDSACurve::SECP384R1) =>
        {
            let (x, y) = normalized_ec2_coordinates(&ec.x, &ec.y, P384_COORDINATE_BYTES)?;
            validate_ec2_point_on_curve(&ec.curve, &x, &y)?;
            facts.append_str("es384").append_bytes(&x).append_bytes(&y);
        }
        (COSEAlgorithm::ES256, COSEKeyType::EC_EC2(ec))
            if matches!(ec.curve, ECDSACurve::SECP256R1) =>
        {
            let (x, y) = normalized_ec2_coordinates(&ec.x, &ec.y, P256_COORDINATE_BYTES)?;
            validate_ec2_point_on_curve(&ec.curve, &x, &y)?;
            facts.append_str("es256").append_bytes(&x).append_bytes(&y);
        }
        (COSEAlgorithm::RS256, COSEKeyType::RSA(rsa_key)) => {
            let modulus = canonical_rsa_modulus(&rsa_key.n)?;
            validate_rsa_exponent(&rsa_key.e)?;
            validate_rsa_public_key(&modulus, &rsa_key.e)?;
            facts
                .append_str("rs256")
                .append_bytes(&modulus)
                .append_bytes(&rsa_key.e);
        }
        _ => return Err(PasskeyError::UnsupportedPublicKeyAlgorithm),
    }
    Ok(facts.into_bytes())
}

/// Normalizes both EC2 coordinates to exact `width`-byte unsigned
/// big-endian values.
fn normalized_ec2_coordinates(
    x: &[u8],
    y: &[u8],
    width: usize,
) -> Result<(Vec<u8>, Vec<u8>), PasskeyError> {
    Ok((
        normalized_big_endian_integer(x, width)?,
        normalized_big_endian_integer(y, width)?,
    ))
}

/// Normalizes an unsigned big-endian integer to exactly `width` bytes:
/// excess leading zeros are stripped and a short value is left-padded, so
/// the encoding depends only on the integer value. Integers wider than
/// `width` bytes are rejected.
fn normalized_big_endian_integer(value: &[u8], width: usize) -> Result<Vec<u8>, PasskeyError> {
    let stripped = strip_leading_zero_bytes(value);
    if stripped.len() > width {
        return Err(PasskeyError::InvalidPublicKey);
    }
    let mut normalized = vec![0u8; width];
    normalized[width - stripped.len()..].copy_from_slice(stripped);
    Ok(normalized)
}

fn strip_leading_zero_bytes(value: &[u8]) -> &[u8] {
    let first_nonzero = value
        .iter()
        .position(|byte| *byte != 0)
        .unwrap_or(value.len());
    &value[first_nonzero..]
}

/// Confirms normalized coordinates describe a point on the named curve,
/// using the same SEC1 constructors the pinned verifier relies on.
fn validate_ec2_point_on_curve(curve: &ECDSACurve, x: &[u8], y: &[u8]) -> Result<(), PasskeyError> {
    let on_curve = match curve {
        ECDSACurve::SECP256R1 => sec1_point_is_on_curve::<p256::NistP256>(x, y),
        ECDSACurve::SECP384R1 => sec1_point_is_on_curve::<p384::NistP384>(x, y),
        ECDSACurve::SECP521R1 => return Err(PasskeyError::UnsupportedPublicKeyAlgorithm),
    };
    if !on_curve {
        return Err(PasskeyError::InvalidPublicKey);
    }
    Ok(())
}

/// Decodes `0x04 || x || y` as a point on curve `C`, rejecting points that
/// are not on the curve.
fn sec1_point_is_on_curve<C>(x: &[u8], y: &[u8]) -> bool
where
    C: CurveArithmetic,
    AffinePoint<C>: FromSec1Point<C> + ToSec1Point<C>,
    FieldBytesSize<C>: ModulusSize,
{
    CurvePublicKey::<C>::from_sec1_bytes(&uncompressed_sec1_bytes(x, y)).is_ok()
}

/// Uncompressed SEC1 point encoding: `0x04 || x || y`.
fn uncompressed_sec1_bytes(x: &[u8], y: &[u8]) -> Vec<u8> {
    let mut sec1 = Vec::with_capacity(1 + x.len() + y.len());
    sec1.push(0x04);
    sec1.extend_from_slice(x);
    sec1.extend_from_slice(y);
    sec1
}

/// Reduces an RSA modulus to minimal unsigned big-endian and enforces the
/// 2048..=4096-bit policy range, so a zero-padded weak modulus cannot pass
/// as its nominal size.
fn canonical_rsa_modulus(modulus: &[u8]) -> Result<Vec<u8>, PasskeyError> {
    let stripped = strip_leading_zero_bytes(modulus);
    let Some(&most_significant) = stripped.first() else {
        return Err(PasskeyError::InvalidPublicKey);
    };
    let significant_bits = 8 * stripped.len() - most_significant.leading_zeros() as usize;
    if !(RSA_MODULUS_MIN_BITS..=RSA_MODULUS_MAX_BITS).contains(&significant_bits) {
        return Err(PasskeyError::InvalidPublicKey);
    }
    Ok(stripped.to_vec())
}

/// The public exponent must be odd and at least 3. `rsa::PublicKey::new`
/// re-validates both and additionally rejects even moduli.
fn validate_rsa_exponent(exponent: &[u8; 3]) -> Result<(), PasskeyError> {
    let value = u32::from_be_bytes([0, exponent[0], exponent[1], exponent[2]]);
    if value < 3 || value.is_multiple_of(2) {
        return Err(PasskeyError::InvalidPublicKey);
    }
    Ok(())
}

fn validate_rsa_public_key(modulus: &[u8], exponent: &[u8; 3]) -> Result<(), PasskeyError> {
    let n = rsa::BoxedUint::from_be_slice_vartime(modulus);
    let e = rsa::BoxedUint::from_be_slice_vartime(exponent);
    rsa::PublicKey::new(n, e).map_err(|_| PasskeyError::InvalidPublicKey)?;
    Ok(())
}

/// Rejects WebAuthn client data that was not produced in a top-level
/// browsing context: `crossOrigin` must not be `true` and no `topOrigin`
/// field may appear. The pinned `webauthn-rs-core` ignores `crossOrigin`
/// during assertion verification and never parses `topOrigin`, so this
/// inspects the signed `clientDataJSON` bytes directly — without rebuilding
/// them, which would change the signature input. Client data that is not a
/// JSON object is left to the verifier, which rejects it.
pub fn require_top_level_client_data(client_data_json: &[u8]) -> Result<(), PasskeyError> {
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_slice(client_data_json) else {
        return Ok(());
    };

    let cross_origin_true = fields.get("crossOrigin") == Some(&serde_json::Value::Bool(true));
    if cross_origin_true || fields.contains_key("topOrigin") {
        return Err(PasskeyError::NonTopLevelClientData);
    }
    Ok(())
}

/// Enforces the 1..=1023-byte credential ID bound on a verified credential
/// before it can reach storage.
fn validate_credential_id_bounds(credential_id: &[u8]) -> Result<(), PasskeyError> {
    if credential_id.is_empty() || credential_id.len() > MAX_CREDENTIAL_ID_BYTES {
        return Err(PasskeyError::InvalidCredentialId);
    }
    Ok(())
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

/// Browser hints are untrusted. Keep only distinct names allowed by storage.
pub fn transports_for_storage(
    transports: Option<&[AuthenticatorTransport]>,
) -> Vec<Option<String>> {
    let Some(transports) = transports else {
        return Vec::new();
    };
    let mut stored: Vec<Option<String>> = Vec::with_capacity(MAX_PASSKEY_TRANSPORTS);
    for transport in transports {
        let name = transport.as_ref();
        if KNOWN_PASSKEY_TRANSPORTS.contains(&name)
            && !stored.iter().any(|item| item.as_deref() == Some(name))
        {
            stored.push(Some(name.to_owned()));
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

/// The seed binding covers the key bytes. Check the separate display
/// algorithm against those bytes before using or returning it.
pub(crate) fn checked_stored_public_key(passkey: &UserPasskey) -> Result<COSEKey, PasskeyError> {
    let key = cose_key_from_canonical_public_key(&passkey.public_key_data)?;
    if cose_algorithm_name(key.type_)? != passkey.cose_alg {
        return Err(PasskeyError::InvalidStoredCredential);
    }
    Ok(key)
}

/// Reconstructs a `webauthn-rs-core` [`Credential`] from a stored `UserPasskey`
/// row, failing closed on RP ID mismatch, algorithm disagreement, invalid
/// counter, or malformed canonical public key bytes.
pub fn credential_from_stored_passkey(
    passkey: &UserPasskey,
    expected_rp_id: &str,
) -> Result<Credential, PasskeyError> {
    if passkey.rp_id != expected_rp_id
        || passkey.credential_id.is_empty()
        || passkey.credential_id.len() > MAX_CREDENTIAL_ID_BYTES
    {
        return Err(PasskeyError::InvalidStoredCredential);
    }
    let cose_key = checked_stored_public_key(passkey)?;
    let counter =
        u32::try_from(passkey.sign_count).map_err(|_| PasskeyError::InvalidStoredCredential)?;

    Ok(Credential {
        cred_id: passkey.credential_id.clone(),
        cred: cose_key,
        counter,
        transports: parse_stored_transports(&passkey.transports),
        // Request UV=preferred with strict UP=1, so a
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
#[derive(Debug)]
pub(crate) enum RegistrationMode {
    First,
    Additional { step_up_grant: Box<StepUpGrant> },
}

/// Enclave-memory state for an in-flight passkey registration ceremony.
pub(crate) struct PendingRegistrationChallenge {
    pub(crate) user_id: Uuid,
    pub(crate) project_id: i32,
    pub(crate) caller_session_id: Uuid,
    pub(crate) mode: RegistrationMode,
    pub(crate) label: String,
    pub(crate) expected_email: Option<String>,
    pub(crate) verified_password_verifier: Zeroizing<String>,
    pub(crate) expected_password_enc: Vec<u8>,
    pub(crate) registration_state: RegistrationState,
}

impl fmt::Debug for PendingRegistrationChallenge {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PendingRegistrationChallenge")
            .field("user_id", &self.user_id)
            .field("project_id", &self.project_id)
            .field("caller_session_id", &self.caller_session_id)
            .field("mode", &self.mode)
            .field("label", &"[redacted]")
            .field(
                "expected_email",
                &self.expected_email.as_ref().map(|_| "[redacted]"),
            )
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
    pub(crate) caller_session_id: Uuid,
    pub(crate) action: StepUpAction,
    pub(crate) expected_email: Option<String>,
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
            .field("caller_session_id", &self.caller_session_id)
            .field("action", &self.action)
            .field(
                "expected_email",
                &self.expected_email.as_ref().map(|_| "[redacted]"),
            )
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

    fn caller_session_id(&self) -> Option<Uuid> {
        match self {
            Self::Registration(pending) => Some(pending.caller_session_id),
            Self::StepUp(pending) => Some(pending.caller_session_id),
            Self::Login(_) => None,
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

/// Capacity pools in [`PasskeyChallengeStore`]. Anyone holding an account's
/// password can start login ceremonies, so login challenges never share
/// capacity with the step-up and registration ceremonies a signed-in owner
/// uses to secure the account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChallengePool {
    Login,
    Authenticated,
}

impl ChallengeKind {
    fn pool(self) -> ChallengePool {
        match self {
            Self::Login => ChallengePool::Login,
            Self::Registration | Self::StepUp => ChallengePool::Authenticated,
        }
    }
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

type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Test-only hook a consume runs just before it waits on the store mutex, so
/// a lock-overlap test releases its held lock only once the waiter contends.
#[cfg(test)]
type LockWaitHook = Arc<dyn Fn() + Send + Sync>;

/// Bounded enclave-memory store for single-use WebAuthn challenges bound to
/// Transport V2/V3 sessions.
///
/// Enforces:
/// - 5-minute monotonic (`Instant`) TTL evaluated under the store mutex;
///   entries with `now >= expires_at` are rejected immediately on lookup and
///   purged lazily on every `insert` and `consume`, dropping and zeroizing
///   their `Zeroizing<String>` verifiers;
/// - per-`TransportSession` cap of 1 (inserting a new challenge replaces any
///   prior pending challenge for the same session once the new one fits);
/// - per-`user_id` cap of 8 and global cap of 4,096, each counted separately
///   for login and for authenticated (step-up and registration) challenges.
#[derive(Clone)]
pub(crate) struct PasskeyChallengeStore {
    inner: Arc<Mutex<PasskeyChallengeStoreInner>>,
    clock: Clock,
    ttl: Duration,
    max_per_user: usize,
    max_total: usize,
    #[cfg(test)]
    lock_wait_hook: Option<LockWaitHook>,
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
        Self::with_limits_and_clock(ttl, max_per_user, max_total, Arc::new(Instant::now))
    }

    fn with_limits_and_clock(
        ttl: Duration,
        max_per_user: usize,
        max_total: usize,
        clock: Clock,
    ) -> Self {
        assert!(max_per_user > 0, "per-user challenge cap must be positive");
        assert!(max_total > 0, "global challenge cap must be positive");
        Self {
            inner: Arc::new(Mutex::new(PasskeyChallengeStoreInner::default())),
            clock,
            ttl,
            max_per_user,
            max_total,
            #[cfg(test)]
            lock_wait_hook: None,
        }
    }

    pub(crate) fn insert(
        &self,
        session_id: SessionId,
        payload: PendingPasskeyChallenge,
    ) -> Result<String, ChallengeStoreError> {
        self.insert_with_clock(session_id, payload, || (self.clock)())
    }

    #[cfg(test)]
    fn insert_at(
        &self,
        session_id: SessionId,
        payload: PendingPasskeyChallenge,
        now: Instant,
    ) -> Result<String, ChallengeStoreError> {
        self.insert_with_clock(session_id, payload, || now)
    }

    fn insert_with_clock<F>(
        &self,
        session_id: SessionId,
        payload: PendingPasskeyChallenge,
        now: F,
    ) -> Result<String, ChallengeStoreError>
    where
        F: FnOnce() -> Instant,
    {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| ChallengeStoreError::LockPoisoned)?;
        let now = now();

        // Purge expired challenges before checking caps.
        inner.entries.retain(|_, entry| entry.expires_at > now);

        // Per-session cap of 1: the challenge this insert would replace does
        // not count against the caps, so a user restarting a prompt on the
        // same session never hits their own slot. It is only evicted once the
        // new challenge fits, so a refused insert leaves it usable.
        let user_id = payload.user_id();
        let pool = payload.kind().pool();
        let mut pool_count = 0;
        let mut user_count = 0;
        for entry in inner.entries.values() {
            let is_replaced = entry.session_id == session_id;
            let in_pool = entry.payload.kind().pool() == pool;
            if is_replaced || !in_pool {
                continue;
            }
            pool_count += 1;
            if entry.payload.user_id() == user_id {
                user_count += 1;
            }
        }
        if user_count >= self.max_per_user {
            return Err(ChallengeStoreError::UserCapacityReached);
        }
        if pool_count >= self.max_total {
            return Err(ChallengeStoreError::GlobalCapacityReached);
        }

        inner
            .entries
            .retain(|_, entry| entry.session_id != session_id);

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
        caller_session_id: Uuid,
    ) -> Option<PendingRegistrationChallenge> {
        match self.consume_with_clock(
            challenge_id,
            session_id,
            Some(user_id),
            Some(caller_session_id),
            ChallengeKind::Registration,
            || (self.clock)(),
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
        match self.consume_with_clock(
            challenge_id,
            session_id,
            None,
            None,
            ChallengeKind::Login,
            || (self.clock)(),
        ) {
            Some(PendingPasskeyChallenge::Login(pending)) => Some(*pending),
            _ => None,
        }
    }

    /// Names the account a live login challenge belongs to without consuming
    /// it, so the caller can charge that account's attempt budget first and a
    /// refused attempt leaves the challenge for a later retry.
    pub(crate) fn login_challenge_account(
        &self,
        challenge_id: &str,
        session_id: SessionId,
    ) -> Option<Uuid> {
        let inner = self.inner.lock().ok()?;
        let now = (self.clock)();
        let entry = inner.entries.get(challenge_id)?;
        let is_live = entry.expires_at > now;
        let is_login_on_session =
            entry.session_id == session_id && entry.payload.kind() == ChallengeKind::Login;
        if !is_live || !is_login_on_session {
            return None;
        }
        Some(entry.payload.user_id())
    }

    pub(crate) fn consume_step_up(
        &self,
        challenge_id: &str,
        session_id: SessionId,
        user_id: Uuid,
        caller_session_id: Uuid,
    ) -> Option<PendingStepUpChallenge> {
        match self.consume_with_clock(
            challenge_id,
            session_id,
            Some(user_id),
            Some(caller_session_id),
            ChallengeKind::StepUp,
            || (self.clock)(),
        ) {
            Some(PendingPasskeyChallenge::StepUp(pending)) => Some(*pending),
            _ => None,
        }
    }

    #[cfg(test)]
    fn consume_at(
        &self,
        challenge_id: &str,
        session_id: SessionId,
        expected_user: Option<Uuid>,
        expected_caller_session: Option<Uuid>,
        expected_kind: ChallengeKind,
        now: Instant,
    ) -> Option<PendingPasskeyChallenge> {
        self.consume_with_clock(
            challenge_id,
            session_id,
            expected_user,
            expected_caller_session,
            expected_kind,
            || now,
        )
    }

    fn lock_for_consume(
        &self,
    ) -> std::sync::LockResult<std::sync::MutexGuard<'_, PasskeyChallengeStoreInner>> {
        #[cfg(test)]
        if let Some(hook) = &self.lock_wait_hook {
            hook();
        }
        self.inner.lock()
    }

    /// Removes and returns the stored challenge only when the ID, initiating
    /// `TransportSession`, expected user (if any), expected durable
    /// `caller_session_id` (if any), and challenge kind all match and the
    /// entry has not expired under the mutex's clock read. A mismatch leaves
    /// the challenge in place for its legitimate owner.
    fn consume_with_clock<F>(
        &self,
        challenge_id: &str,
        session_id: SessionId,
        expected_user: Option<Uuid>,
        expected_caller_session: Option<Uuid>,
        expected_kind: ChallengeKind,
        now: F,
    ) -> Option<PendingPasskeyChallenge>
    where
        F: FnOnce() -> Instant,
    {
        let mut inner = self.lock_for_consume().ok()?;
        let now = now();
        inner.entries.retain(|_, entry| entry.expires_at > now);

        let matches = inner.entries.get(challenge_id).is_some_and(|entry| {
            entry.session_id == session_id
                && entry.payload.kind() == expected_kind
                && expected_user.is_none_or(|uid| entry.payload.user_id() == uid)
                && expected_caller_session
                    .is_none_or(|csid| entry.payload.caller_session_id() == Some(csid))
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

    #[cfg(test)]
    fn raw_len(&self) -> usize {
        self.inner.lock().unwrap().entries.len()
    }
}

/// Verified single-use step-up grant held in enclave memory after a successful
/// password + passkey assertion ceremony. Bound to the initiating
/// `TransportSession`, `user_id`, durable `caller_session_id`, `action`,
/// `passkey_id`, authenticated `credential_lookup_hash`, `users.email`, and
/// `users.password_enc` CAS snapshot.
pub(crate) struct StepUpGrant {
    pub(crate) user_id: Uuid,
    pub(crate) project_id: i32,
    pub(crate) caller_session_id: Uuid,
    pub(crate) action: StepUpAction,
    pub(crate) passkey_id: Uuid,
    pub(crate) credential_lookup_hash: [u8; 32],
    pub(crate) expected_email: Option<String>,
    pub(crate) verified_password_verifier: Zeroizing<String>,
    pub(crate) expected_password_enc: Vec<u8>,
}

impl fmt::Debug for StepUpGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StepUpGrant")
            .field("user_id", &self.user_id)
            .field("project_id", &self.project_id)
            .field("caller_session_id", &self.caller_session_id)
            .field("action", &self.action)
            .field("passkey_id", &self.passkey_id)
            .field("credential_lookup_hash", &"[redacted]")
            .field(
                "expected_email",
                &self.expected_email.as_ref().map(|_| "[redacted]"),
            )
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
/// - 2-minute monotonic (`Instant`) TTL evaluated under the store mutex;
///   grants with `now >= expires_at` are rejected immediately on lookup and
///   purged lazily on every `insert` and `consume`, dropping and zeroizing
///   their `Zeroizing<String>` verifiers;
/// - per-`TransportSession` cap of 1 (issuing a new grant replaces any prior
///   unconsumed grant on the same session once the new one fits);
/// - per-`user_id` cap of 8;
/// - global cap of 4,096. Only authenticated step-up finishes issue grants,
///   so login traffic never spends this capacity.
#[derive(Clone)]
pub(crate) struct StepUpGrantStore {
    inner: Arc<Mutex<StepUpGrantStoreInner>>,
    clock: Clock,
    ttl: Duration,
    max_per_user: usize,
    max_total: usize,
    #[cfg(test)]
    lock_wait_hook: Option<LockWaitHook>,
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
        Self::with_limits_and_clock(ttl, max_per_user, max_total, Arc::new(Instant::now))
    }

    fn with_limits_and_clock(
        ttl: Duration,
        max_per_user: usize,
        max_total: usize,
        clock: Clock,
    ) -> Self {
        assert!(
            max_per_user > 0,
            "per-user step-up grant cap must be positive"
        );
        assert!(max_total > 0, "global step-up grant cap must be positive");
        Self {
            inner: Arc::new(Mutex::new(StepUpGrantStoreInner::default())),
            clock,
            ttl,
            max_per_user,
            max_total,
            #[cfg(test)]
            lock_wait_hook: None,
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
        self.insert_with_clock(session_id, grant, || (self.clock)())
    }

    #[cfg(test)]
    fn insert_at(
        &self,
        session_id: SessionId,
        grant: StepUpGrant,
        now: Instant,
    ) -> Result<String, StepUpGrantError> {
        self.insert_with_clock(session_id, grant, || now)
    }

    fn insert_with_clock<F>(
        &self,
        session_id: SessionId,
        grant: StepUpGrant,
        now: F,
    ) -> Result<String, StepUpGrantError>
    where
        F: FnOnce() -> Instant,
    {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| StepUpGrantError::LockPoisoned)?;
        let now = now();

        inner.entries.retain(|_, entry| entry.expires_at > now);

        // Per-session cap of 1: the grant this insert would replace does not
        // count against the caps, so a retry on the same session cannot
        // exhaust the user's slot budget. It is only evicted once the new
        // grant fits, so a refused insert leaves it usable.
        let user_id = grant.user_id;
        let mut total_count = 0;
        let mut user_count = 0;
        for entry in inner.entries.values() {
            let is_replaced = entry.session_id == session_id;
            if is_replaced {
                continue;
            }
            total_count += 1;
            if entry.grant.user_id == user_id {
                user_count += 1;
            }
        }
        if user_count >= self.max_per_user {
            return Err(StepUpGrantError::UserCapacityReached);
        }
        if total_count >= self.max_total {
            return Err(StepUpGrantError::GlobalCapacityReached);
        }

        inner
            .entries
            .retain(|_, entry| entry.session_id != session_id);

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
        caller_session_id: Uuid,
        expected_action: StepUpAction,
    ) -> Option<StepUpGrant> {
        self.consume_with_clock(
            token,
            session_id,
            user_id,
            caller_session_id,
            expected_action,
            || (self.clock)(),
        )
    }

    #[cfg(test)]
    fn consume_at(
        &self,
        token: &str,
        session_id: SessionId,
        user_id: Uuid,
        caller_session_id: Uuid,
        expected_action: StepUpAction,
        now: Instant,
    ) -> Option<StepUpGrant> {
        self.consume_with_clock(
            token,
            session_id,
            user_id,
            caller_session_id,
            expected_action,
            || now,
        )
    }

    fn lock_for_consume(
        &self,
    ) -> std::sync::LockResult<std::sync::MutexGuard<'_, StepUpGrantStoreInner>> {
        #[cfg(test)]
        if let Some(hook) = &self.lock_wait_hook {
            hook();
        }
        self.inner.lock()
    }

    /// Removes and returns the stored grant only when the token, initiating
    /// `TransportSession`, `user_id`, durable `caller_session_id`, and
    /// `StepUpAction` all match and the entry has not expired under the
    /// mutex's clock read. A mismatch leaves the grant in place for its
    /// legitimate owner.
    fn consume_with_clock<F>(
        &self,
        token: &str,
        session_id: SessionId,
        user_id: Uuid,
        caller_session_id: Uuid,
        expected_action: StepUpAction,
        now: F,
    ) -> Option<StepUpGrant>
    where
        F: FnOnce() -> Instant,
    {
        let mut inner = self.lock_for_consume().ok()?;
        let now = now();
        inner.entries.retain(|_, entry| entry.expires_at > now);

        let matches = inner.entries.get(token).is_some_and(|entry| {
            entry.session_id == session_id
                && entry.grant.user_id == user_id
                && entry.grant.caller_session_id == caller_session_id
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

    #[cfg(test)]
    fn raw_len(&self) -> usize {
        self.inner.lock().unwrap().entries.len()
    }
}

#[cfg(test)]
pub(crate) mod test_authenticator {
    use super::*;
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{
        EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING, ECDSA_P384_SHA384_ASN1_SIGNING,
    };
    use rsa::signature::{SignatureEncoding as _, Signer as _};
    use rsa::traits::PublicKeyParts;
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

    /// Signing key material behind the software authenticator.
    enum SoftwareKey {
        Ecdsa {
            curve: SoftwareCurve,
            key_pair: EcdsaKeyPair,
        },
        Rsa {
            private_key: Box<rsa::PrivateKey>,
            signer: Box<rsa::pkcs1v15::SigningKey<rsa::sha2::Sha256>>,
        },
    }

    /// Real software WebAuthn authenticator backed by `aws-lc-rs` ECDSA keys
    /// (P-256 / P-384) or RustCrypto RSA keys, plus CBOR attestation
    /// encoding. Produces standard browser JSON payloads verified through
    /// `webauthn-rs-core`.
    pub(crate) struct SoftwareAuthenticator {
        key: SoftwareKey,
        pub(crate) credential_id: Vec<u8>,
        pub(crate) rp_id: String,
        pub(crate) origin: String,
        pub(crate) user_present: bool,
        pub(crate) user_verified: bool,
        pub(crate) backup_eligible: bool,
        pub(crate) backup_state: bool,
        pub(crate) sign_count: u32,
        pub(crate) transports: Vec<&'static str>,
        /// Mirrors the `crossOrigin` client-data field.
        pub(crate) cross_origin: bool,
        /// When set, mirrored as the `topOrigin` client-data field.
        pub(crate) top_origin: Option<&'static str>,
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
            Self::from_key(SoftwareKey::Ecdsa { curve, key_pair }, rp_id, origin)
        }

        /// Builds an RS256 authenticator. The pinned `webauthn-rs-core`
        /// registration parser only accepts 256-byte moduli, so only a
        /// 2048-bit key can complete a full registration ceremony; larger
        /// keys still exercise canonicalization, storage round-trip, and
        /// assertion verification.
        pub(crate) fn new_rsa(modulus_bits: usize, rp_id: &str, origin: &str) -> Self {
            let mut rng = rand::rng();
            let private_key =
                rsa::PrivateKey::new(&mut rng, modulus_bits).expect("RSA keypair should generate");
            let signer = rsa::pkcs1v15::SigningKey::<rsa::sha2::Sha256>::new(private_key.clone());
            Self::from_key(
                SoftwareKey::Rsa {
                    private_key: Box::new(private_key),
                    signer: Box::new(signer),
                },
                rp_id,
                origin,
            )
        }

        /// Builds an authenticator around a fixed P-256 scalar and its
        /// public point (`0x04 || x || y`), so tests can exercise keys whose
        /// coordinates have a specific encoding, such as a leading zero byte.
        pub(crate) fn new_fixed_p256(
            private_scalar: &[u8; 32],
            public_point: &[u8; 65],
            rp_id: &str,
            origin: &str,
        ) -> Self {
            let key_pair = EcdsaKeyPair::from_private_key_and_public_key(
                &ECDSA_P256_SHA256_ASN1_SIGNING,
                private_scalar,
                public_point,
            )
            .expect("fixed P-256 test key must be consistent");
            Self::from_key(
                SoftwareKey::Ecdsa {
                    curve: SoftwareCurve::P256,
                    key_pair,
                },
                rp_id,
                origin,
            )
        }

        fn from_key(key: SoftwareKey, rp_id: &str, origin: &str) -> Self {
            Self {
                key,
                credential_id: generate_random::<32>().to_vec(),
                rp_id: rp_id.to_owned(),
                origin: origin.to_owned(),
                user_present: true,
                user_verified: true,
                backup_eligible: true,
                backup_state: false,
                sign_count: 0,
                transports: vec!["internal"],
                cross_origin: false,
                top_origin: None,
            }
        }

        pub(crate) fn expected_cose_key(&self) -> COSEKey {
            match &self.key {
                SoftwareKey::Ecdsa { curve, key_pair } => {
                    let uncompressed = key_pair.public_key().as_ref();
                    let (coord_len, alg, curve) = match curve {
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
                SoftwareKey::Rsa { private_key, .. } => {
                    let public = private_key.to_public_key();
                    let n = public.n().to_be_bytes_trimmed_vartime();
                    let e = public.e().to_be_bytes_trimmed_vartime();
                    COSEKey {
                        type_: COSEAlgorithm::RS256,
                        key: COSEKeyType::RSA(COSERSAKey {
                            n: n.into_vec(),
                            e: Self::left_pad_to_three(&e),
                        }),
                    }
                }
            }
        }

        /// Left-pads the exponent to the fixed 3-byte COSE encoding.
        fn left_pad_to_three(exponent: &[u8]) -> [u8; 3] {
            assert!(
                exponent.len() <= 3,
                "RSA test exponent must fit the COSE 3-byte field"
            );
            let mut bytes = [0u8; 3];
            bytes[3 - exponent.len()..].copy_from_slice(exponent);
            bytes
        }

        fn cose_public_key_cbor(&self) -> Vec<u8> {
            let mut map = BTreeMap::new();
            match self.expected_cose_key() {
                COSEKey {
                    type_: alg,
                    key: COSEKeyType::EC_EC2(ec),
                } => {
                    map.insert(CborValue::Integer(1), CborValue::Integer(2)); // kty: EC2
                    map.insert(CborValue::Integer(3), CborValue::Integer(alg as i128));
                    map.insert(CborValue::Integer(-1), CborValue::Integer(ec.curve as i128));
                    map.insert(CborValue::Integer(-2), CborValue::Bytes(ec.x));
                    map.insert(CborValue::Integer(-3), CborValue::Bytes(ec.y));
                }
                COSEKey {
                    type_: alg,
                    key: COSEKeyType::RSA(rsa_key),
                } => {
                    map.insert(CborValue::Integer(1), CborValue::Integer(3)); // kty: RSA
                    map.insert(CborValue::Integer(3), CborValue::Integer(alg as i128));
                    map.insert(CborValue::Integer(-1), CborValue::Bytes(rsa_key.n));
                    map.insert(CborValue::Integer(-2), CborValue::Bytes(rsa_key.e.to_vec()));
                }
                COSEKey { .. } => {
                    unreachable!("software authenticator only generates EC2 and RSA keys")
                }
            }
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

        /// The signed `clientDataJSON` bytes, honoring the `crossOrigin` and
        /// `topOrigin` framing knobs.
        fn client_data_json(&self, ceremony_type: &str, challenge_b64: &str) -> Vec<u8> {
            let mut client_data = serde_json::json!({
                "type": ceremony_type,
                "challenge": challenge_b64,
                "origin": self.origin,
                "crossOrigin": self.cross_origin,
            });
            if let Some(top_origin) = self.top_origin {
                client_data["topOrigin"] = serde_json::Value::String(top_origin.to_owned());
            }
            client_data.to_string().into_bytes()
        }

        pub(crate) fn registration_response_json(&self, challenge_b64: &str) -> serde_json::Value {
            let client_data_json = self.client_data_json("webauthn.create", challenge_b64);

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
                    "clientDataJSON": URL_SAFE_NO_PAD.encode(&client_data_json),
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
            let client_data_json = self.client_data_json("webauthn.get", challenge_b64);

            let rp_id_hash = Sha256::digest(self.rp_id.as_bytes());
            let mut auth_data = Vec::with_capacity(37);
            auth_data.extend_from_slice(&rp_id_hash);
            auth_data.push(self.flags(false));
            auth_data.extend_from_slice(&self.sign_count.to_be_bytes());

            let client_data_hash = Sha256::digest(&client_data_json);
            let mut signed_payload = Vec::with_capacity(auth_data.len() + client_data_hash.len());
            signed_payload.extend_from_slice(&auth_data);
            signed_payload.extend_from_slice(&client_data_hash);

            let signature = self.sign_assertion(&signed_payload);

            let cred_id_b64 = URL_SAFE_NO_PAD.encode(&self.credential_id);
            let mut response = serde_json::json!({
                "authenticatorData": URL_SAFE_NO_PAD.encode(&auth_data),
                "clientDataJSON": URL_SAFE_NO_PAD.encode(&client_data_json),
                "signature": URL_SAFE_NO_PAD.encode(&signature),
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

        /// Signs the concatenated `authenticatorData || SHA-256(clientDataJSON)`
        /// payload with the authenticator's key.
        fn sign_assertion(&self, signed_payload: &[u8]) -> Vec<u8> {
            match &self.key {
                SoftwareKey::Ecdsa { key_pair, .. } => {
                    let rng = SystemRandom::new();
                    key_pair
                        .sign(&rng, signed_payload)
                        .expect("software authenticator should sign assertion")
                        .as_ref()
                        .to_vec()
                }
                SoftwareKey::Rsa { signer, .. } => signer.sign(signed_payload).to_vec(),
            }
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

    /// A real on-curve key from the software authenticator, for tests that
    /// canonicalize or round-trip valid key material.
    fn real_ec2_key(curve: SoftwareCurve) -> COSEKey {
        SoftwareAuthenticator::new(curve, "localhost", "http://localhost:5173").expected_cose_key()
    }

    fn real_rsa_key(modulus_bits: usize) -> COSEKey {
        SoftwareAuthenticator::new_rsa(modulus_bits, "localhost", "http://localhost:5173")
            .expected_cose_key()
    }

    fn ec2_coordinates(key: &COSEKey) -> (Vec<u8>, Vec<u8>) {
        match &key.key {
            COSEKeyType::EC_EC2(ec2) => (ec2.x.clone(), ec2.y.clone()),
            _ => panic!("expected an EC2 key"),
        }
    }

    fn with_ec2_coordinates(key: &COSEKey, x: Vec<u8>, y: Vec<u8>) -> COSEKey {
        match &key.key {
            COSEKeyType::EC_EC2(ec2) => COSEKey {
                type_: key.type_,
                key: COSEKeyType::EC_EC2(COSEEC2Key {
                    curve: ec2.curve.clone(),
                    x,
                    y,
                }),
            },
            _ => panic!("expected an EC2 key"),
        }
    }

    fn with_rsa_parameters(key: &COSEKey, n: Vec<u8>, e: [u8; 3]) -> COSEKey {
        match &key.key {
            COSEKeyType::RSA(_) => COSEKey {
                type_: key.type_,
                key: COSEKeyType::RSA(COSERSAKey { n, e }),
            },
            _ => panic!("expected an RSA key"),
        }
    }

    /// The `user_passkeys` row a verified credential would be stored as.
    fn stored_row_for_credential(
        user_id: Uuid,
        rp_id: &str,
        credential: &Credential,
        canonical_public_key: Vec<u8>,
    ) -> UserPasskey {
        UserPasskey {
            id: Uuid::new_v4(),
            project_id: 1,
            user_id,
            rp_id: rp_id.to_owned(),
            credential_id: credential.cred_id.clone(),
            cose_alg: cose_algorithm_name(credential.cred.type_)
                .unwrap()
                .to_owned(),
            public_key_data: canonical_public_key,
            sign_count: i64::from(credential.counter),
            transports: transports_for_storage(credential.transports.as_deref()),
            backup_eligible: credential.backup_eligible,
            backup_state: credential.backup_state,
            label: "Test key".to_owned(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
            last_used_at: None,
        }
    }

    #[test]
    fn canonical_public_key_accepts_the_advertised_algorithms() {
        let es384 = canonical_public_key_bytes(&real_ec2_key(SoftwareCurve::P384)).unwrap();
        let es256 = canonical_public_key_bytes(&real_ec2_key(SoftwareCurve::P256)).unwrap();
        let rs256 = canonical_public_key_bytes(&real_rsa_key(2048)).unwrap();

        // Each encoding is non-empty and keyed by its algorithm tag, so the
        // three advertised algorithms never collide.
        assert!(!es384.is_empty() && !es256.is_empty() && !rs256.is_empty());
        assert_ne!(es256, es384);
        assert_ne!(rs256, es384);
        assert_ne!(rs256, es256);
    }

    #[test]
    fn canonical_public_key_is_deterministic_and_keyed_by_key_material() {
        let key = real_ec2_key(SoftwareCurve::P256);
        let base = canonical_public_key_bytes(&key).unwrap();
        let same = canonical_public_key_bytes(&key).unwrap();
        let other = canonical_public_key_bytes(&real_ec2_key(SoftwareCurve::P256)).unwrap();

        assert_eq!(base, same);
        assert_ne!(base, other);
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
            real_ec2_key(SoftwareCurve::P384),
            real_ec2_key(SoftwareCurve::P256),
            real_rsa_key(2048),
        ] {
            let encoded = canonical_public_key_bytes(&key).unwrap();
            let decoded = cose_key_from_canonical_public_key(&encoded).unwrap();
            assert_eq!(decoded, key);
        }
    }

    #[test]
    fn canonical_public_key_decoder_rejects_malformed_or_trailing_bytes() {
        let valid = canonical_public_key_bytes(&real_ec2_key(SoftwareCurve::P256)).unwrap();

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

            // Advertised order: [ES384, ES256, RS256].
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
            // Reconstruct the Credential from stored DB columns and verify login.
            let stored =
                stored_row_for_credential(user_id, config.rp_id(), &credential, verified_canonical);
            let reconstructed = credential_from_stored_passkey(&stored, config.rp_id()).unwrap();
            let (auth_opts, auth_state) = config.start_authentication(vec![reconstructed]).unwrap();

            // Even when registered with UV=1, an assertion with UP=1 and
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

    #[test]
    fn rs256_registration_reload_and_assertion_round_trip() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let user_id = Uuid::new_v4();

        let (creation_opts, reg_state) = config
            .start_registration(user_id, "alice@example.com", "Alice", Vec::new())
            .unwrap();
        let mut authenticator =
            SoftwareAuthenticator::new_rsa(2048, config.rp_id(), "http://localhost:5173");
        let credential = config
            .finish_registration(
                &authenticator.registration_response(&creation_opts),
                &reg_state,
            )
            .unwrap();

        assert_eq!(cose_algorithm_name(credential.cred.type_).unwrap(), "rs256");
        let verified_canonical = canonical_public_key_bytes(&credential.cred).unwrap();
        assert_eq!(
            verified_canonical,
            canonical_public_key_bytes(&authenticator.expected_cose_key()).unwrap()
        );

        // Reconstruct the Credential from stored DB columns and verify an
        // assertion under the existing UP=1 / UV=preferred policy.
        let stored =
            stored_row_for_credential(user_id, config.rp_id(), &credential, verified_canonical);
        let reconstructed = credential_from_stored_passkey(&stored, config.rp_id()).unwrap();
        let (auth_opts, auth_state) = config.start_authentication(vec![reconstructed]).unwrap();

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

    #[test]
    fn rs256_4096_bit_modulus_round_trips_storage_and_assertion() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let user_id = Uuid::new_v4();

        // The pinned verifier's registration parser only accepts 256-byte
        // moduli, so a 4096-bit key cannot enroll through a ceremony. The
        // canonicalization envelope, storage round-trip, and assertion
        // verification must still handle it.
        let mut authenticator =
            SoftwareAuthenticator::new_rsa(4096, config.rp_id(), "http://localhost:5173");
        let (creation_opts, reg_state) = config
            .start_registration(user_id, "alice@example.com", "Alice", Vec::new())
            .unwrap();
        assert!(config
            .finish_registration(
                &authenticator.registration_response(&creation_opts),
                &reg_state,
            )
            .is_err());

        let key = authenticator.expected_cose_key();
        let canonical = canonical_public_key_bytes(&key).unwrap();
        // The 4096-bit RSA modulus is the largest key the envelope stores;
        // its canonical encoding must land exactly on the storage bound.
        assert_eq!(canonical.len(), MAX_CANONICAL_PUBLIC_KEY_BYTES);
        let now = chrono::Utc::now();
        let stored = UserPasskey {
            id: Uuid::new_v4(),
            project_id: 1,
            user_id,
            rp_id: config.rp_id().to_owned(),
            credential_id: authenticator.credential_id.clone(),
            cose_alg: "rs256".to_owned(),
            public_key_data: canonical,
            sign_count: 0,
            transports: Vec::new(),
            backup_eligible: false,
            backup_state: false,
            label: "Test key".to_owned(),
            created_at: now,
            updated_at: now,
            last_used_at: None,
        };
        let reconstructed = credential_from_stored_passkey(&stored, config.rp_id()).unwrap();
        let (auth_opts, auth_state) = config.start_authentication(vec![reconstructed]).unwrap();

        authenticator.backup_eligible = false;
        authenticator.sign_count = 1;
        let assertion = authenticator.assertion_response(&auth_opts, Some(user_id.as_bytes()));
        let auth_result = config
            .finish_authentication(&assertion, &auth_state)
            .unwrap();
        assert_eq!(auth_result.cred_id(), &stored.credential_id);
    }

    #[test]
    fn short_leading_zero_coordinate_enrolls_reloads_and_asserts() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let user_id = Uuid::new_v4();

        // Fixed P-256 test key (k = 0x17b times the generator) whose x
        // coordinate is below 2^248, so its minimal big-endian encoding is
        // 31 bytes. A real authenticator can produce such a key, so the
        // whole ceremony must keep working with it.
        let private_scalar: [u8; 32] =
            hex::decode("000000000000000000000000000000000000000000000000000000000000017b")
                .unwrap()
                .try_into()
                .unwrap();
        let public_point: [u8; 65] = hex::decode(
            "04\
             005543894af3d00ed7d740abdbd75c96b06877b787db5f70eea78b90a8d7c00a\
             bb4c85a3d8ea29efaafa24406912dd84d5b14dc32bf656ef6c6bd58a5d943f92",
        )
        .unwrap()
        .try_into()
        .unwrap();
        let mut authenticator = SoftwareAuthenticator::new_fixed_p256(
            &private_scalar,
            &public_point,
            config.rp_id(),
            "http://localhost:5173",
        );

        let (creation_opts, reg_state) = config
            .start_registration(user_id, "alice@example.com", "Alice", Vec::new())
            .unwrap();
        let credential = config
            .finish_registration(
                &authenticator.registration_response(&creation_opts),
                &reg_state,
            )
            .unwrap();
        assert_eq!(credential.cred_id, authenticator.credential_id);

        let verified_canonical = canonical_public_key_bytes(&credential.cred).unwrap();
        assert_eq!(
            verified_canonical,
            canonical_public_key_bytes(&authenticator.expected_cose_key()).unwrap()
        );

        let stored =
            stored_row_for_credential(user_id, config.rp_id(), &credential, verified_canonical);
        let reconstructed = credential_from_stored_passkey(&stored, config.rp_id()).unwrap();
        let (auth_opts, auth_state) = config.start_authentication(vec![reconstructed]).unwrap();

        authenticator.sign_count = 1;
        let assertion = authenticator.assertion_response(&auth_opts, Some(user_id.as_bytes()));
        let auth_result = config
            .finish_authentication(&assertion, &auth_state)
            .unwrap();
        assert_eq!(auth_result.cred_id(), &authenticator.credential_id);
    }

    #[test]
    fn canonicalization_normalizes_coordinate_widths() {
        // Excess leading zero bytes are stripped: prepending one to each
        // coordinate of a real key leaves the canonical encoding unchanged.
        let key = real_ec2_key(SoftwareCurve::P256);
        let base = canonical_public_key_bytes(&key).unwrap();
        let (x, y) = ec2_coordinates(&key);
        let with_excess_zeros = with_ec2_coordinates(
            &key,
            [vec![0], x.clone()].concat(),
            [vec![0], y.clone()].concat(),
        );
        assert_eq!(
            canonical_public_key_bytes(&with_excess_zeros).unwrap(),
            base
        );

        // A coordinate wider than the field cannot be normalized.
        let oversized = with_ec2_coordinates(&key, [vec![0x01], x].concat(), y);
        assert!(matches!(
            canonical_public_key_bytes(&oversized),
            Err(PasskeyError::InvalidPublicKey)
        ));

        // A short coordinate is left-padded: the fixed short-x key encodes
        // identically whether x arrives as 31 or 32 bytes.
        let x_short =
            hex::decode("5543894af3d00ed7d740abdbd75c96b06877b787db5f70eea78b90a8d7c00a").unwrap();
        let x_full =
            hex::decode("005543894af3d00ed7d740abdbd75c96b06877b787db5f70eea78b90a8d7c00a")
                .unwrap();
        let y = hex::decode("bb4c85a3d8ea29efaafa24406912dd84d5b14dc32bf656ef6c6bd58a5d943f92")
            .unwrap();
        let short = COSEKey {
            type_: COSEAlgorithm::ES256,
            key: COSEKeyType::EC_EC2(COSEEC2Key {
                curve: ECDSACurve::SECP256R1,
                x: x_short,
                y: y.clone(),
            }),
        };
        let full = COSEKey {
            type_: COSEAlgorithm::ES256,
            key: COSEKeyType::EC_EC2(COSEEC2Key {
                curve: ECDSACurve::SECP256R1,
                x: x_full,
                y,
            }),
        };
        assert_eq!(
            canonical_public_key_bytes(&short).unwrap(),
            canonical_public_key_bytes(&full).unwrap()
        );
    }

    #[test]
    fn canonicalization_rejects_off_curve_and_malformed_keys() {
        // A mutated coordinate no longer describes a point on the curve.
        let key = real_ec2_key(SoftwareCurve::P256);
        let (x, y) = ec2_coordinates(&key);
        let mut flipped = y;
        flipped[0] ^= 0xFF;
        let off_curve = with_ec2_coordinates(&key, x, flipped);
        assert!(matches!(
            canonical_public_key_bytes(&off_curve),
            Err(PasskeyError::InvalidPublicKey)
        ));

        // Empty coordinates normalize to zero, which is not on the curve.
        let empty = COSEKey {
            type_: COSEAlgorithm::ES256,
            key: COSEKeyType::EC_EC2(COSEEC2Key {
                curve: ECDSACurve::SECP256R1,
                x: Vec::new(),
                y: Vec::new(),
            }),
        };
        assert!(matches!(
            canonical_public_key_bytes(&empty),
            Err(PasskeyError::InvalidPublicKey)
        ));
    }

    #[test]
    fn canonicalization_rejects_weak_oversized_and_malformed_rsa_parameters() {
        let key = real_rsa_key(2048);
        let base = canonical_public_key_bytes(&key).unwrap();
        let (n, e) = match &key.key {
            COSEKeyType::RSA(rsa) => (rsa.n.clone(), rsa.e),
            _ => panic!("expected an RSA key"),
        };

        // A zero-padded modulus canonicalizes to the same minimal bytes.
        let zero_padded = with_rsa_parameters(&key, [vec![0], n.clone()].concat(), e);
        assert_eq!(canonical_public_key_bytes(&zero_padded).unwrap(), base);

        // A 256-byte modulus with a leading zero byte is weaker than 2048
        // bits once the padding is stripped.
        let weak = with_rsa_parameters(&key, [vec![0], n[..255].to_vec()].concat(), e);
        assert!(matches!(
            canonical_public_key_bytes(&weak),
            Err(PasskeyError::InvalidPublicKey)
        ));

        // Moduli beyond 4096 bits are outside the storage envelope.
        let oversized_key = real_rsa_key(4096);
        let (oversized_n, oversized_e) = match &oversized_key.key {
            COSEKeyType::RSA(rsa) => (rsa.n.clone(), rsa.e),
            _ => panic!("expected an RSA key"),
        };
        let oversized = with_rsa_parameters(
            &oversized_key,
            [vec![0x01], oversized_n].concat(),
            oversized_e,
        );
        assert!(matches!(
            canonical_public_key_bytes(&oversized),
            Err(PasskeyError::InvalidPublicKey)
        ));

        // Even moduli are rejected by `rsa::PublicKey::new`.
        let mut even_n = n.clone();
        *even_n.last_mut().unwrap() = 0xFE;
        let even_modulus = with_rsa_parameters(&key, even_n, e);
        assert!(matches!(
            canonical_public_key_bytes(&even_modulus),
            Err(PasskeyError::InvalidPublicKey)
        ));

        // Zero, even, and too-small exponents are rejected.
        for exponent in [[0, 0, 0], [0, 0, 2], [0, 0, 1]] {
            let bad_exponent = with_rsa_parameters(&key, n.clone(), exponent);
            assert!(
                matches!(
                    canonical_public_key_bytes(&bad_exponent),
                    Err(PasskeyError::InvalidPublicKey)
                ),
                "exponent {exponent:?} must be rejected"
            );
        }

        let empty_modulus = with_rsa_parameters(&key, Vec::new(), e);
        assert!(matches!(
            canonical_public_key_bytes(&empty_modulus),
            Err(PasskeyError::InvalidPublicKey)
        ));
    }

    #[test]
    fn registration_rejects_empty_and_oversized_credential_ids() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let user_id = Uuid::new_v4();
        let (creation_opts, reg_state) = config
            .start_registration(user_id, "alice@example.com", "Alice", Vec::new())
            .unwrap();

        // The pinned verifier's attestation parser accepts an empty
        // credential ID; the persistence bound must reject it.
        let mut empty_id = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        empty_id.credential_id = Vec::new();
        assert!(matches!(
            config.finish_registration(&empty_id.registration_response(&creation_opts), &reg_state),
            Err(PasskeyError::InvalidCredentialId)
        ));

        // ...and accepts IDs up to 4096 bytes; the persistence bound is 1023.
        let mut oversized_id = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        oversized_id.credential_id = vec![0x42; MAX_CREDENTIAL_ID_BYTES + 1];
        assert!(matches!(
            config.finish_registration(
                &oversized_id.registration_response(&creation_opts),
                &reg_state
            ),
            Err(PasskeyError::InvalidCredentialId)
        ));

        // The bound itself enrolls cleanly.
        let mut maximal_id = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        maximal_id.credential_id = vec![0x42; MAX_CREDENTIAL_ID_BYTES];
        assert!(config
            .finish_registration(
                &maximal_id.registration_response(&creation_opts),
                &reg_state
            )
            .is_ok());
    }

    #[test]
    fn reload_rejects_out_of_bounds_credential_ids() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let (_, credential) = enroll_real_credential(&config);
        let mut stored = stored_row_for_credential(
            Uuid::new_v4(),
            config.rp_id(),
            &credential,
            canonical_public_key_bytes(&credential.cred).unwrap(),
        );

        stored.credential_id = vec![0x42; MAX_CREDENTIAL_ID_BYTES + 1];
        assert!(matches!(
            credential_from_stored_passkey(&stored, config.rp_id()),
            Err(PasskeyError::InvalidStoredCredential)
        ));

        stored.credential_id = Vec::new();
        assert!(matches!(
            credential_from_stored_passkey(&stored, config.rp_id()),
            Err(PasskeyError::InvalidStoredCredential)
        ));
    }

    /// Enroll a real P-256 key, returning the authenticator that holds the
    /// matching private key alongside the verified credential.
    fn enroll_real_credential(config: &WebAuthnConfig) -> (SoftwareAuthenticator, Credential) {
        let (creation_opts, reg_state) = config
            .start_registration(Uuid::new_v4(), "alice@example.com", "Alice", Vec::new())
            .unwrap();
        let authenticator = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        let credential = config
            .finish_registration(
                &authenticator.registration_response(&creation_opts),
                &reg_state,
            )
            .unwrap();
        (authenticator, credential)
    }

    #[test]
    fn registration_rejects_cross_origin_and_top_origin_client_data() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let user_id = Uuid::new_v4();
        let (creation_opts, reg_state) = config
            .start_registration(user_id, "alice@example.com", "Alice", Vec::new())
            .unwrap();

        let mut cross_origin = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        cross_origin.cross_origin = true;
        assert!(matches!(
            config.finish_registration(
                &cross_origin.registration_response(&creation_opts),
                &reg_state
            ),
            Err(PasskeyError::NonTopLevelClientData)
        ));

        // `topOrigin` is unexpected even for a same-origin top-level call.
        let mut framed = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        framed.top_origin = Some("http://localhost:5173");
        assert!(matches!(
            config.finish_registration(&framed.registration_response(&creation_opts), &reg_state),
            Err(PasskeyError::NonTopLevelClientData)
        ));

        // A same-origin top-level call still enrolls.
        let top_level = SoftwareAuthenticator::new(
            SoftwareCurve::P256,
            config.rp_id(),
            "http://localhost:5173",
        );
        assert!(config
            .finish_registration(&top_level.registration_response(&creation_opts), &reg_state)
            .is_ok());
    }

    #[test]
    fn assertion_rejects_cross_origin_and_top_origin_client_data() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let (mut authenticator, credential) = enroll_real_credential(&config);
        let stored = stored_row_for_credential(
            Uuid::new_v4(),
            config.rp_id(),
            &credential,
            canonical_public_key_bytes(&credential.cred).unwrap(),
        );
        let reconstructed = credential_from_stored_passkey(&stored, config.rp_id()).unwrap();
        let (auth_opts, auth_state) = config.start_authentication(vec![reconstructed]).unwrap();

        authenticator.sign_count = 1;
        authenticator.cross_origin = true;
        assert!(matches!(
            config.finish_authentication(
                &authenticator.assertion_response(&auth_opts, None),
                &auth_state
            ),
            Err(PasskeyError::NonTopLevelClientData)
        ));

        authenticator.cross_origin = false;
        authenticator.top_origin = Some("http://localhost:5173");
        assert!(matches!(
            config.finish_authentication(
                &authenticator.assertion_response(&auth_opts, None),
                &auth_state
            ),
            Err(PasskeyError::NonTopLevelClientData)
        ));

        // A same-origin top-level assertion still verifies.
        authenticator.top_origin = None;
        assert!(config
            .finish_authentication(
                &authenticator.assertion_response(&auth_opts, None),
                &auth_state
            )
            .is_ok());
    }

    #[test]
    fn top_level_client_data_check_only_inspects_framing_fields() {
        // Cross-origin framing is rejected wherever it appears.
        assert!(matches!(
            require_top_level_client_data(br#"{"crossOrigin": true}"#),
            Err(PasskeyError::NonTopLevelClientData)
        ));
        assert!(matches!(
            require_top_level_client_data(br#"{"topOrigin": "https://parent.example"}"#),
            Err(PasskeyError::NonTopLevelClientData)
        ));
        // A present-but-null `topOrigin` field is still unexpected.
        assert!(matches!(
            require_top_level_client_data(br#"{"topOrigin": null}"#),
            Err(PasskeyError::NonTopLevelClientData)
        ));

        // Same-origin top-level client data passes.
        assert!(require_top_level_client_data(br#"{"crossOrigin": false}"#).is_ok());
        assert!(require_top_level_client_data(br#"{}"#).is_ok());

        // Anything the verifier itself rejects is not this check's job:
        // malformed JSON, non-object JSON, and mistyped fields pass through.
        assert!(require_top_level_client_data(b"not json").is_ok());
        assert!(require_top_level_client_data(br#"[1, 2, 3]"#).is_ok());
        assert!(require_top_level_client_data(br#"{"crossOrigin": "yes"}"#).is_ok());
    }

    const TEST_CALLER_SESSION: Uuid = Uuid::from_u128(0xABCD_0001);
    const OTHER_CALLER_SESSION: Uuid = Uuid::from_u128(0xABCD_0002);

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
            caller_session_id: TEST_CALLER_SESSION,
            mode: RegistrationMode::First,
            label: "SecretLabel".to_owned(),
            expected_email: Some("alice-secret-email@example.com".to_owned()),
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
            .consume_at(
                &first_id,
                s1,
                Some(alice),
                Some(TEST_CALLER_SESSION),
                ChallengeKind::Registration,
                now
            )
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

        // Wrong transport session, wrong user, wrong caller session, or wrong
        // kind does not consume the legitimate challenge.
        assert!(store
            .consume_at(
                &replaced_id,
                s2,
                Some(alice),
                Some(TEST_CALLER_SESSION),
                ChallengeKind::Registration,
                now
            )
            .is_none());
        assert!(store
            .consume_at(
                &replaced_id,
                s1,
                Some(bob),
                Some(TEST_CALLER_SESSION),
                ChallengeKind::Registration,
                now
            )
            .is_none());
        assert!(store
            .consume_at(
                &replaced_id,
                s1,
                Some(alice),
                Some(OTHER_CALLER_SESSION),
                ChallengeKind::Registration,
                now
            )
            .is_none());
        assert!(store
            .consume_at(
                &replaced_id,
                s1,
                Some(alice),
                None,
                ChallengeKind::Login,
                now
            )
            .is_none());

        // Legitimate owner consumes once; replay fails.
        assert!(store
            .consume_at(
                &replaced_id,
                s1,
                Some(alice),
                Some(TEST_CALLER_SESSION),
                ChallengeKind::Registration,
                now + ttl - Duration::from_millis(1)
            )
            .is_some());
        assert!(store
            .consume_at(
                &replaced_id,
                s1,
                Some(alice),
                Some(TEST_CALLER_SESSION),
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
        assert!(!payload_debug.contains("alice-secret-email@example.com"));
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
            caller_session_id: TEST_CALLER_SESSION,
            action,
            passkey_id,
            credential_lookup_hash: [0x5Au8; 32],
            expected_email: Some("grant-secret-email@example.com".to_owned()),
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
            .consume_at(
                &first_token,
                s1,
                alice,
                TEST_CALLER_SESSION,
                StepUpAction::RegisterPasskey,
                now
            )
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

        // Wrong transport session, wrong user, wrong caller session, or wrong
        // action is rejected without consuming the legitimate owner's grant.
        assert!(store
            .consume_at(
                &active_token,
                s2,
                alice,
                TEST_CALLER_SESSION,
                StepUpAction::DeletePasskey,
                now
            )
            .is_none());
        assert!(store
            .consume_at(
                &active_token,
                s1,
                bob,
                TEST_CALLER_SESSION,
                StepUpAction::DeletePasskey,
                now
            )
            .is_none());
        assert!(store
            .consume_at(
                &active_token,
                s1,
                alice,
                OTHER_CALLER_SESSION,
                StepUpAction::DeletePasskey,
                now
            )
            .is_none());
        assert!(store
            .consume_at(
                &active_token,
                s1,
                alice,
                TEST_CALLER_SESSION,
                StepUpAction::RegisterPasskey,
                now
            )
            .is_none());

        // Legitimate owner consumes once just before TTL; replay fails.
        let consumed = store
            .consume_at(
                &active_token,
                s1,
                alice,
                TEST_CALLER_SESSION,
                StepUpAction::DeletePasskey,
                now + ttl - Duration::from_millis(1),
            )
            .expect("matching owner should consume grant");
        assert_eq!(consumed.user_id, alice);
        assert_eq!(consumed.caller_session_id, TEST_CALLER_SESSION);
        assert_eq!(consumed.passkey_id, pk_alice);
        assert_eq!(consumed.action, StepUpAction::DeletePasskey);
        assert_eq!(consumed.verified_password_verifier.as_str(), "v2");
        assert!(store
            .consume_at(
                &active_token,
                s1,
                alice,
                TEST_CALLER_SESSION,
                StepUpAction::DeletePasskey,
                now
            )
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
            caller_session_id: TEST_CALLER_SESSION,
            action: StepUpAction::DeletePasskey,
            expected_email: Some("pending-step-up-email@example.com".to_owned()),
            verified_password_verifier: Zeroizing::new(secret_verifier.to_owned()),
            expected_password_enc: b"pending-step-up-enc-secret".to_vec(),
            authentication_state: auth_state,
            verified_public_keys: HashMap::new(),
        }));
        let pending_debug = format!("{pending:?}");
        assert!(!pending_debug.contains(secret_verifier));
        assert!(!pending_debug.contains("pending-step-up-email@example.com"));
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
        assert!(!grant_debug.contains("grant-secret-email@example.com"));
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

    fn dummy_login_challenge(
        config: &WebAuthnConfig,
        user_id: Uuid,
        verifier: &str,
    ) -> PendingPasskeyChallenge {
        let (_, credential) = enroll_real_credential(config);
        let (_, authentication_state) = config.start_authentication(vec![credential]).unwrap();
        PendingPasskeyChallenge::Login(Box::new(PendingLoginChallenge {
            user_id,
            project_id: 1,
            verified_password_verifier: Zeroizing::new(verifier.to_owned()),
            expected_password_enc: b"login-pw-enc-secret".to_vec(),
            authentication_state,
            verified_public_keys: HashMap::new(),
        }))
    }

    fn dummy_step_up_challenge(
        config: &WebAuthnConfig,
        user_id: Uuid,
        verifier: &str,
    ) -> PendingPasskeyChallenge {
        let (_, credential) = enroll_real_credential(config);
        let (_, authentication_state) = config.start_authentication(vec![credential]).unwrap();
        PendingPasskeyChallenge::StepUp(Box::new(PendingStepUpChallenge {
            user_id,
            project_id: 1,
            caller_session_id: TEST_CALLER_SESSION,
            action: StepUpAction::ChangePassword,
            expected_email: Some("step-up-secret-email@example.com".to_owned()),
            verified_password_verifier: Zeroizing::new(verifier.to_owned()),
            expected_password_enc: b"step-up-pw-enc-secret".to_vec(),
            authentication_state,
            verified_public_keys: HashMap::new(),
        }))
    }

    #[test]
    fn login_challenges_cannot_fill_one_users_authenticated_capacity() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let store = PasskeyChallengeStore::with_limits(Duration::from_secs(300), 2, 100);
        let now = Instant::now();
        let alice = Uuid::new_v4();

        for session_byte in [1u8, 2] {
            let session = SessionId::from_bytes([session_byte; 16]);
            store
                .insert_at(session, dummy_login_challenge(&config, alice, "login"), now)
                .unwrap();
        }
        let third_login = store.insert_at(
            SessionId::from_bytes([3u8; 16]),
            dummy_login_challenge(&config, alice, "login"),
            now,
        );
        assert_eq!(third_login, Err(ChallengeStoreError::UserCapacityReached));

        let step_up_session = SessionId::from_bytes([4u8; 16]);
        let step_up_id = store
            .insert_at(
                step_up_session,
                dummy_step_up_challenge(&config, alice, "step-up"),
                now,
            )
            .unwrap();
        store
            .insert_at(
                SessionId::from_bytes([5u8; 16]),
                dummy_registration_challenge(&config, alice, "register"),
                now,
            )
            .unwrap();
        assert!(store
            .consume_at(
                &step_up_id,
                step_up_session,
                Some(alice),
                Some(TEST_CALLER_SESSION),
                ChallengeKind::StepUp,
                now
            )
            .is_some());
    }

    #[test]
    fn login_challenges_across_accounts_cannot_fill_global_authenticated_capacity() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let store = PasskeyChallengeStore::with_limits(Duration::from_secs(300), 8, 3);
        let now = Instant::now();

        for session_byte in [1u8, 2, 3] {
            let session = SessionId::from_bytes([session_byte; 16]);
            let synthetic_account = Uuid::new_v4();
            store
                .insert_at(
                    session,
                    dummy_login_challenge(&config, synthetic_account, "login"),
                    now,
                )
                .unwrap();
        }
        let overflow_login = store.insert_at(
            SessionId::from_bytes([4u8; 16]),
            dummy_login_challenge(&config, Uuid::new_v4(), "login"),
            now,
        );
        assert_eq!(
            overflow_login,
            Err(ChallengeStoreError::GlobalCapacityReached)
        );

        let owner = Uuid::new_v4();
        store
            .insert_at(
                SessionId::from_bytes([5u8; 16]),
                dummy_step_up_challenge(&config, owner, "step-up"),
                now,
            )
            .unwrap();
        store
            .insert_at(
                SessionId::from_bytes([6u8; 16]),
                dummy_registration_challenge(&config, owner, "register"),
                now,
            )
            .unwrap();
        assert_eq!(store.len_at(now), 5);
    }

    #[test]
    fn refused_challenge_insert_keeps_the_sessions_pending_challenge() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let store = PasskeyChallengeStore::with_limits(Duration::from_secs(300), 1, 100);
        let now = Instant::now();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let shared_session = SessionId::from_bytes([1u8; 16]);

        let alice_id = store
            .insert_at(
                shared_session,
                dummy_login_challenge(&config, alice, "alice"),
                now,
            )
            .unwrap();
        store
            .insert_at(
                SessionId::from_bytes([2u8; 16]),
                dummy_login_challenge(&config, bob, "bob"),
                now,
            )
            .unwrap();

        let bob_over_cap = store.insert_at(
            shared_session,
            dummy_login_challenge(&config, bob, "bob again"),
            now,
        );
        assert_eq!(bob_over_cap, Err(ChallengeStoreError::UserCapacityReached));
        assert!(store
            .consume_at(
                &alice_id,
                shared_session,
                None,
                None,
                ChallengeKind::Login,
                now
            )
            .is_some());
    }

    #[test]
    fn refused_challenge_insert_at_global_capacity_keeps_the_sessions_pending_challenge() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let store = PasskeyChallengeStore::with_limits(Duration::from_secs(300), 8, 1);
        let now = Instant::now();
        let alice = Uuid::new_v4();
        let shared_session = SessionId::from_bytes([1u8; 16]);

        let alice_id = store
            .insert_at(
                shared_session,
                dummy_step_up_challenge(&config, alice, "alice"),
                now,
            )
            .unwrap();
        // The login insert would replace Alice's step-up challenge, but that
        // frees nothing in the (full) login pool.
        store
            .insert_at(
                SessionId::from_bytes([2u8; 16]),
                dummy_login_challenge(&config, Uuid::new_v4(), "other"),
                now,
            )
            .unwrap();
        let over_global_cap = store.insert_at(
            shared_session,
            dummy_login_challenge(&config, Uuid::new_v4(), "another"),
            now,
        );
        assert_eq!(
            over_global_cap,
            Err(ChallengeStoreError::GlobalCapacityReached)
        );
        assert!(store
            .consume_at(
                &alice_id,
                shared_session,
                Some(alice),
                Some(TEST_CALLER_SESSION),
                ChallengeKind::StepUp,
                now
            )
            .is_some());
    }

    #[test]
    fn login_challenge_account_reads_without_consuming() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let ttl = Duration::from_secs(300);
        let t0 = Instant::now();
        let clock_now = Arc::new(Mutex::new(t0));
        let clock = {
            let clock_now = clock_now.clone();
            Arc::new(move || *clock_now.lock().unwrap())
        };
        let store = PasskeyChallengeStore::with_limits_and_clock(ttl, 8, 100, clock);
        let alice = Uuid::new_v4();
        let session = SessionId::from_bytes([1u8; 16]);
        let other_session = SessionId::from_bytes([2u8; 16]);

        let login_id = store
            .insert(session, dummy_login_challenge(&config, alice, "login"))
            .unwrap();
        let step_up_id = store
            .insert(
                other_session,
                dummy_step_up_challenge(&config, alice, "step-up"),
            )
            .unwrap();

        assert_eq!(
            store.login_challenge_account(&login_id, session),
            Some(alice)
        );
        assert_eq!(
            store.login_challenge_account(&login_id, other_session),
            None
        );
        assert_eq!(
            store.login_challenge_account(&step_up_id, other_session),
            None
        );
        assert!(store.consume_login(&login_id, session).is_some());
        assert_eq!(store.login_challenge_account(&login_id, session), None);

        let expiring_id = store
            .insert(session, dummy_login_challenge(&config, alice, "login"))
            .unwrap();
        *clock_now.lock().unwrap() = t0 + ttl;
        assert_eq!(store.login_challenge_account(&expiring_id, session), None);
    }

    #[test]
    fn refused_step_up_grant_insert_keeps_the_sessions_pending_grant() {
        let store = StepUpGrantStore::with_limits(Duration::from_secs(120), 1, 100);
        let now = Instant::now();
        let alice = Uuid::new_v4();
        let bob = Uuid::new_v4();
        let passkey_id = Uuid::new_v4();
        let shared_session = SessionId::from_bytes([1u8; 16]);
        let action = StepUpAction::ChangePassword;

        let alice_token = store
            .insert_at(
                shared_session,
                dummy_step_up_grant(alice, action, passkey_id, "alice"),
                now,
            )
            .unwrap();
        store
            .insert_at(
                SessionId::from_bytes([2u8; 16]),
                dummy_step_up_grant(bob, action, passkey_id, "bob"),
                now,
            )
            .unwrap();

        let bob_over_cap = store.insert_at(
            shared_session,
            dummy_step_up_grant(bob, action, passkey_id, "bob again"),
            now,
        );
        assert_eq!(bob_over_cap, Err(StepUpGrantError::UserCapacityReached));
        assert!(store
            .consume_at(
                &alice_token,
                shared_session,
                alice,
                TEST_CALLER_SESSION,
                action,
                now
            )
            .is_some());
    }

    #[test]
    fn challenge_store_rejects_expired_entries_immediately_before_lazy_purge() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let ttl = Duration::from_secs(300);
        let user_id = Uuid::new_v4();
        let session_id = SessionId::from_bytes([21u8; 16]);
        let t0 = Instant::now();

        let cases: [(&str, ChallengeKind, Option<Uuid>, Option<Uuid>); 3] = [
            (
                "registration",
                ChallengeKind::Registration,
                Some(user_id),
                Some(TEST_CALLER_SESSION),
            ),
            ("login", ChallengeKind::Login, None, None),
            (
                "step_up",
                ChallengeKind::StepUp,
                Some(user_id),
                Some(TEST_CALLER_SESSION),
            ),
        ];

        for (label, kind, expected_user, expected_caller_session) in cases {
            let build_payload = |tag: &str| match kind {
                ChallengeKind::Registration => dummy_registration_challenge(&config, user_id, tag),
                ChallengeKind::Login => dummy_login_challenge(&config, user_id, tag),
                ChallengeKind::StepUp => dummy_step_up_challenge(&config, user_id, tag),
            };

            // Exact expiry boundary (`t0 + ttl`) must fail immediately while
            // the expired entry is still present in the unpurged map.
            let store = PasskeyChallengeStore::with_limits(ttl, 1, 1);
            let id = store
                .insert_at(session_id, build_payload("at-expiry"), t0)
                .unwrap();
            assert_eq!(store.raw_len(), 1, "{label}: entry should be stored");
            assert!(
                store
                    .consume_at(
                        &id,
                        session_id,
                        expected_user,
                        expected_caller_session,
                        kind,
                        t0 + ttl
                    )
                    .is_none(),
                "{label}: challenge at exact expiry boundary must be rejected immediately"
            );
            assert_eq!(
                store.raw_len(),
                0,
                "{label}: rejected consume should purge expired entry"
            );

            // Past expiry (`t0 + ttl + 1s`) must also fail immediately before
            // any prior purge runs.
            let past_id = store
                .insert_at(session_id, build_payload("past-expiry"), t0)
                .unwrap();
            assert_eq!(store.raw_len(), 1);
            assert!(
                store
                    .consume_at(
                        &past_id,
                        session_id,
                        expected_user,
                        expected_caller_session,
                        kind,
                        t0 + ttl + Duration::from_secs(1)
                    )
                    .is_none(),
                "{label}: challenge past expiry must be rejected immediately"
            );
            assert_eq!(store.raw_len(), 0);

            // Just before expiry (`t0 + ttl - 1ms`) remains valid once.
            let valid_id = store
                .insert_at(session_id, build_payload("before-expiry"), t0)
                .unwrap();
            assert!(
                store
                    .consume_at(
                        &valid_id,
                        session_id,
                        expected_user,
                        expected_caller_session,
                        kind,
                        t0 + ttl - Duration::from_millis(1)
                    )
                    .is_some(),
                "{label}: challenge before expiry should remain consumable"
            );
            assert_eq!(store.raw_len(), 0);

            // An unpurged expired entry occupying the only slot must not block
            // a fresh insert once the clock reaches `t0 + ttl`.
            let _stale_id = store
                .insert_at(session_id, build_payload("stale-slot"), t0)
                .unwrap();
            let other_session = SessionId::from_bytes([22u8; 16]);
            assert_eq!(store.raw_len(), 1);
            assert!(
                store
                    .insert_at(other_session, build_payload("fresh-slot"), t0 + ttl)
                    .is_ok(),
                "{label}: expired entry must be lazily purged before capacity checks"
            );
            assert_eq!(store.raw_len(), 1);
        }
    }

    #[test]
    fn step_up_grant_store_rejects_expired_entries_immediately_before_lazy_purge() {
        let ttl = Duration::from_secs(120);
        let user_id = Uuid::new_v4();
        let passkey_id = Uuid::new_v4();
        let session_id = SessionId::from_bytes([31u8; 16]);
        let other_session = SessionId::from_bytes([32u8; 16]);
        let t0 = Instant::now();

        let store = StepUpGrantStore::with_limits(ttl, 1, 1);

        // Exact expiry boundary (`t0 + ttl`) fails immediately while the entry
        // is still physically in the map (no prior purge has run).
        let token = store
            .insert_at(
                session_id,
                dummy_step_up_grant(user_id, StepUpAction::ChangePassword, passkey_id, "v-exp"),
                t0,
            )
            .unwrap();
        assert_eq!(store.raw_len(), 1);
        assert!(store
            .consume_at(
                &token,
                session_id,
                user_id,
                TEST_CALLER_SESSION,
                StepUpAction::ChangePassword,
                t0 + ttl
            )
            .is_none());
        assert_eq!(store.raw_len(), 0);

        // Past expiry (`t0 + ttl + 1s`) fails immediately before any prior purge.
        let past_token = store
            .insert_at(
                session_id,
                dummy_step_up_grant(user_id, StepUpAction::DeletePasskey, passkey_id, "v-past"),
                t0,
            )
            .unwrap();
        assert_eq!(store.raw_len(), 1);
        assert!(store
            .consume_at(
                &past_token,
                session_id,
                user_id,
                TEST_CALLER_SESSION,
                StepUpAction::DeletePasskey,
                t0 + ttl + Duration::from_secs(1)
            )
            .is_none());
        assert_eq!(store.raw_len(), 0);

        // Just before expiry (`t0 + ttl - 1ms`) succeeds once and drops the grant.
        let valid_token = store
            .insert_at(
                session_id,
                dummy_step_up_grant(user_id, StepUpAction::RecoveryEnroll, passkey_id, "v-ok"),
                t0,
            )
            .unwrap();
        assert!(store
            .consume_at(
                &valid_token,
                session_id,
                user_id,
                TEST_CALLER_SESSION,
                StepUpAction::RecoveryEnroll,
                t0 + ttl - Duration::from_millis(1)
            )
            .is_some());
        assert_eq!(store.raw_len(), 0);

        // An unpurged expired grant occupying the single slot must not block a
        // new grant once the clock reaches `t0 + ttl`.
        let _stale_token = store
            .insert_at(
                session_id,
                dummy_step_up_grant(user_id, StepUpAction::RecoveryRotate, passkey_id, "v-stale"),
                t0,
            )
            .unwrap();
        assert_eq!(store.raw_len(), 1);
        assert!(store
            .insert_at(
                other_session,
                dummy_step_up_grant(user_id, StepUpAction::RecoveryDisable, passkey_id, "v-new"),
                t0 + ttl,
            )
            .is_ok());
        assert_eq!(store.raw_len(), 1);
    }

    struct ControlledClock {
        origin: Instant,
        offset_ms: std::sync::atomic::AtomicU64,
        lock_held: std::sync::atomic::AtomicBool,
        read_while_lock_held: std::sync::atomic::AtomicBool,
    }

    impl ControlledClock {
        fn new(origin: Instant) -> Arc<Self> {
            Arc::new(Self {
                origin,
                offset_ms: std::sync::atomic::AtomicU64::new(0),
                lock_held: std::sync::atomic::AtomicBool::new(false),
                read_while_lock_held: std::sync::atomic::AtomicBool::new(false),
            })
        }

        fn set_offset(&self, offset: Duration) {
            let millis = u64::try_from(offset.as_millis()).expect("test offset must fit in u64");
            self.offset_ms
                .store(millis, std::sync::atomic::Ordering::SeqCst);
        }

        fn set_lock_held(&self, held: bool) {
            self.lock_held
                .store(held, std::sync::atomic::Ordering::SeqCst);
        }

        fn was_read_while_lock_held(&self) -> bool {
            self.read_while_lock_held
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        fn clock(self: &Arc<Self>) -> Clock {
            let this = Arc::clone(self);
            Arc::new(move || {
                if this.lock_held.load(std::sync::atomic::Ordering::SeqCst) {
                    this.read_while_lock_held
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                let millis = this.offset_ms.load(std::sync::atomic::Ordering::SeqCst);
                this.origin + Duration::from_millis(millis)
            })
        }
    }

    /// Meets `barrier` when a consume is about to wait on the store mutex.
    fn meet_at_lock_wait(barrier: &Arc<std::sync::Barrier>) -> LockWaitHook {
        let barrier = Arc::clone(barrier);
        Arc::new(move || {
            barrier.wait();
        })
    }

    #[test]
    fn challenge_store_reads_clock_under_lock_and_rejects_expired_waiter() {
        let config = WebAuthnConfig::from_app_mode(&AppMode::Local, None).unwrap();
        let ttl = Duration::from_secs(300);
        let user_id = Uuid::new_v4();
        let session_id = SessionId::from_bytes([41u8; 16]);

        for kind in [
            ChallengeKind::Registration,
            ChallengeKind::Login,
            ChallengeKind::StepUp,
        ] {
            let build_payload = |tag: &str| match kind {
                ChallengeKind::Registration => dummy_registration_challenge(&config, user_id, tag),
                ChallengeKind::Login => dummy_login_challenge(&config, user_id, tag),
                ChallengeKind::StepUp => dummy_step_up_challenge(&config, user_id, tag),
            };

            let consume_once = move |store: &PasskeyChallengeStore, id: &str| match kind {
                ChallengeKind::Registration => store
                    .consume_registration(id, session_id, user_id, TEST_CALLER_SESSION)
                    .is_some(),
                ChallengeKind::Login => store.consume_login(id, session_id).is_some(),
                ChallengeKind::StepUp => store
                    .consume_step_up(id, session_id, user_id, TEST_CALLER_SESSION)
                    .is_some(),
            };

            // Expired overlap: request begins at TTL - 1s while another caller
            // holds the mutex, and the lock is released at TTL. Reading the
            // clock inside the mutex rejects and purges the expired challenge.
            let clock = ControlledClock::new(Instant::now());
            let store = PasskeyChallengeStore::with_limits_and_clock(ttl, 1, 1, clock.clock());
            let id = store
                .insert(session_id, build_payload("expired-waiter"))
                .unwrap();

            clock.set_offset(ttl - Duration::from_secs(1));
            let guard = store.inner.lock().unwrap();
            clock.set_lock_held(true);

            let barrier = Arc::new(std::sync::Barrier::new(2));
            let mut worker_store = store.clone();
            worker_store.lock_wait_hook = Some(meet_at_lock_wait(&barrier));
            let worker_id = id.clone();
            let handle = std::thread::spawn(move || consume_once(&worker_store, &worker_id));

            // The waiter has done everything it does before taking the mutex.
            barrier.wait();
            clock.set_offset(ttl);
            clock.set_lock_held(false);
            drop(guard);

            let consumed = handle.join().unwrap();
            assert!(
                !consumed,
                "{kind:?}: waiter that entered before TTL must fail once lock releases at TTL"
            );
            assert_eq!(store.raw_len(), 0);
            assert!(
                !clock.was_read_while_lock_held(),
                "{kind:?}: clock must only be evaluated under the store mutex"
            );

            // Pre-expiry control: same overlap with the clock still below TTL
            // when the lock releases must succeed.
            let control_clock = ControlledClock::new(Instant::now());
            let control_store =
                PasskeyChallengeStore::with_limits_and_clock(ttl, 1, 1, control_clock.clock());
            let control_id = control_store
                .insert(session_id, build_payload("valid-waiter"))
                .unwrap();

            control_clock.set_offset(ttl - Duration::from_secs(2));
            let guard = control_store.inner.lock().unwrap();
            control_clock.set_lock_held(true);

            let barrier = Arc::new(std::sync::Barrier::new(2));
            let mut worker_store = control_store.clone();
            worker_store.lock_wait_hook = Some(meet_at_lock_wait(&barrier));
            let worker_id = control_id.clone();
            let handle = std::thread::spawn(move || consume_once(&worker_store, &worker_id));

            // The waiter has done everything it does before taking the mutex.
            barrier.wait();
            control_clock.set_offset(ttl - Duration::from_millis(1));
            control_clock.set_lock_held(false);
            drop(guard);

            let consumed = handle.join().unwrap();
            assert!(
                consumed,
                "{kind:?}: pre-expiry control must succeed when lock releases before TTL"
            );
            assert_eq!(control_store.raw_len(), 0);
            assert!(!control_clock.was_read_while_lock_held());
        }
    }

    #[test]
    fn step_up_grant_store_reads_clock_under_lock_and_rejects_expired_waiter() {
        let ttl = Duration::from_secs(120);
        let user_id = Uuid::new_v4();
        let passkey_id = Uuid::new_v4();
        let session_id = SessionId::from_bytes([51u8; 16]);

        // Expired overlap: waiter starts at TTL - 1s while mutex is held past TTL.
        let clock = ControlledClock::new(Instant::now());
        let store = StepUpGrantStore::with_limits_and_clock(ttl, 1, 1, clock.clock());
        let token = store
            .insert(
                session_id,
                dummy_step_up_grant(
                    user_id,
                    StepUpAction::ChangePassword,
                    passkey_id,
                    "expired-waiter",
                ),
            )
            .unwrap();

        clock.set_offset(ttl - Duration::from_secs(1));
        let guard = store.inner.lock().unwrap();
        clock.set_lock_held(true);

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let mut worker_store = store.clone();
        worker_store.lock_wait_hook = Some(meet_at_lock_wait(&barrier));
        let worker_token = token.clone();
        let handle = std::thread::spawn(move || {
            worker_store
                .consume(
                    &worker_token,
                    session_id,
                    user_id,
                    TEST_CALLER_SESSION,
                    StepUpAction::ChangePassword,
                )
                .is_some()
        });

        // The waiter has done everything it does before taking the mutex.
        barrier.wait();
        clock.set_offset(ttl);
        clock.set_lock_held(false);
        drop(guard);

        let consumed = handle.join().unwrap();
        assert!(!consumed);
        assert_eq!(store.raw_len(), 0);
        assert!(!clock.was_read_while_lock_held());

        // Pre-expiry control: waiter enters at TTL - 2s and lock releases at TTL - 1ms.
        let control_clock = ControlledClock::new(Instant::now());
        let control_store =
            StepUpGrantStore::with_limits_and_clock(ttl, 1, 1, control_clock.clock());
        let control_token = control_store
            .insert(
                session_id,
                dummy_step_up_grant(
                    user_id,
                    StepUpAction::ChangePassword,
                    passkey_id,
                    "valid-waiter",
                ),
            )
            .unwrap();

        control_clock.set_offset(ttl - Duration::from_secs(2));
        let guard = control_store.inner.lock().unwrap();
        control_clock.set_lock_held(true);

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let mut worker_store = control_store.clone();
        worker_store.lock_wait_hook = Some(meet_at_lock_wait(&barrier));
        let worker_token = control_token.clone();
        let handle = std::thread::spawn(move || {
            worker_store
                .consume(
                    &worker_token,
                    session_id,
                    user_id,
                    TEST_CALLER_SESSION,
                    StepUpAction::ChangePassword,
                )
                .is_some()
        });

        // The waiter has done everything it does before taking the mutex.
        barrier.wait();
        control_clock.set_offset(ttl - Duration::from_millis(1));
        control_clock.set_lock_held(false);
        drop(guard);

        let consumed = handle.join().unwrap();
        assert!(consumed);
        assert_eq!(control_store.raw_len(), 0);
        assert!(!control_clock.was_read_while_lock_held());
    }
}
