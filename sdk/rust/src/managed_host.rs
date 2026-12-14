//! Managed-host authentication DTOs, Ed25519 proof-of-possession (PoP) keys,
//! and canonical signing/verification helpers.
//!
//! A managed host authenticates using a short-lived single-use handoff grant
//! minted by a user's controller session (`POST /auth/managed-host/grant`),
//! redeemed once with an Ed25519 proof-of-possession over the exact Transport V2
//! `(session_id, request_id)` (`POST /auth/managed-host/redeem`), and rotated
//! via PoP-bound refresh tokens (`POST /auth/managed-host/refresh`).

use std::{fmt, sync::Arc};

use aws_lc_rs::signature::{self, Ed25519KeyPair, KeyPair, UnparsedPublicKey};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::{Error, Result};

/// Session category string for a managed Maple Work host grant.
pub const MANAGED_HOST_CATEGORY_WORK: &str = "managed_work_host";

/// Proof-of-possession signature algorithm for managed-host authentication.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostProofAlgorithm {
    #[default]
    Ed25519,
}

impl HostProofAlgorithm {
    /// Wire identifier for this proof algorithm.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ed25519 => "ed25519",
        }
    }
}

/// Domain separation prefix for `POST /auth/managed-host/redeem` PoP signatures.
pub const MANAGED_HOST_REDEEM_POP_DOMAIN: &[u8] = b"maple.managed-host.redeem.v1\0";

/// Domain separation prefix for `POST /auth/managed-host/refresh` PoP signatures.
pub const MANAGED_HOST_REFRESH_POP_DOMAIN: &[u8] = b"maple.managed-host.refresh.v1\0";

/// Domain separation prefix for `POST /auth/managed-host/logout` PoP signatures.
pub const MANAGED_HOST_LOGOUT_POP_DOMAIN: &[u8] = b"maple.managed-host.logout.v1\0";

const MAX_MANAGED_HOST_HANDOFF_GRANT_BYTES: usize = 4 * 1024;
const MAX_DEVICE_NAME_BYTES: usize = 128;

/// Little-endian encoding of the Ed25519 prime field modulus `p = 2^255 - 19`.
const ED25519_FIELD_MODULUS_LE: [u8; 32] = [
    0xed, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f,
];

/// Little-endian encoding of the Ed25519 prime subgroup order
/// `L = 2^252 + 27742317777372353535851937790883648493`.
const ED25519_GROUP_ORDER_LE: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

/// Canonical compressed encodings of the 8 small-order (torsion) points on Ed25519.
///
/// Strict verification (`ed25519_dalek::VerifyingKey::verify_strict`) rejects
/// any public key or signature `R` component matching one of these points.
const ED25519_SMALL_ORDER_POINTS: [[u8; 32]; 8] = [
    // (0, 1) — identity (order 1)
    [
        0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ],
    // (0, -1) — order 2
    [
        0xec, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0x7f,
    ],
    // (+sqrt(-1), 0) — order 4
    [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00,
    ],
    // (-sqrt(-1), 0) — order 4
    [
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x80,
    ],
    // Order-8 torsion points
    [
        0xc7, 0x17, 0x6a, 0x70, 0x3d, 0x4d, 0xd8, 0x4f, 0xba, 0x3c, 0x0b, 0x76, 0x0d, 0x10, 0x67,
        0x0f, 0x2a, 0x20, 0x53, 0xfa, 0x2c, 0x39, 0xcc, 0xc6, 0x4e, 0xc7, 0xfd, 0x77, 0x92, 0xac,
        0x03, 0x7a,
    ],
    [
        0xc7, 0x17, 0x6a, 0x70, 0x3d, 0x4d, 0xd8, 0x4f, 0xba, 0x3c, 0x0b, 0x76, 0x0d, 0x10, 0x67,
        0x0f, 0x2a, 0x20, 0x53, 0xfa, 0x2c, 0x39, 0xcc, 0xc6, 0x4e, 0xc7, 0xfd, 0x77, 0x92, 0xac,
        0x03, 0xfa,
    ],
    [
        0x26, 0xe8, 0x95, 0x8f, 0xc2, 0xb2, 0x27, 0xb0, 0x45, 0xc3, 0xf4, 0x89, 0xf2, 0xef, 0x98,
        0xf0, 0xd5, 0xdf, 0xac, 0x05, 0xd3, 0xc6, 0x33, 0x39, 0xb1, 0x38, 0x02, 0x88, 0x6d, 0x53,
        0xfc, 0x05,
    ],
    [
        0x26, 0xe8, 0x95, 0x8f, 0xc2, 0xb2, 0x27, 0xb0, 0x45, 0xc3, 0xf4, 0x89, 0xf2, 0xef, 0x98,
        0xf0, 0xd5, 0xdf, 0xac, 0x05, 0xd3, 0xc6, 0x33, 0x39, 0xb1, 0x38, 0x02, 0x88, 0x6d, 0x53,
        0xfc, 0x85,
    ],
];

// ---------------------------------------------------------------------------
// Wire DTOs
// ---------------------------------------------------------------------------

/// Controller request to mint a 5-minute single-use managed-host handoff grant
/// (`POST /auth/managed-host/grant`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ManagedHostGrantRequest {
    /// Guest's Transport V2 `session_id` (32-char lowercase hex).
    pub target_session_id: String,
    /// Guest's pre-allocated Transport V2 `request_id` (32-char lowercase hex).
    pub target_request_id: String,
    /// Guest's host public key (64-char lowercase hex for `ed25519`).
    pub host_public_key: String,
    /// Proof-of-possession algorithm for `host_public_key` (defaults to `"ed25519"`).
    #[serde(default)]
    pub proof_algorithm: HostProofAlgorithm,
    /// Optional human-readable host label (`1..=128` Unicode scalars, no control chars).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
}

impl ManagedHostGrantRequest {
    /// Validates request fields locally before sending to OpenSecret.
    pub fn validate(&self) -> Result<()> {
        if !is_canonical_transport_id(&self.target_session_id) {
            return Err(Error::Configuration(
                "Managed-host target_session_id must be 32 lowercase hex characters".to_string(),
            ));
        }
        if !is_canonical_transport_id(&self.target_request_id) {
            return Err(Error::Configuration(
                "Managed-host target_request_id must be 32 lowercase hex characters".to_string(),
            ));
        }
        match self.proof_algorithm {
            HostProofAlgorithm::Ed25519 => {
                let pk_bytes = decode_canonical_ed25519_public_key(&self.host_public_key)?;
                validate_ed25519_point_strict(&pk_bytes, "host_public_key")?;
            }
        }
        if let Some(device_name) = self.device_name.as_deref() {
            validate_device_name(device_name)?;
        }
        Ok(())
    }
}

