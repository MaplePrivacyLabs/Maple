//! 4-item passphrase-encrypted Tinfoil standalone Bunker recovery bundle.
//!
//! Contains strictly the four v1 standalone-Bunker recovery items (no Perimeter
//! keys, no provider OAuth/API tokens):
//! 1. Owner Ed25519 private key (32-byte seed for the measured `umk` identity)
//! 2. Per-Bunker 32-byte `storage_key` (`disk_key` for unlocking `/workspace`)
//! 3. Per-Bunker resource binding (`account`, `container_id`, `instance_id`, `volume_id`)
//! 4. Private config `registry_id` trust enrollment
//!
//! Encrypted with Argon2id v1.3 (`maple-agent-kdf`) + XChaCha20-Poly1305
//! (`chacha20poly1305`) with AAD binding format and KDF parameters.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use maple_agent_kdf::Argon2Scratch;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const RECOVERY_BUNDLE_FORMAT: &str = "maple-tinfoil-recovery-v1";
const MIN_PASSPHRASE_BYTES: usize = 8;
const DEFAULT_KDF_MEMORY_KIB: u32 = 65_536; // 64 MiB
const DEFAULT_KDF_PASSES: u32 = 3;
const DEFAULT_KDF_LANES: u32 = 1;
const MAX_KDF_MEMORY_KIB: u32 = 262_144; // 256 MiB safety cap on untrusted imports
const MAX_KDF_PASSES: u32 = 16;
const MAX_KDF_LANES: u32 = 8;

/// One standalone Bunker entry inside the 4-item recovery bundle.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct RecoveredBunkerEntry {
    /// 32-byte `storage_key` (`disk_key`) encoded as standard base64.
    pub storage_key_b64: String,
    /// Tinfoil account/namespace label when the Bunker was created.
    #[zeroize(skip)]
    pub account: String,
    /// Bunker container UUID (`container_id`).
    #[zeroize(skip)]
    pub container_id: String,
    /// Measured `SANDBOX_INSTANCE_ID` UUID.
    #[zeroize(skip)]
    pub instance_id: String,
    /// Attached `workspace` volume UUID, when known.
    #[zeroize(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_id: Option<String>,
    /// Human-readable computer display name.
    #[zeroize(skip)]
    pub display_name: String,
}

impl std::fmt::Debug for RecoveredBunkerEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveredBunkerEntry")
            .field("storage_key_b64", &"[REDACTED]")
            .field("account", &self.account)
            .field("container_id", &self.container_id)
            .field("instance_id", &self.instance_id)
            .field("volume_id", &self.volume_id)
            .field("display_name", &self.display_name)
            .finish()
    }
}

impl RecoveredBunkerEntry {
    pub fn from_raw_storage_key(
        storage_key: &[u8; 32],
        account: String,
        container_id: String,
        instance_id: String,
        volume_id: Option<String>,
        display_name: String,
    ) -> Self {
        Self {
            storage_key_b64: STANDARD.encode(storage_key),
            account,
            container_id,
            instance_id,
            volume_id,
            display_name,
        }
    }

    pub fn decode_storage_key(&self) -> Result<[u8; 32], String> {
        decode_fixed_32(&self.storage_key_b64, "Bunker storage_key")
    }
}

/// Plaintext 4-item recovery payload protected by passphrase encryption.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
#[serde(rename_all = "camelCase")]
pub struct TinfoilRecoveryPayload {
    /// Item 1: 32-byte Ed25519 owner private key seed (standard base64).
    pub owner_private_key_b64: String,
    /// Items 2 & 3: per-Bunker `storage_key` + (`account`, `container_id`, `instance_id`, `volume_id`).
    pub bunkers: Vec<RecoveredBunkerEntry>,
    /// Item 4: private config `registry_id` trust enrollment (if any).
    #[zeroize(skip)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_id: Option<String>,
}

