//! WebAuthn/FIDO2 passkey policy for OpenSecret.
//!
//! `WebAuthnConfig::from_app_mode` derives the Relying Party identity and
//! allowed origins from the compiled `AppMode` (decision D-013) and constructs
//! the pinned `webauthn-rs-core` verifier. Verified public keys are
//! canonicalized from parsed `COSEKey` coordinates (decision D-008) so the
//! composite `password_passkey` auth binding never depends on CBOR
//! re-serialization.
//!
//! The verification helpers below are the policy surface for the passkey
//! HTTP routes; they land with this data-model ticket and are consumed by the
//! route tickets that follow.
#![allow(dead_code)]

use std::time::Duration;

use thiserror::Error;
use url::Url;
use webauthn_rs_core::proto::{COSEAlgorithm, COSEKey, COSEKeyType, ECDSACurve};
use webauthn_rs_core::WebauthnCore;

use crate::encrypt::CanonicalBytes;
use crate::AppMode;

/// Domain tag for canonical passkey public key bytes. The algorithm name and
/// the parsed COSE coordinates are committed to the composite
/// `password_passkey` auth binding and stored in `user_passkeys.public_key_data`.
pub const PASSKEY_PUBLIC_KEY_DOMAIN: &str = "os.passkey-public-key.v1";

/// Advertised WebAuthn ceremony timeout. Matches the five-minute enclave
/// challenge TTL the passkey challenge store will use, so a client honoring
/// the advertised timeout always completes inside the server-side window.
const AUTHENTICATOR_TIMEOUT: Duration = Duration::from_secs(5 * 60);

const PROD_RP_ID: &str = "maple.ai";
const PROD_RP_NAME: &str = "Maple";
const PROD_ALLOWED_ORIGINS: &[&str] = &["https://app.maple.ai", "https://auth.maple.ai"];

const DEV_RP_ID: &str = "maple.ai";
const DEV_RP_NAME: &str = "Maple (Dev)";
const DEV_ALLOWED_ORIGINS: &[&str] = &["https://app-dev.maple.ai", "https://auth-dev.maple.ai"];

const LOCAL_RP_ID: &str = "localhost";
const LOCAL_RP_NAME: &str = "Maple (Local)";
const DEFAULT_LOCAL_ALLOWED_ORIGINS: &[&str] = &["http://localhost:5173", "http://localhost:5174"];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PasskeyError {
    #[error("WebAuthn passkey operations are not supported in app mode '{app_mode}'")]
    UnsupportedAppMode { app_mode: String },
    #[error(
        "invalid WEBAUTHN_ALLOWED_ORIGINS entry '{entry}'; expected http://localhost or http://localhost:<port>"
    )]
    InvalidLocalOrigin { entry: String },
    #[error("unsupported passkey public key algorithm; expected ES256, ES384, or RS256")]
    UnsupportedPublicKeyAlgorithm,
}

/// The pinned `webauthn-rs-core` verifier plus the RP identity it was
/// constructed from. Routes reject all passkey operations when no config
/// could be derived from the running `AppMode`.
#[derive(Clone)]
pub struct WebAuthnConfig {
    rp_id: String,
    rp_name: String,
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
            rp_name: rp_name.to_owned(),
            allowed_origins,
            core,
        })
    }

    pub fn rp_id(&self) -> &str {
        &self.rp_id
    }

    pub fn rp_name(&self) -> &str {
        &self.rp_name
    }

    pub fn allowed_origins(&self) -> &[Url] {
        &self.allowed_origins
    }

    pub fn core(&self) -> &WebauthnCore {
        &self.core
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

#[cfg(test)]
mod tests {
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
}