/// Controller response containing a short-lived signed managed-host handoff grant
/// (`POST /auth/managed-host/grant`).
///
/// The `grant` field is a bearer handoff secret: it is redacted from [`fmt::Debug`]
/// and zeroized on drop.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ManagedHostGrantResponse {
    pub grant: String,
    #[zeroize(skip)]
    pub session_id: Uuid,
    #[zeroize(skip)]
    pub expires_at: u64,
}

impl ManagedHostGrantResponse {
    /// Validates and wraps the returned compact JWT as a [`ManagedHostHandoffGrant`].
    pub fn into_handoff_grant(mut self) -> Result<ManagedHostHandoffGrant> {
        let grant = std::mem::take(&mut self.grant);
        ManagedHostHandoffGrant::new(grant)
    }
}

impl fmt::Debug for ManagedHostGrantResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedHostGrantResponse")
            .field("grant", &"[REDACTED]")
            .field("session_id", &self.session_id)
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// A short-lived signed handoff grant minted by an authenticated user controller
/// for one exact Transport V2 redemption request.
///
/// Validated at construction as a canonical 3-segment compact JWS (`<= 4 KiB`),
/// redacted in [`fmt::Debug`], and zeroized on drop.
#[derive(Clone, PartialEq, Eq)]
pub struct ManagedHostHandoffGrant(Zeroizing<String>);

impl ManagedHostHandoffGrant {
    /// Validates canonical compact JWT syntax and length (`<= 4 KiB`) and wraps
    /// the grant string in a zeroizing container.
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = Zeroizing::new(value.into());
        if value.is_empty() || value.len() > MAX_MANAGED_HOST_HANDOFF_GRANT_BYTES {
            return Err(Error::Authentication(
                "Managed-host handoff grant is invalid".to_string(),
            ));
        }
        let segments = value.split('.').collect::<Vec<_>>();
        if segments.len() != 3
            || segments.iter().any(|segment| {
                segment.is_empty()
                    || URL_SAFE_NO_PAD
                        .decode(segment)
                        .ok()
                        .is_none_or(|decoded| URL_SAFE_NO_PAD.encode(decoded) != *segment)
            })
        {
            return Err(Error::Authentication(
                "Managed-host handoff grant is invalid".to_string(),
            ));
        }
        Ok(Self(value))
    }

    pub(crate) fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Debug for ManagedHostHandoffGrant {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ManagedHostHandoffGrant([REDACTED])")
    }
}

/// Guest request body for `POST /auth/managed-host/redeem`.
///
/// Both `grant` and `signature` are redacted from [`fmt::Debug`] and zeroized on drop.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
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
            .field("grant", &"[REDACTED]")
            .field("signature", &"[REDACTED]")
            .field("proof_algorithm", &self.proof_algorithm)
            .finish()
    }
}

/// Guest response from `POST /auth/managed-host/redeem`.
///
/// Both `access_token` and `refresh_token` are redacted from [`fmt::Debug`]
/// and zeroized on drop.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ManagedHostAuthResponse {
    #[zeroize(skip)]
    pub id: Uuid,
    #[zeroize(skip)]
    pub email: Option<String>,
    #[zeroize(skip)]
    pub session_id: Uuid,
    #[zeroize(skip)]
    pub category: String,
    pub access_token: String,
    pub refresh_token: String,
    #[zeroize(skip)]
    pub inactivity_expires_at: i64,
    #[zeroize(skip)]
    pub absolute_expires_at: i64,
}

impl fmt::Debug for ManagedHostAuthResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedHostAuthResponse")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("session_id", &self.session_id)
            .field("category", &self.category)
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("inactivity_expires_at", &self.inactivity_expires_at)
            .field("absolute_expires_at", &self.absolute_expires_at)
            .finish()
    }
}

/// Guest request body for `POST /auth/managed-host/refresh`.
///
/// `signature` is redacted from [`fmt::Debug`] and zeroized on drop.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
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
            .field("signature", &"[REDACTED]")
            .field("proof_algorithm", &self.proof_algorithm)
            .finish()
    }
}

/// Guest response from `POST /auth/managed-host/refresh`.
///
/// Both `access_token` and `refresh_token` are redacted from [`fmt::Debug`]
/// and zeroized on drop.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct ManagedHostRefreshResponse {
    pub access_token: String,
    pub refresh_token: String,
    #[zeroize(skip)]
    pub inactivity_expires_at: i64,
    #[zeroize(skip)]
    pub absolute_expires_at: i64,
}

impl fmt::Debug for ManagedHostRefreshResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ManagedHostRefreshResponse")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("inactivity_expires_at", &self.inactivity_expires_at)
            .field("absolute_expires_at", &self.absolute_expires_at)
            .finish()
    }
}

/// Guest request body for `POST /auth/managed-host/logout`.
///
/// `signature` is redacted from [`fmt::Debug`] and zeroized on drop.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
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
            .field("signature", &"[REDACTED]")
            .field("proof_algorithm", &self.proof_algorithm)
            .finish()
    }
}

/// Guest response from `POST /auth/managed-host/logout`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedHostLogoutResponse {
    pub session_id: Uuid,
    pub revoked_at: i64,
}

/// Summary of one managed-host grant returned by `GET /v1/managed-hosts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedHostGrantSummary {
    pub session_id: Uuid,
    pub category: String,
    pub host_public_key: String,
    #[serde(default)]
    pub device_name: Option<String>,
    pub approved_at: i64,
    pub last_refreshed_at: i64,
    pub inactivity_expires_at: i64,
    #[serde(default)]
    pub absolute_expires_at: Option<i64>,
    #[serde(default)]
    pub revoked_at: Option<i64>,
}

/// Response from `GET /v1/managed-hosts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ManagedHostListResponse {
    pub hosts: Vec<ManagedHostGrantSummary>,
}

/// Response from `POST /v1/managed-hosts/:session_id/revoke`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevokeManagedHostResponse {
    pub session_id: Uuid,
    pub revoked_at: i64,
}

/// Summary of one durable user or managed-host session returned by
/// `GET /v1/sessions`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionSummary {
    pub session_id: Uuid,
    pub category: String,
    pub is_current: bool,
    #[serde(default)]
    pub is_active: bool,
    #[serde(default)]
    pub client_app: Option<String>,
    #[serde(default)]
    pub device_name: Option<String>,
    #[serde(default)]
    pub host_public_key: Option<String>,
    pub approved_at: i64,
    pub last_refreshed_at: i64,
    pub inactivity_expires_at: i64,
    #[serde(default)]
    pub absolute_expires_at: Option<i64>,
    #[serde(default)]
    pub revoked_at: Option<i64>,
    #[serde(default)]
    pub revocation_reason: Option<String>,
}