impl std::fmt::Debug for TinfoilRecoveryPayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TinfoilRecoveryPayload")
            .field("owner_private_key_b64", &"[REDACTED]")
            .field("bunkers", &self.bunkers)
            .field("registry_id", &self.registry_id)
            .finish()
    }
}

impl TinfoilRecoveryPayload {
    pub fn from_raw_owner_seed(
        owner_seed: &[u8; 32],
        bunkers: Vec<RecoveredBunkerEntry>,
        registry_id: Option<String>,
    ) -> Self {
        Self {
            owner_private_key_b64: STANDARD.encode(owner_seed),
            bunkers,
            registry_id,
        }
    }

    pub fn decode_owner_seed(&self) -> Result<[u8; 32], String> {
        decode_fixed_32(&self.owner_private_key_b64, "owner Ed25519 private key")
    }

    pub fn validate(&self) -> Result<(), String> {
        let _ = self.decode_owner_seed()?;
        let mut seen_ids = std::collections::HashSet::with_capacity(self.bunkers.len());
        for bunker in &self.bunkers {
            let _ = bunker.decode_storage_key()?;
            let cid = bunker.container_id.trim();
            if cid.is_empty() || cid.len() > 256 {
                return Err(
                    "Recovery bundle contains a Bunker entry with an invalid container_id (must be 1–256 bytes)."
                        .into(),
                );
            }
            if !seen_ids.insert(cid.to_owned()) {
                return Err(format!(
                    "Recovery bundle contains duplicate Bunker entry for '{cid}'."
                ));
            }
            if bunker.instance_id.trim().is_empty() {
                return Err(
                    "Recovery bundle contains a Bunker entry without an instance_id.".into(),
                );
            }
            let dname = bunker.display_name.trim();
            if dname.is_empty() || dname.len() > 128 {
                return Err(
                    "Recovery bundle contains a Bunker entry with an invalid display_name (must be 1–128 bytes)."
                        .into(),
                );
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KdfHeader {
    algorithm: String,
    memory_kib: u32,
    passes: u32,
    lanes: u32,
    salt_b64: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct EncryptedRecoveryEnvelope {
    format: String,
    kdf: KdfHeader,
    nonce_b64: String,
    ciphertext_b64: String,
}

fn decode_fixed_32(b64: &str, label: &str) -> Result<[u8; 32], String> {
    let mut raw = STANDARD
        .decode(b64.trim())
        .map_err(|_| format!("Recovery bundle has invalid base64 for {label}."))?;
    if raw.len() != 32 {
        raw.zeroize();
        return Err(format!("Recovery bundle {label} must be exactly 32 bytes."));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&raw);
    raw.zeroize();
    Ok(out)
}

fn aad_bytes(format: &str, kdf: &KdfHeader) -> Result<Vec<u8>, String> {
    serde_json::to_vec(&(format, kdf)).map_err(|e| format!("Could not serialize recovery AAD: {e}"))
}

fn encrypt_with_params(
    payload: &TinfoilRecoveryPayload,
    passphrase: &str,
    memory_kib: u32,
    passes: u32,
    lanes: u32,
) -> Result<String, String> {
    if passphrase.len() < MIN_PASSPHRASE_BYTES {
        return Err(format!(
            "Recovery passphrase must be at least {MIN_PASSPHRASE_BYTES} characters."
        ));
    }
    payload.validate()?;

    let mut salt = [0u8; 32];
    let mut nonce_bytes = [0u8; 24];
    rand::rngs::OsRng
        .try_fill_bytes(&mut salt)
        .map_err(|_| "Could not generate recovery salt.".to_owned())?;
    rand::rngs::OsRng
        .try_fill_bytes(&mut nonce_bytes)
        .map_err(|_| "Could not generate recovery nonce.".to_owned())?;

    let mut key = [0u8; 32];
    let mut scratch = Argon2Scratch::allocate(memory_kib, passes, lanes)
        .map_err(|_| "Could not allocate Argon2id memory for recovery encryption.".to_owned())?;
    scratch
        .hash_password_into(passphrase.as_bytes(), &salt, &mut key)
        .map_err(|_| "Could not derive recovery encryption key.".to_owned())?;

    let kdf = KdfHeader {
        algorithm: "argon2id-v13".to_owned(),
        memory_kib,
        passes,
        lanes,
        salt_b64: STANDARD.encode(salt),
    };
    let aad = aad_bytes(RECOVERY_BUNDLE_FORMAT, &kdf)?;
    let mut plaintext = serde_json::to_vec(payload)
        .map_err(|e| format!("Could not serialize recovery payload: {e}"))?;

    let cipher = XChaCha20Poly1305::new((&key).into());
    key.zeroize();
    let nonce = XNonce::from(nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext.as_slice(),
                aad: aad.as_slice(),
            },
        )
        .map_err(|_| "Could not encrypt recovery bundle.".to_owned())?;
    plaintext.zeroize();

    let envelope = EncryptedRecoveryEnvelope {
        format: RECOVERY_BUNDLE_FORMAT.to_owned(),
        kdf,
        nonce_b64: STANDARD.encode(nonce_bytes),
        ciphertext_b64: STANDARD.encode(ciphertext),
    };
    serde_json::to_string_pretty(&envelope)
        .map_err(|e| format!("Could not encode recovery bundle JSON: {e}"))
}

/// Encrypt the 4-item Tinfoil recovery payload into a portable JSON bundle.
pub fn encrypt_recovery_bundle(
    payload: &TinfoilRecoveryPayload,
    passphrase: &str,
) -> Result<String, String> {
    encrypt_with_params(
        payload,
        passphrase,
        DEFAULT_KDF_MEMORY_KIB,
        DEFAULT_KDF_PASSES,
        DEFAULT_KDF_LANES,
    )
}

/// Decrypt and validate a passphrase-protected 4-item Tinfoil recovery bundle.
pub fn decrypt_recovery_bundle(
    encoded: &str,
    passphrase: &str,
) -> Result<TinfoilRecoveryPayload, String> {
    if passphrase.is_empty() {
        return Err("Enter the recovery passphrase to import this bundle.".into());
    }
    let envelope: EncryptedRecoveryEnvelope = serde_json::from_str(encoded.trim())
        .map_err(|_| "Not a valid Maple Work Tinfoil recovery bundle.".to_owned())?;
    if envelope.format != RECOVERY_BUNDLE_FORMAT {
        return Err(format!(
            "Unsupported recovery bundle format '{}'.",
            envelope.format
        ));
    }
    if envelope.kdf.algorithm != "argon2id-v13" {
        return Err("Unsupported recovery bundle key derivation algorithm.".into());
    }
    if envelope.kdf.memory_kib == 0
        || envelope.kdf.memory_kib > MAX_KDF_MEMORY_KIB
        || envelope.kdf.passes == 0
        || envelope.kdf.passes > MAX_KDF_PASSES
        || envelope.kdf.lanes == 0
        || envelope.kdf.lanes > MAX_KDF_LANES
    {
        return Err("Recovery bundle KDF parameters are out of allowed bounds.".into());
    }
    let salt = decode_fixed_32(&envelope.kdf.salt_b64, "KDF salt")?;
    let nonce_vec = STANDARD
        .decode(envelope.nonce_b64.trim())
        .map_err(|_| "Recovery bundle has an invalid nonce.".to_owned())?;
    if nonce_vec.len() != 24 {
        return Err("Recovery bundle nonce must be 24 bytes.".into());
    }
    let ciphertext = STANDARD
        .decode(envelope.ciphertext_b64.trim())
        .map_err(|_| "Recovery bundle has invalid ciphertext.".to_owned())?;

    let mut key = [0u8; 32];
    let mut scratch = Argon2Scratch::allocate(
        envelope.kdf.memory_kib,
        envelope.kdf.passes,
        envelope.kdf.lanes,
    )
    .map_err(|_| "Could not allocate memory to unlock recovery bundle.".to_owned())?;
    scratch
        .hash_password_into(passphrase.as_bytes(), &salt, &mut key)
        .map_err(|_| "Could not derive key for recovery bundle.".to_owned())?;

    let aad = aad_bytes(&envelope.format, &envelope.kdf)?;
    let nonce_arr: [u8; 24] = nonce_vec
        .try_into()
        .map_err(|_| "Recovery bundle nonce must be 24 bytes.".to_owned())?;
    let nonce = XNonce::from(nonce_arr);
    let cipher = XChaCha20Poly1305::new((&key).into());
    key.zeroize();
    let mut plaintext = cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext.as_slice(),
                aad: aad.as_slice(),
            },
        )
        .map_err(|_| {
            "Could not decrypt recovery bundle. Check that your passphrase is correct and the file is intact.".to_owned()
        })?;

    let payload: TinfoilRecoveryPayload = serde_json::from_slice(&plaintext).map_err(|_| {
        plaintext.zeroize();
        "Decrypted recovery bundle is malformed.".to_owned()
    })?;
    plaintext.zeroize();
    payload.validate()?;
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_payload() -> TinfoilRecoveryPayload {
        TinfoilRecoveryPayload {
            owner_private_key_b64: STANDARD.encode([0x11u8; 32]),
            bunkers: vec![RecoveredBunkerEntry {
                storage_key_b64: STANDARD.encode([0x22u8; 32]),
                account: "/maple".to_owned(),
                container_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
                instance_id: "660e8400-e29b-41d4-a716-446655440001".to_owned(),
                volume_id: Some("770e8400-e29b-41d4-a716-446655440002".to_owned()),
                display_name: "maple-bunker-1".to_owned(),
            }],
            registry_id: Some("https://registry.tinfoil.sh/scopes/abc123".to_owned()),
        }
    }

    #[test]
    fn recovery_bundle_round_trip_and_redacted_debug() {
        let payload = sample_payload();
        let dbg = format!("{payload:?}");
        assert!(dbg.contains("[REDACTED]"));
        assert!(!dbg.contains(&payload.owner_private_key_b64));
        assert!(!dbg.contains(&payload.bunkers[0].storage_key_b64));

        let encoded = encrypt_with_params(&payload, "correct horse battery", 1024, 1, 1).unwrap();
        assert!(encoded.contains(RECOVERY_BUNDLE_FORMAT));
        assert!(!encoded.contains(&payload.owner_private_key_b64));
        assert!(!encoded.contains(&payload.bunkers[0].storage_key_b64));

        let decoded = decrypt_recovery_bundle(&encoded, "correct horse battery").unwrap();
        assert_eq!(decoded, payload);
        assert_eq!(decoded.decode_owner_seed().unwrap(), [0x11u8; 32]);
        assert_eq!(
            decoded.bunkers[0].decode_storage_key().unwrap(),
            [0x22u8; 32]
        );
    }

    #[test]
    fn recovery_bundle_rejects_wrong_passphrase_and_tampering() {
        let payload = sample_payload();
        let encoded = encrypt_with_params(&payload, "my-strong-passphrase", 1024, 1, 1).unwrap();
        let err = decrypt_recovery_bundle(&encoded, "wrong-passphrase").unwrap_err();
        assert!(err.contains("passphrase"));

        // Tamper with KDF header AAD.
        let tampered_aad = encoded.replace("\"passes\": 1", "\"passes\": 2");
        assert!(decrypt_recovery_bundle(&tampered_aad, "my-strong-passphrase").is_err());

        // Short passphrase rejected on export.
        assert!(encrypt_with_params(&payload, "short", 1024, 1, 1).is_err());
    }
}