/// Response from `GET /v1/sessions`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionListResponse {
    pub sessions: Vec<SessionSummary>,
}

/// Response from `POST /v1/sessions/:session_id/revoke`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevokeSessionResponse {
    pub session_id: Uuid,
    pub category: String,
    pub revoked_at: i64,
}

/// Request body for `POST /v1/sessions/revoke-others`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct RevokeOtherSessionsRequest {
    #[serde(default)]
    pub include_managed_hosts: bool,
}

/// Response from `POST /v1/sessions/revoke-others`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RevokeOtherSessionsResponse {
    pub revoked_count: u64,
    pub revoked_user_count: u64,
    pub revoked_managed_host_count: u64,
    pub revoked_at: i64,
}

// ---------------------------------------------------------------------------
// Proof-of-Possession Signer & Ed25519 Key
// ---------------------------------------------------------------------------

/// Proof-of-possession signer bound to a managed host's Ed25519 identity key.
///
/// The public key is the host's 32-byte Ed25519 Iroh endpoint public key.
pub trait ManagedHostPoPSigner: Send + Sync {
    /// Returns the proof-of-possession algorithm used by this signer.
    fn proof_algorithm(&self) -> HostProofAlgorithm {
        HostProofAlgorithm::Ed25519
    }

    /// Returns the host's 32-byte Ed25519 public key.
    fn public_key_bytes(&self) -> [u8; 32];

    /// Returns the host's 32-byte Ed25519 public key as 64 lowercase hex chars.
    fn host_public_key_hex(&self) -> String {
        hex::encode(self.public_key_bytes())
    }

    /// Signs a domain-separated canonical PoP message and returns the 64-byte
    /// Ed25519 signature.
    fn sign_pop(&self, message: &[u8]) -> Result<[u8; 64]>;

    /// Signs a domain-separated canonical PoP message and returns the 64-byte
    /// Ed25519 signature as 128 lowercase hex chars.
    fn sign_pop_hex(&self, message: &[u8]) -> Result<String> {
        Ok(hex::encode(self.sign_pop(message)?))
    }
}

impl<T: ManagedHostPoPSigner + ?Sized> ManagedHostPoPSigner for Arc<T> {
    fn proof_algorithm(&self) -> HostProofAlgorithm {
        (**self).proof_algorithm()
    }

    fn public_key_bytes(&self) -> [u8; 32] {
        (**self).public_key_bytes()
    }

    fn host_public_key_hex(&self) -> String {
        (**self).host_public_key_hex()
    }

    fn sign_pop(&self, message: &[u8]) -> Result<[u8; 64]> {
        (**self).sign_pop(message)
    }

    fn sign_pop_hex(&self, message: &[u8]) -> Result<String> {
        (**self).sign_pop_hex(message)
    }
}

/// Software Ed25519 managed-host PoP key backed by `aws-lc-rs`.
///
/// Private key material is never exposed in [`fmt::Debug`].
pub struct Ed25519ManagedHostKey {
    key_pair: Ed25519KeyPair,
    public_key: [u8; 32],
}

impl Ed25519ManagedHostKey {
    /// Generates a fresh Ed25519 managed-host key using OS randomness.
    pub fn generate() -> Result<Self> {
        let mut seed = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *seed)
            .map_err(|_| Error::Crypto("Secure randomness is unavailable".to_string()))?;
        Self::from_seed(*seed)
    }

    /// Constructs an Ed25519 managed-host key from a raw 32-byte Ed25519 seed
    /// (for example, the host's Iroh `SecretKey` bytes).
    pub fn from_seed(seed: [u8; 32]) -> Result<Self> {
        let seed = Zeroizing::new(seed);
        let key_pair = Ed25519KeyPair::from_seed_unchecked(seed.as_ref()).map_err(|_| {
            Error::Crypto("Failed to construct Ed25519 key pair from seed".to_string())
        })?;
        Self::from_key_pair(key_pair)
    }

    /// Constructs an Ed25519 managed-host key from PKCS#8 DER bytes.
    pub fn from_pkcs8(pkcs8: &[u8]) -> Result<Self> {
        let key_pair = Ed25519KeyPair::from_pkcs8(pkcs8).map_err(|_| {
            Error::Crypto("Failed to construct Ed25519 key pair from PKCS#8".to_string())
        })?;
        Self::from_key_pair(key_pair)
    }

    fn from_key_pair(key_pair: Ed25519KeyPair) -> Result<Self> {
        let public_key: [u8; 32] = key_pair
            .public_key()
            .as_ref()
            .try_into()
            .map_err(|_| Error::Crypto("Unexpected Ed25519 public key length".to_string()))?;
        validate_ed25519_point_strict(&public_key, "host_public_key")?;
        Ok(Self {
            key_pair,
            public_key,
        })
    }

    /// Returns the raw 32-byte Ed25519 public key.
    pub const fn public_key_bytes(&self) -> [u8; 32] {
        self.public_key
    }

    /// Returns the 64-char lowercase hex encoding of the Ed25519 public key.
    pub fn host_public_key_hex(&self) -> String {
        hex::encode(self.public_key)
    }

    /// Verifies an Ed25519 signature strictly against this key's public key.
    pub fn verify_strict(&self, message: &[u8], signature: &[u8; 64]) -> Result<()> {
        verify_ed25519_bytes_strict(&self.public_key, message, signature)
    }
}

impl ManagedHostPoPSigner for Ed25519ManagedHostKey {
    fn public_key_bytes(&self) -> [u8; 32] {
        self.public_key
    }

    fn sign_pop(&self, message: &[u8]) -> Result<[u8; 64]> {
        let sig = self.key_pair.sign(message);
        sig.as_ref()
            .try_into()
            .map_err(|_| Error::Crypto("Unexpected Ed25519 signature length".to_string()))
    }
}

impl fmt::Debug for Ed25519ManagedHostKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Ed25519ManagedHostKey")
            .field("host_public_key", &hex::encode(self.public_key))
            .finish_non_exhaustive()
    }
}

// ---------------------------------------------------------------------------
// Canonical PoP Message Builders & Strict Verification
// ---------------------------------------------------------------------------

/// Computes lowercase hex-encoded SHA-256 over `input`.
pub fn sha256_hex(input: &[u8]) -> String {
    hex::encode(Sha256::digest(input))
}

/// Builds the canonical `maple.managed-host.redeem.v1` PoP signing message:
///
/// `b"maple.managed-host.redeem.v1\0" || sha256_hex(grant) || "\0" || target_session_id || "\0" || target_request_id || "\0" || host_public_key`
pub fn build_managed_host_redeem_pop_message(
    grant: &str,
    target_session_id: &str,
    target_request_id: &str,
    host_public_key: &str,
) -> Result<Vec<u8>> {
    build_pop_message(
        MANAGED_HOST_REDEEM_POP_DOMAIN,
        grant,
        target_session_id,
        target_request_id,
        host_public_key,
        "grant",
    )
}

/// Builds the canonical `maple.managed-host.refresh.v1` PoP signing message:
///
/// `b"maple.managed-host.refresh.v1\0" || sha256_hex(refresh_token) || "\0" || transport_session_id || "\0" || transport_request_id || "\0" || host_public_key`
pub fn build_managed_host_refresh_pop_message(
    refresh_token: &str,
    transport_session_id: &str,
    transport_request_id: &str,
    host_public_key: &str,
) -> Result<Vec<u8>> {
    build_pop_message(
        MANAGED_HOST_REFRESH_POP_DOMAIN,
        refresh_token,
        transport_session_id,
        transport_request_id,
        host_public_key,
        "refresh_token",
    )
}

/// Builds the canonical `maple.managed-host.logout.v1` PoP signing message:
///
/// `b"maple.managed-host.logout.v1\0" || sha256_hex(refresh_token) || "\0" || transport_session_id || "\0" || transport_request_id || "\0" || host_public_key`
pub fn build_managed_host_logout_pop_message(
    refresh_token: &str,
    transport_session_id: &str,
    transport_request_id: &str,
    host_public_key: &str,
) -> Result<Vec<u8>> {
    build_pop_message(
        MANAGED_HOST_LOGOUT_POP_DOMAIN,
        refresh_token,
        transport_session_id,
        transport_request_id,
        host_public_key,
        "refresh_token",
    )
}

fn build_pop_message(
    domain_prefix: &[u8],
    token: &str,
    session_id: &str,
    request_id: &str,
    host_public_key: &str,
    token_label: &str,
) -> Result<Vec<u8>> {
    if token.is_empty() {
        return Err(Error::Authentication(format!(
            "Managed-host PoP {token_label} must not be empty"
        )));
    }
    if !is_canonical_transport_id(session_id) {
        return Err(Error::Authentication(
            "Managed-host PoP session_id must be 32 lowercase hex characters".to_string(),
        ));
    }
    if !is_canonical_transport_id(request_id) {
        return Err(Error::Authentication(
            "Managed-host PoP request_id must be 32 lowercase hex characters".to_string(),
        ));
    }
    if !is_canonical_ed25519_public_key_hex(host_public_key) {
        return Err(Error::Authentication(
            "Managed-host PoP host_public_key must be 64 lowercase hex characters".to_string(),
        ));
    }

    let token_hash = sha256_hex(token.as_bytes());
    let mut message = Vec::with_capacity(
        domain_prefix.len()
            + token_hash.len()
            + 1
            + session_id.len()
            + 1
            + request_id.len()
            + 1
            + host_public_key.len(),
    );
    message.extend_from_slice(domain_prefix);
    message.extend_from_slice(token_hash.as_bytes());
    message.push(0);
    message.extend_from_slice(session_id.as_bytes());
    message.push(0);
    message.extend_from_slice(request_id.as_bytes());
    message.push(0);
    message.extend_from_slice(host_public_key.as_bytes());
    Ok(message)
}

/// Strictly verifies a hex-encoded Ed25519 managed-host PoP signature.
///
/// Rejects non-canonical hex, small-order public keys or `R` components,
/// non-canonical compressed encodings (`y >= p`), non-canonical `S >= L`, and
/// invalid Ed25519 equations (matching `ed25519_dalek::VerifyingKey::verify_strict`).
pub fn verify_managed_host_pop_strict(
    host_public_key_hex: &str,
    message: &[u8],
    signature_hex: &str,
) -> Result<()> {
    let public_key = decode_canonical_ed25519_public_key(host_public_key_hex)?;
    let signature = decode_canonical_ed25519_signature(signature_hex)?;
    verify_ed25519_bytes_strict(&public_key, message, &signature)
}

pub(crate) fn verify_ed25519_bytes_strict(
    public_key: &[u8; 32],
    message: &[u8],
    signature: &[u8; 64],
) -> Result<()> {
    validate_ed25519_point_strict(public_key, "host_public_key")?;

    let mut r_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&signature[..32]);
    validate_ed25519_point_strict(&r_bytes, "signature R")?;

    let mut s_bytes = [0u8; 32];
    s_bytes.copy_from_slice(&signature[32..]);
    if !is_less_than_le(&s_bytes, &ED25519_GROUP_ORDER_LE) {
        return Err(Error::Crypto(
            "Ed25519 signature scalar S is non-canonical".to_string(),
        ));
    }

    UnparsedPublicKey::new(&signature::ED25519, public_key)
        .verify(message, signature)
        .map_err(|_| Error::Crypto("Ed25519 PoP signature verification failed".to_string()))
}

pub(crate) fn validate_ed25519_point_strict(point: &[u8; 32], label: &str) -> Result<()> {
    let mut y_le = *point;
    y_le[31] &= 0x7f;
    if !is_less_than_le(&y_le, &ED25519_FIELD_MODULUS_LE) {
        return Err(Error::Crypto(format!(
            "Ed25519 {label} has non-canonical field encoding"
        )));
    }
    if ED25519_SMALL_ORDER_POINTS
        .iter()
        .any(|torsion| torsion == point)
    {
        return Err(Error::Crypto(format!(
            "Ed25519 {label} is a small-order point"
        )));
    }
    Ok(())
}

fn is_less_than_le(lhs: &[u8; 32], rhs: &[u8; 32]) -> bool {
    for i in (0..32).rev() {
        if lhs[i] != rhs[i] {
            return lhs[i] < rhs[i];
        }
    }
    false
}

pub(crate) fn is_canonical_lowercase_hex(value: &str, expected_len: usize) -> bool {
    value.len() == expected_len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

pub(crate) fn is_canonical_transport_id(value: &str) -> bool {
    is_canonical_lowercase_hex(value, 32)
}

pub(crate) fn is_canonical_ed25519_public_key_hex(value: &str) -> bool {
    is_canonical_lowercase_hex(value, 64)
}

pub(crate) fn is_canonical_ed25519_signature_hex(value: &str) -> bool {
    is_canonical_lowercase_hex(value, 128)
}

fn decode_canonical_ed25519_public_key(value: &str) -> Result<[u8; 32]> {
    if !is_canonical_ed25519_public_key_hex(value) {
        return Err(Error::Configuration(
            "Managed-host host_public_key must be 64 lowercase hex characters".to_string(),
        ));
    }
    let mut bytes = [0u8; 32];
    hex::decode_to_slice(value, &mut bytes)
        .map_err(|_| Error::Configuration("Invalid hex in host_public_key".to_string()))?;
    Ok(bytes)
}

fn decode_canonical_ed25519_signature(value: &str) -> Result<[u8; 64]> {
    if !is_canonical_ed25519_signature_hex(value) {
        return Err(Error::Crypto(
            "Ed25519 signature must be 128 lowercase hex characters".to_string(),
        ));
    }
    let mut bytes = [0u8; 64];
    hex::decode_to_slice(value, &mut bytes)
        .map_err(|_| Error::Crypto("Invalid hex in Ed25519 signature".to_string()))?;
    Ok(bytes)
}

fn validate_device_name(device_name: &str) -> Result<()> {
    let trimmed = device_name.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_DEVICE_NAME_BYTES
        || trimmed.chars().any(char::is_control)
    {
        return Err(Error::Configuration(
            "Managed-host device_name must be 1..=128 UTF-8 bytes after trimming with no control characters"
                .to_string(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 8032 Section 7.1 Test Vector 1
    const RFC8032_SEED_HEX: &str =
        "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60";
    const RFC8032_PUBKEY_HEX: &str =
        "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    const RFC8032_EMPTY_SIG_HEX: &str =
        "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
         5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b";

    const TEST_SESSION_ID: &str = "0123456789abcdef0123456789abcdef";
    const TEST_REQUEST_ID: &str = "fedcba9876543210fedcba9876543210";

    fn rfc8032_key() -> Ed25519ManagedHostKey {
        let mut seed = [0u8; 32];
        hex::decode_to_slice(RFC8032_SEED_HEX, &mut seed).unwrap();
        Ed25519ManagedHostKey::from_seed(seed).unwrap()
    }

    #[test]
    fn ed25519_key_matches_rfc8032_test_vector_1() {
        let key = rfc8032_key();
        assert_eq!(key.host_public_key_hex(), RFC8032_PUBKEY_HEX);

        let sig = key.sign_pop(b"").unwrap();
        assert_eq!(hex::encode(sig), RFC8032_EMPTY_SIG_HEX);

        key.verify_strict(b"", &sig).unwrap();
        verify_managed_host_pop_strict(RFC8032_PUBKEY_HEX, b"", RFC8032_EMPTY_SIG_HEX).unwrap();
    }

    #[test]
    fn ed25519_key_generate_signs_and_verifies_strict() {
        let key = Ed25519ManagedHostKey::generate().unwrap();
        let pubkey_hex = key.host_public_key_hex();
        assert!(is_canonical_ed25519_public_key_hex(&pubkey_hex));

        let msg = b"maple.managed-host.test";
        let sig_hex = key.sign_pop_hex(msg).unwrap();
        assert!(is_canonical_ed25519_signature_hex(&sig_hex));
        verify_managed_host_pop_strict(&pubkey_hex, msg, &sig_hex).unwrap();
    }

    #[test]
    fn canonical_redeem_pop_vector_layout_sign_and_verify_strict() {
        let key = rfc8032_key();
        let grant = "eyJhbGciOiJFUzI1NksifQ.eyJzdWIiOiJ0ZXN0In0.c2ln";
        let grant_hash = sha256_hex(grant.as_bytes());
        assert_eq!(grant_hash.len(), 64);

        let message = build_managed_host_redeem_pop_message(
            grant,
            TEST_SESSION_ID,
            TEST_REQUEST_ID,
            RFC8032_PUBKEY_HEX,
        )
        .unwrap();

        let expected = format!(
            "maple.managed-host.redeem.v1\0{grant_hash}\0{TEST_SESSION_ID}\0{TEST_REQUEST_ID}\0{RFC8032_PUBKEY_HEX}"
        );
        assert_eq!(message, expected.as_bytes());
        assert_eq!(message.len(), 29 + 64 + 1 + 32 + 1 + 32 + 1 + 64);

        let signature_hex = key.sign_pop_hex(&message).unwrap();
        verify_managed_host_pop_strict(RFC8032_PUBKEY_HEX, &message, &signature_hex).unwrap();

        // Cross-domain rejection: redeem signature must not verify as refresh message.
        let refresh_message = build_managed_host_refresh_pop_message(
            grant,
            TEST_SESSION_ID,
            TEST_REQUEST_ID,
            RFC8032_PUBKEY_HEX,
        )
        .unwrap();
        assert!(verify_managed_host_pop_strict(
            RFC8032_PUBKEY_HEX,
            &refresh_message,
            &signature_hex
        )
        .is_err());
    }

    #[test]
    fn canonical_refresh_pop_vector_layout_sign_and_verify_strict() {
        let key = rfc8032_key();
        let refresh_token = "eyJhbGciOiJFUzI1NksifQ.eyJzaWQiOiIxMjMifQ.cmVmcmVzaA";
        let token_hash = sha256_hex(refresh_token.as_bytes());

        let message = build_managed_host_refresh_pop_message(
            refresh_token,
            TEST_SESSION_ID,
            TEST_REQUEST_ID,
            RFC8032_PUBKEY_HEX,
        )
        .unwrap();

        let expected = format!(
            "maple.managed-host.refresh.v1\0{token_hash}\0{TEST_SESSION_ID}\0{TEST_REQUEST_ID}\0{RFC8032_PUBKEY_HEX}"
        );
        assert_eq!(message, expected.as_bytes());
        assert_eq!(message.len(), 30 + 64 + 1 + 32 + 1 + 32 + 1 + 64);

        let signature_hex = key.sign_pop_hex(&message).unwrap();
        verify_managed_host_pop_strict(RFC8032_PUBKEY_HEX, &message, &signature_hex).unwrap();

        // Tampering any bound field breaks verification.
        let other_request_id = "00000000000000000000000000000000";
        let wrong_message = build_managed_host_refresh_pop_message(
            refresh_token,
            TEST_SESSION_ID,
            other_request_id,
            RFC8032_PUBKEY_HEX,
        )
        .unwrap();
        assert!(
            verify_managed_host_pop_strict(RFC8032_PUBKEY_HEX, &wrong_message, &signature_hex)
                .is_err()
        );
    }

    #[test]
    fn canonical_logout_pop_vector_layout_sign_and_verify_strict() {
        let key = rfc8032_key();
        let refresh_token = "eyJhbGciOiJFUzI1NksifQ.eyJzaWQiOiIxMjMifQ.bG9nb3V0";
        let token_hash = sha256_hex(refresh_token.as_bytes());

        let message = build_managed_host_logout_pop_message(
            refresh_token,
            TEST_SESSION_ID,
            TEST_REQUEST_ID,
            RFC8032_PUBKEY_HEX,
        )
        .unwrap();

        let expected = format!(
            "maple.managed-host.logout.v1\0{token_hash}\0{TEST_SESSION_ID}\0{TEST_REQUEST_ID}\0{RFC8032_PUBKEY_HEX}"
        );
        assert_eq!(message, expected.as_bytes());
        assert_eq!(message.len(), 29 + 64 + 1 + 32 + 1 + 32 + 1 + 64);

        let signature_hex = key.sign_pop_hex(&message).unwrap();
        verify_managed_host_pop_strict(RFC8032_PUBKEY_HEX, &message, &signature_hex).unwrap();

        // Cross-domain rejection: logout signature must not verify as refresh or redeem.
        let refresh_message = build_managed_host_refresh_pop_message(
            refresh_token,
            TEST_SESSION_ID,
            TEST_REQUEST_ID,
            RFC8032_PUBKEY_HEX,
        )
        .unwrap();
        assert!(verify_managed_host_pop_strict(
            RFC8032_PUBKEY_HEX,
            &refresh_message,
            &signature_hex
        )
        .is_err());
        let redeem_message = build_managed_host_redeem_pop_message(
            refresh_token,
            TEST_SESSION_ID,
            TEST_REQUEST_ID,
            RFC8032_PUBKEY_HEX,
        )
        .unwrap();
        assert!(verify_managed_host_pop_strict(
            RFC8032_PUBKEY_HEX,
            &redeem_message,
            &signature_hex
        )
        .is_err());
    }

    /// Shared golden PoP test vector pinned identically in
    /// `services/opensecret/src/auth_sessions.rs` so CI detects any drift in
    /// domain separation, field ordering, encoding, or Ed25519 signing.
    #[test]
    fn shared_golden_pop_test_vector_matches_opensecret_byte_for_byte() {
        const GOLDEN_SEED: [u8; 32] = [0x42u8; 32];
        const GOLDEN_TOKEN: &str = "golden-pop-token-v1";
        const GOLDEN_TOKEN_SHA256: &str =
            "094f9e8045fdb58e1cb92e936ff05b04e6d4df1278c8f6ab074c7e1cbbdc5f04";
        const GOLDEN_SESSION_ID: &str = "0102030405060708090a0b0c0d0e0f10";
        const GOLDEN_REQUEST_ID: &str = "1112131415161718191a1b1c1d1e1f20";
        const GOLDEN_HOST_PUBKEY: &str =
            "2152f8d19b791d24453242e15f2eab6cb7cffa7b6a5ed30097960e069881db12";

        const GOLDEN_REDEEM_MSG_SHA256: &str =
            "750fda346007d790f40b8d6e3ad9f559976f64b6aa0182a6383b5ddf94e2b8dc";
        const GOLDEN_REDEEM_SIG: &str =
            "6757dcaad4e4f68d1b4cd161cedbce16cfb148c60d82e9fc523d1efcec7fe666\
             56061e5df2c6d4f197184cab5c3b27193e499698099e30075b77d9fc85c34a0e";

        const GOLDEN_REFRESH_MSG_SHA256: &str =
            "d06e095f31e48275b68328ed07505a9bd51bcfe36b4a67179ad534a2ab4af8aa";
        const GOLDEN_REFRESH_SIG: &str =
            "6bc11089e58a81c8d174425f68333b1c9ecb1467aeae45c881fd09c677df8826\
             9f7c317e234d8ce458f0b9deec3b85c5ba3cabd88147ba9047e8a2ecce8e9808";

        const GOLDEN_LOGOUT_MSG_SHA256: &str =
            "73b41df0127e86d117ad1e98afce7b9f25abc8a25bde14ac0ccc2903d1e677c9";
        const GOLDEN_LOGOUT_SIG: &str =
            "15d60534595c84cc36f9a9194ffe81cbb0546657fef5035eac8bdb361719bc48\
             09a5d05c9ec648991078fdd90bf3f6d65e30e9b0a55caa214194a0bf5f6f5907";

        let key = Ed25519ManagedHostKey::from_seed(GOLDEN_SEED).unwrap();
        assert_eq!(key.host_public_key_hex(), GOLDEN_HOST_PUBKEY);
        assert_eq!(sha256_hex(GOLDEN_TOKEN.as_bytes()), GOLDEN_TOKEN_SHA256);

        let redeem_msg = build_managed_host_redeem_pop_message(
            GOLDEN_TOKEN,
            GOLDEN_SESSION_ID,
            GOLDEN_REQUEST_ID,
            GOLDEN_HOST_PUBKEY,
        )
        .unwrap();
        assert_eq!(
            redeem_msg,
            format!(
                "maple.managed-host.redeem.v1\0{GOLDEN_TOKEN_SHA256}\0{GOLDEN_SESSION_ID}\0{GOLDEN_REQUEST_ID}\0{GOLDEN_HOST_PUBKEY}"
            )
            .as_bytes()
        );
        assert_eq!(sha256_hex(&redeem_msg), GOLDEN_REDEEM_MSG_SHA256);
        let redeem_sig = key.sign_pop_hex(&redeem_msg).unwrap();
        assert_eq!(redeem_sig, GOLDEN_REDEEM_SIG);
        verify_managed_host_pop_strict(GOLDEN_HOST_PUBKEY, &redeem_msg, &redeem_sig).unwrap();

        let refresh_msg = build_managed_host_refresh_pop_message(
            GOLDEN_TOKEN,
            GOLDEN_SESSION_ID,
            GOLDEN_REQUEST_ID,
            GOLDEN_HOST_PUBKEY,
        )
        .unwrap();
        assert_eq!(
            refresh_msg,
            format!(
                "maple.managed-host.refresh.v1\0{GOLDEN_TOKEN_SHA256}\0{GOLDEN_SESSION_ID}\0{GOLDEN_REQUEST_ID}\0{GOLDEN_HOST_PUBKEY}"
            )
            .as_bytes()
        );
        assert_eq!(sha256_hex(&refresh_msg), GOLDEN_REFRESH_MSG_SHA256);
        let refresh_sig = key.sign_pop_hex(&refresh_msg).unwrap();
        assert_eq!(refresh_sig, GOLDEN_REFRESH_SIG);
        verify_managed_host_pop_strict(GOLDEN_HOST_PUBKEY, &refresh_msg, &refresh_sig).unwrap();

        let logout_msg = build_managed_host_logout_pop_message(
            GOLDEN_TOKEN,
            GOLDEN_SESSION_ID,
            GOLDEN_REQUEST_ID,
            GOLDEN_HOST_PUBKEY,
        )
        .unwrap();
        assert_eq!(
            logout_msg,
            format!(
                "maple.managed-host.logout.v1\0{GOLDEN_TOKEN_SHA256}\0{GOLDEN_SESSION_ID}\0{GOLDEN_REQUEST_ID}\0{GOLDEN_HOST_PUBKEY}"
            )
            .as_bytes()
        );
        assert_eq!(sha256_hex(&logout_msg), GOLDEN_LOGOUT_MSG_SHA256);
        let logout_sig = key.sign_pop_hex(&logout_msg).unwrap();
        assert_eq!(logout_sig, GOLDEN_LOGOUT_SIG);
        verify_managed_host_pop_strict(GOLDEN_HOST_PUBKEY, &logout_msg, &logout_sig).unwrap();

        // Cross-domain signatures must never verify across domains.
        assert!(verify_managed_host_pop_strict(
            GOLDEN_HOST_PUBKEY,
            &refresh_msg,
            GOLDEN_REDEEM_SIG
        )
        .is_err());
        assert!(verify_managed_host_pop_strict(
            GOLDEN_HOST_PUBKEY,
            &logout_msg,
            GOLDEN_REFRESH_SIG
        )
        .is_err());
        assert!(
            verify_managed_host_pop_strict(GOLDEN_HOST_PUBKEY, &redeem_msg, GOLDEN_LOGOUT_SIG)
                .is_err()
        );
    }

    #[test]
    fn pop_message_builders_reject_malformed_inputs() {
        assert!(build_managed_host_redeem_pop_message(
            "",
            TEST_SESSION_ID,
            TEST_REQUEST_ID,
            RFC8032_PUBKEY_HEX
        )
        .is_err());
        assert!(build_managed_host_redeem_pop_message(
            "tok",
            &TEST_SESSION_ID.to_uppercase(),
            TEST_REQUEST_ID,
            RFC8032_PUBKEY_HEX
        )
        .is_err());
        assert!(build_managed_host_refresh_pop_message(
            "tok",
            TEST_SESSION_ID,
            "too-short",
            RFC8032_PUBKEY_HEX
        )
        .is_err());
        assert!(build_managed_host_refresh_pop_message(
            "tok",
            TEST_SESSION_ID,
            TEST_REQUEST_ID,
            &RFC8032_PUBKEY_HEX.to_uppercase()
        )
        .is_err());
        assert!(build_managed_host_logout_pop_message(
            "",
            TEST_SESSION_ID,
            TEST_REQUEST_ID,
            RFC8032_PUBKEY_HEX
        )
        .is_err());
    }

    #[test]
    fn verify_strict_rejects_small_order_points_and_non_canonical_scalars() {
        let key = rfc8032_key();
        let message = b"strict-check";
        let valid_sig = key.sign_pop(message).unwrap();

        // Reject all 8 small-order torsion public keys.
        for torsion in &ED25519_SMALL_ORDER_POINTS {
            assert!(verify_ed25519_bytes_strict(torsion, message, &valid_sig).is_err());
        }

        // Reject small-order R component in signature.
        for torsion in &ED25519_SMALL_ORDER_POINTS {
            let mut bad_sig = valid_sig;
            bad_sig[..32].copy_from_slice(torsion);
            assert!(key.verify_strict(message, &bad_sig).is_err());
        }

        // Reject non-canonical S >= L (set S = L).
        let mut non_canonical_s = valid_sig;
        non_canonical_s[32..].copy_from_slice(&ED25519_GROUP_ORDER_LE);
        assert!(key.verify_strict(message, &non_canonical_s).is_err());

        // Reject uppercase hex in public key or signature.
        let valid_sig_hex = hex::encode(valid_sig);
        assert!(verify_managed_host_pop_strict(
            &RFC8032_PUBKEY_HEX.to_uppercase(),
            message,
            &valid_sig_hex
        )
        .is_err());
        assert!(verify_managed_host_pop_strict(
            RFC8032_PUBKEY_HEX,
            message,
            &valid_sig_hex.to_uppercase()
        )
        .is_err());
    }

    #[test]
    fn secret_bearing_types_redact_debug_output() {
        let secret_grant = "eyJhbGciOiJFUzI1NksifQ.eyJzZWNyZXQiOiJncmFudCJ9.c2VjcmV0X2dyYW50";
        let secret_sig = "deadbeef".repeat(16);
        let secret_access = "eyJ.secret_access_token.sig";
        let secret_refresh = "eyJ.secret_refresh_token.sig";

        let grant_resp = ManagedHostGrantResponse {
            grant: secret_grant.to_string(),
            session_id: Uuid::nil(),
            expires_at: 1_700_000_000,
        };
        let dbg = format!("{grant_resp:?}");
        assert!(!dbg.contains(secret_grant));
        assert!(dbg.contains("[REDACTED]"));

        let handoff_grant = ManagedHostHandoffGrant::new(secret_grant).unwrap();
        let dbg = format!("{handoff_grant:?}");
        assert!(!dbg.contains(secret_grant));
        assert!(dbg.contains("[REDACTED]"));

        let redeem_req = ManagedHostRedeemRequest {
            grant: secret_grant.to_string(),
            signature: secret_sig.clone(),
            proof_algorithm: HostProofAlgorithm::Ed25519,
        };
        let dbg = format!("{redeem_req:?}");
        assert!(!dbg.contains(secret_grant));
        assert!(!dbg.contains(&secret_sig));

        let auth_resp = ManagedHostAuthResponse {
            id: Uuid::nil(),
            email: Some("host@example.com".to_string()),
            session_id: Uuid::nil(),
            category: MANAGED_HOST_CATEGORY_WORK.to_string(),
            access_token: secret_access.to_string(),
            refresh_token: secret_refresh.to_string(),
            inactivity_expires_at: 1_700_100_000,
            absolute_expires_at: 1_700_900_000,
        };
        let dbg = format!("{auth_resp:?}");
        assert!(!dbg.contains(secret_access));
        assert!(!dbg.contains(secret_refresh));
        assert!(dbg.contains("[REDACTED]"));

        let refresh_req = ManagedHostRefreshRequest {
            signature: secret_sig.clone(),
            proof_algorithm: HostProofAlgorithm::Ed25519,
        };
        let dbg = format!("{refresh_req:?}");
        assert!(!dbg.contains(&secret_sig));
        assert!(dbg.contains("[REDACTED]"));

        let refresh_resp = ManagedHostRefreshResponse {
            access_token: secret_access.to_string(),
            refresh_token: secret_refresh.to_string(),
            inactivity_expires_at: 1_700_200_000,
            absolute_expires_at: 1_700_900_000,
        };
        let dbg = format!("{refresh_resp:?}");
        assert!(!dbg.contains(secret_access));
        assert!(!dbg.contains(secret_refresh));
        assert!(dbg.contains("[REDACTED]"));

        let logout_req = ManagedHostLogoutRequest {
            signature: secret_sig.clone(),
            proof_algorithm: HostProofAlgorithm::Ed25519,
        };
        let dbg = format!("{logout_req:?}");
        assert!(!dbg.contains(&secret_sig));
        assert!(dbg.contains("[REDACTED]"));

        let key = rfc8032_key();
        let dbg = format!("{key:?}");
        assert!(!dbg.contains(RFC8032_SEED_HEX));
        assert!(dbg.contains(RFC8032_PUBKEY_HEX));
    }

    #[test]
    fn dto_serde_round_trips_match_frozen_wire_contract() {
        let grant_req = ManagedHostGrantRequest {
            target_session_id: TEST_SESSION_ID.to_string(),
            target_request_id: TEST_REQUEST_ID.to_string(),
            host_public_key: RFC8032_PUBKEY_HEX.to_string(),
            proof_algorithm: HostProofAlgorithm::Ed25519,
            device_name: Some("sandbox-vm-1".to_string()),
        };
        grant_req.validate().unwrap();
        let json = serde_json::to_value(&grant_req).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "target_session_id": TEST_SESSION_ID,
                "target_request_id": TEST_REQUEST_ID,
                "host_public_key": RFC8032_PUBKEY_HEX,
                "proof_algorithm": "ed25519",
                "device_name": "sandbox-vm-1",
            })
        );
        assert_eq!(
            serde_json::from_value::<ManagedHostGrantRequest>(json).unwrap(),
            grant_req
        );

        // Unknown fields on request DTOs are rejected.
        let bad_req = serde_json::json!({
            "target_session_id": TEST_SESSION_ID,
            "target_request_id": TEST_REQUEST_ID,
            "host_public_key": RFC8032_PUBKEY_HEX,
            "unexpected": true,
        });
        assert!(serde_json::from_value::<ManagedHostGrantRequest>(bad_req).is_err());

        // List response parses all fields from frozen contract.
        let sid = Uuid::new_v4();
        let list_json = serde_json::json!({
            "hosts": [{
                "session_id": sid,
                "category": "managed_work_host",
                "host_public_key": RFC8032_PUBKEY_HEX,
                "device_name": "dev-vm",
                "approved_at": 1000,
                "last_refreshed_at": 1500,
                "inactivity_expires_at": 2593500,
                "absolute_expires_at": 7777000,
                "revoked_at": null
            }]
        });
        let list: ManagedHostListResponse = serde_json::from_value(list_json).unwrap();
        assert_eq!(list.hosts.len(), 1);
        assert_eq!(list.hosts[0].session_id, sid);
        assert_eq!(list.hosts[0].category, MANAGED_HOST_CATEGORY_WORK);
        assert_eq!(list.hosts[0].absolute_expires_at, Some(7_777_000));
        assert_eq!(list.hosts[0].revoked_at, None);

        // Revoke response parses exact wire fields.
        let revoke_json = serde_json::json!({
            "session_id": sid,
            "revoked_at": 2000
        });
        let revoke: RevokeManagedHostResponse = serde_json::from_value(revoke_json).unwrap();
        assert_eq!(revoke.session_id, sid);
        assert_eq!(revoke.revoked_at, 2000);

        // Managed-host logout request rejects unknown fields and response parses exact wire fields.
        assert!(
            serde_json::from_value::<ManagedHostLogoutRequest>(serde_json::json!({
                "signature": "ab".repeat(64),
                "unexpected": true
            }))
            .is_err()
        );
        let logout_resp: ManagedHostLogoutResponse = serde_json::from_value(serde_json::json!({
            "session_id": sid,
            "revoked_at": 2500
        }))
        .unwrap();
        assert_eq!(logout_resp.session_id, sid);
        assert_eq!(logout_resp.revoked_at, 2500);

        // SessionSummary parses additive `is_active` and defaults to `false` when omitted.
        let active_summary: SessionSummary = serde_json::from_value(serde_json::json!({
            "session_id": sid,
            "category": "managed_work_host",
            "is_current": false,
            "is_active": true,
            "approved_at": 1000,
            "last_refreshed_at": 1500,
            "inactivity_expires_at": 2593500
        }))
        .unwrap();
        assert!(active_summary.is_active);
        let legacy_summary: SessionSummary = serde_json::from_value(serde_json::json!({
            "session_id": sid,
            "category": "user",
            "is_current": true,
            "approved_at": 1000,
            "last_refreshed_at": 1500,
            "inactivity_expires_at": 2593500
        }))
        .unwrap();
        assert!(!legacy_summary.is_active);
    }

    #[test]
    fn grant_request_validation_rejects_bad_device_name_and_small_order_key() {
        let mut req = ManagedHostGrantRequest {
            target_session_id: TEST_SESSION_ID.to_string(),
            target_request_id: TEST_REQUEST_ID.to_string(),
            host_public_key: RFC8032_PUBKEY_HEX.to_string(),
            proof_algorithm: HostProofAlgorithm::Ed25519,
            device_name: Some("".to_string()),
        };
        assert!(req.validate().is_err());

        req.device_name = Some("bad\nname".to_string());
        assert!(req.validate().is_err());

        req.device_name = Some("   ".to_string());
        assert!(req.validate().is_err());

        req.device_name = Some("  work-vm-1  ".to_string());
        assert!(req.validate().is_ok());

        req.device_name = Some("a".repeat(129));
        assert!(req.validate().is_err());

        req.device_name = Some("a".repeat(128));
        assert!(req.validate().is_ok());

        // 43 Korean syllables = 129 UTF-8 bytes (> 128 byte limit -> rejected).
        req.device_name = Some("가".repeat(43));
        assert_eq!(req.device_name.as_deref().unwrap().len(), 129);
        assert!(req.validate().is_err());

        // 42 Korean syllables = 126 UTF-8 bytes (<= 128 byte limit -> accepted).
        req.device_name = Some("가".repeat(42));
        assert_eq!(req.device_name.as_deref().unwrap().len(), 126);
        assert!(req.validate().is_ok());

        req.host_public_key = hex::encode(ED25519_SMALL_ORDER_POINTS[0]);
        assert!(req.validate().is_err());
    }
}
