use aes_gcm::{
    aead::{
        generic_array::{typenum, GenericArray},
        Aead as GcmAead, KeyInit as GcmKeyInit, Payload,
    },
    Aes256Gcm, Nonce as GcmNonce,
};
use aes_siv::{Aes256SivAead, Nonce as SivNonce};
use aws_nitro_enclaves_nsm_api::{
    api::{Request as NsmRequest, Response as NsmResponse},
    driver::{nsm_exit, nsm_init, nsm_process_request},
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use hkdf::Hkdf;
use secp256k1::SecretKey;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256, Sha512};
use std::{
    process::Command,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::aws_credentials::AwsCredentialManager;

const AES_256_KEY_LENGTH: usize = 32;
const KMSTOOL_PLAINTEXT_PREFIX: &str = "PLAINTEXT: ";
const KMSTOOL_CIPHERTEXT_PREFIX: &str = "CIPHERTEXT: ";

#[derive(Debug, thiserror::Error)]
pub enum EncryptError {
    #[error("Failed to decrypt")]
    FailedToDecrypt,
    #[error("Bad data")]
    BadData,
    #[error("KMS encryption failed: {0}")]
    KmsError(String),
    #[error("No content to decrypt")]
    NoContent,
    #[error("Deserialization failed: {0}")]
    DeserializationFailed(String),
    #[error("Key derivation failed")]
    KeyDerivationFailed,
    #[error("Entropy generation failed: {0}")]
    EntropyError(String),
}

pub async fn encrypt_with_key(encryption_key: &SecretKey, bytes: &[u8]) -> Vec<u8> {
    let cipher = Aes256Gcm::new_from_slice(&encryption_key.secret_bytes()).expect("should convert");

    // Generate a random 96-bit nonce
    let nonce: [u8; 12] = generate_random::<12>();

    let nonce = GcmNonce::from_slice(&nonce);

    let ciphertext = cipher.encrypt(nonce, bytes).expect("should encrypt");

    // Combine nonce and ciphertext
    let mut encrypted = nonce.to_vec();
    encrypted.extend(ciphertext);
    encrypted
}

pub fn decrypt_with_key(encryption_key: &SecretKey, bytes: &[u8]) -> Result<Vec<u8>, EncryptError> {
    if bytes.len() < 12 {
        return Err(EncryptError::BadData);
    }

    // The first 12 bytes are the nonce
    let nonce = GcmNonce::from_slice(&bytes[..12]);

    // The rest is the ciphertext
    let ciphertext = &bytes[12..];

    let cipher = Aes256Gcm::new_from_slice(&encryption_key.secret_bytes()).map_err(|e| {
        tracing::error!("Failed to create cipher from key: {e}");
        EncryptError::FailedToDecrypt
    })?;

    cipher
        .decrypt(nonce, ciphertext)
        .map_err(|_| EncryptError::FailedToDecrypt)
}

pub type AeadKey = [u8; 32];

pub fn derive_key(root_key: &[u8], info: &[u8]) -> Result<AeadKey, EncryptError> {
    derive_key_with_optional_salt(root_key, None, info)
}

pub fn derive_key_with_salt(
    input_key: &[u8],
    salt: &[u8],
    info: &[u8],
) -> Result<AeadKey, EncryptError> {
    derive_key_with_optional_salt(input_key, Some(salt), info)
}

fn derive_key_with_optional_salt(
    input_key: &[u8],
    salt: Option<&[u8]>,
    info: &[u8],
) -> Result<AeadKey, EncryptError> {
    let hkdf = Hkdf::<Sha256>::new(salt, input_key);
    let mut output = [0u8; 32];
    hkdf.expand(info, &mut output)
        .map_err(|_| EncryptError::KeyDerivationFailed)?;
    Ok(output)
}

pub fn encrypt_aead_v1(
    encryption_key: &AeadKey,
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, EncryptError> {
    let cipher =
        Aes256Gcm::new_from_slice(encryption_key).map_err(|_| EncryptError::FailedToDecrypt)?;
    let nonce: [u8; 12] = generate_random::<12>();
    let nonce = GcmNonce::from_slice(&nonce);

    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| EncryptError::FailedToDecrypt)?;

    let mut encrypted = nonce.to_vec();
    encrypted.extend(ciphertext);
    Ok(encrypted)
}

pub fn decrypt_aead_v1(
    encryption_key: &AeadKey,
    bytes: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, EncryptError> {
    if bytes.len() < 12 {
        return Err(EncryptError::BadData);
    }

    let nonce = GcmNonce::from_slice(&bytes[..12]);
    let ciphertext = &bytes[12..];
    let cipher =
        Aes256Gcm::new_from_slice(encryption_key).map_err(|_| EncryptError::FailedToDecrypt)?;

    cipher
        .decrypt(
            nonce,
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| EncryptError::FailedToDecrypt)
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct CanonicalBytes {
    bytes: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for CanonicalBytes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CanonicalBytes")
            .field("len", &self.bytes.len())
            .field("bytes", &"[redacted]")
            .finish()
    }
}

impl CanonicalBytes {
    pub fn new(domain: &str) -> Self {
        let mut canonical = Self::default();
        canonical.append_str(domain);
        canonical
    }

    pub fn append_str(&mut self, value: &str) -> &mut Self {
        self.append_field(b's', value.as_bytes())
    }

    pub fn append_bytes(&mut self, value: &[u8]) -> &mut Self {
        self.append_field(b'b', value)
    }

    pub fn append_i16(&mut self, value: i16) -> &mut Self {
        self.append_field(b'i', &value.to_be_bytes())
    }

    pub fn append_i32(&mut self, value: i32) -> &mut Self {
        self.append_field(b'I', &value.to_be_bytes())
    }

    pub fn append_uuid(&mut self, value: Uuid) -> &mut Self {
        self.append_field(b'u', value.as_bytes())
    }

    /// Borrows the canonical buffer while keeping ownership inside the
    /// `Zeroizing` wrapper so secret inputs are wiped on drop across both
    /// success and early-error returns.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Transfers ownership of the canonical buffer while keeping its
    /// `Zeroizing` drop guard intact.
    pub fn into_zeroizing_bytes(self) -> Zeroizing<Vec<u8>> {
        self.bytes
    }

    /// Extracts the underlying `Vec<u8>` for non-secret callers (such as
    /// canonical public keys). Callers holding secrets should prefer
    /// [`Self::as_bytes`] or [`Self::into_zeroizing_bytes`].
    pub fn into_bytes(mut self) -> Vec<u8> {
        std::mem::take(&mut *self.bytes)
    }

    fn append_field(&mut self, tag: u8, value: &[u8]) -> &mut Self {
        let len: u32 = value
            .len()
            .try_into()
            .expect("canonical field length should fit in u32");
        self.ensure_additional_capacity(1 + 4 + value.len());
        self.bytes.push(tag);
        self.bytes.extend_from_slice(&len.to_be_bytes());
        self.bytes.extend_from_slice(value);
        self
    }

    fn ensure_additional_capacity(&mut self, additional: usize) {
        let required = self
            .bytes
            .len()
            .checked_add(additional)
            .expect("canonical buffer length overflow");
        if required <= self.bytes.capacity() {
            return;
        }
        let next_capacity = self
            .bytes
            .capacity()
            .saturating_mul(2)
            .max(required)
            .max(64);
        let mut grown = Zeroizing::new(Vec::with_capacity(next_capacity));
        grown.extend_from_slice(&self.bytes);
        // Replacing `self.bytes` drops and zeroizes the previous allocation
        // before the allocator reclaims it.
        self.bytes = grown;
    }
}

// ============================================================================
// High-Level Decryption Helpers
//
// The functions above (encrypt_with_key, decrypt_with_key) are LOW-LEVEL
// primitives that work with raw bytes.
//
// The functions below are HIGH-LEVEL helpers that add:
// - Automatic JSON deserialization
// - Type safety with generics
// - Proper error handling (never silent failures!)
//
// Use these helpers when decrypting structured data (JSON) from the database.
// Use the low-level functions when working with raw bytes or custom formats.
// ============================================================================

/// Decrypt and deserialize encrypted content with type safety
///
/// This is a high-level helper that decrypts content and automatically
/// deserializes it into the target type T using serde_json.
///
/// **Important**: If `encrypted` is `None`, this returns `Ok(None)` (not an error).
/// However, if decryption or deserialization FAILS, this returns `Err` (never silently fails!).
///
/// # Arguments
/// * `key` - The encryption key to use for decryption
/// * `encrypted` - Optional encrypted content bytes
///
/// # Returns
/// - `Ok(Some(T))` if data exists and decryption succeeds
/// - `Ok(None)` if `encrypted` is `None` (no data present)
/// - `Err(EncryptError)` if decryption or deserialization fails
///
/// # Example
/// ```ignore
/// let content: Option<MessageContent> = decrypt_content(&user_key, msg.content_enc.as_ref())
///     .map_err(|e| {
///         error!("Failed to decrypt message: {:?}", e);
///         ApiError::InternalServerError
///     })?;
/// ```
pub fn decrypt_content<T>(
    key: &SecretKey,
    encrypted: Option<&Vec<u8>>,
) -> Result<Option<T>, EncryptError>
where
    T: DeserializeOwned,
{
    let Some(encrypted) = encrypted else {
        return Ok(None);
    };

    let decrypted_bytes = decrypt_with_key(key, encrypted)?;

    let value = serde_json::from_slice(&decrypted_bytes).map_err(|e| {
        EncryptError::DeserializationFailed(crate::log_redaction::JsonErrorSummary(&e).to_string())
    })?;

    Ok(Some(value))
}

/// Decrypt encrypted content as a plain UTF-8 string
///
/// This is a high-level helper for decrypting plain text content (not JSON).
///
/// **Important**: If `encrypted` is `None`, this returns `Ok(None)` (not an error).
/// However, if decryption FAILS, this returns `Err` (never silently fails!).
///
/// # Arguments
/// * `key` - The encryption key to use for decryption
/// * `encrypted` - Optional encrypted content bytes
///
/// # Returns
/// - `Ok(Some(String))` if data exists and decryption succeeds
/// - `Ok(None)` if `encrypted` is `None` (no data present)
/// - `Err(EncryptError)` if decryption fails
///
/// # Example
/// ```ignore
/// let text: Option<String> = decrypt_string(&user_key, msg.content_enc.as_ref())
///     .map_err(|e| {
///         error!("Failed to decrypt message: {:?}", e);
///         ApiError::InternalServerError
///     })?;
/// ```
pub fn decrypt_string(
    key: &SecretKey,
    encrypted: Option<&Vec<u8>>,
) -> Result<Option<String>, EncryptError> {
    let Some(encrypted) = encrypted else {
        return Ok(None);
    };

    let bytes = decrypt_with_key(key, encrypted)?;
    Ok(Some(String::from_utf8_lossy(&bytes).to_string()))
}

pub fn encrypt_key_deterministic(encryption_key: &SecretKey, key: &[u8]) -> Vec<u8> {
    let key_bytes: [u8; 32] = encryption_key.secret_bytes();
    let extended_key = extend_key(&key_bytes);
    let cipher = Aes256SivAead::new(&extended_key);
    let nonce = SivNonce::default();
    cipher.encrypt(&nonce, key).expect("encryption failure!")
}

fn extend_key(key: &[u8; 32]) -> GenericArray<u8, typenum::U64> {
    let mut hasher = Sha512::new();
    hasher.update(key);
    GenericArray::clone_from_slice(&hasher.finalize())
}

pub fn decrypt_with_kms(
    aws_region: &str,
    aws_key_id: &str,
    aws_secret_key: &str,
    aws_session_token: &str,
    ciphertext: &str,
) -> Result<Vec<u8>, EncryptError> {
    tracing::debug!("Attempting KMS decryption");
    let output = Command::new("/bin/kmstool_enclave_cli")
        .arg("decrypt")
        .arg("--region")
        .arg(aws_region)
        .arg("--proxy-port")
        .arg("8000")
        .arg("--aws-access-key-id")
        .arg(aws_key_id)
        .arg("--aws-secret-access-key")
        .arg(aws_secret_key)
        .arg("--aws-session-token")
        .arg(aws_session_token)
        .arg("--ciphertext")
        .arg(ciphertext)
        .output()
        .map_err(|e| {
            tracing::error!(
                "Failed to execute kmstool_enclave_cli for decryption: {}",
                e
            );
            EncryptError::KmsError(e.to_string())
        })?;

    if !output.status.success() {
        return Err(EncryptError::KmsError("kmstool decrypt failed".to_string()));
    }

    let output_str =
        String::from_utf8(output.stdout).map_err(|e| EncryptError::KmsError(e.to_string()))?;

    parse_kmstool_plaintext(&output_str, "decrypt", None)
}

pub struct GenKeyResult {
    pub key: Vec<u8>,
    pub encrypted_key: Vec<u8>,
}

impl std::fmt::Debug for GenKeyResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenKeyResult")
            .field("key", &"[redacted]")
            .field("encrypted_key", &"[redacted]")
            .finish()
    }
}

fn strip_single_trailing_newline<'a>(
    output: &'a str,
    operation: &str,
) -> Result<&'a str, EncryptError> {
    if output.contains('\r') {
        return Err(EncryptError::KmsError(format!(
            "Unexpected carriage return in kmstool {operation} output"
        )));
    }

    let output = output.strip_suffix('\n').unwrap_or(output);
    if output.ends_with('\n') {
        return Err(EncryptError::KmsError(format!(
            "Unexpected blank line in kmstool {operation} output"
        )));
    }

    Ok(output)
}

fn decode_kmstool_line(
    line: &str,
    expected_prefix: &str,
    field_name: &str,
) -> Result<Vec<u8>, EncryptError> {
    let encoded = line
        .strip_prefix(expected_prefix)
        .ok_or_else(|| EncryptError::KmsError(format!("Failed to parse kmstool {field_name}")))?;

    if encoded.is_empty() {
        return Err(EncryptError::KmsError(format!(
            "Empty kmstool {field_name}"
        )));
    }

    STANDARD
        .decode(encoded)
        .map_err(|e| EncryptError::KmsError(format!("Failed to decode kmstool {field_name}: {e}")))
}

fn parse_kmstool_plaintext(
    output: &str,
    operation: &str,
    expected_length: Option<usize>,
) -> Result<Vec<u8>, EncryptError> {
    let line = strip_single_trailing_newline(output, operation)?;
    if line.contains('\n') {
        return Err(EncryptError::KmsError(format!(
            "Unexpected additional line in kmstool {operation} output"
        )));
    }

    let plaintext = decode_kmstool_line(line, KMSTOOL_PLAINTEXT_PREFIX, "plaintext")?;
    if let Some(expected_length) = expected_length {
        if plaintext.len() != expected_length {
            return Err(EncryptError::KmsError(format!(
                "Invalid kmstool {operation} plaintext length: expected {expected_length} bytes, got {}",
                plaintext.len()
            )));
        }
    }

    Ok(plaintext)
}

fn parse_kmstool_genkey(output: &str) -> Result<GenKeyResult, EncryptError> {
    let output = strip_single_trailing_newline(output, "genkey")?;
    let mut lines = output.split('\n');
    let ciphertext_line = lines
        .next()
        .ok_or_else(|| EncryptError::KmsError("Missing kmstool ciphertext".to_string()))?;
    let plaintext_line = lines
        .next()
        .ok_or_else(|| EncryptError::KmsError("Missing kmstool plaintext".to_string()))?;

    if lines.next().is_some() {
        return Err(EncryptError::KmsError(
            "Unexpected additional line in kmstool genkey output".to_string(),
        ));
    }

    let encrypted_key =
        decode_kmstool_line(ciphertext_line, KMSTOOL_CIPHERTEXT_PREFIX, "encrypted key")?;
    let key = decode_kmstool_line(plaintext_line, KMSTOOL_PLAINTEXT_PREFIX, "plaintext key")?;
    validate_aes_256_key_length(&key)?;

    Ok(GenKeyResult { key, encrypted_key })
}

pub(crate) fn validate_aes_256_key_length(key: &[u8]) -> Result<(), EncryptError> {
    if key.len() != AES_256_KEY_LENGTH {
        return Err(EncryptError::KmsError(format!(
            "Invalid AES-256 key length: expected {AES_256_KEY_LENGTH} bytes, got {}",
            key.len()
        )));
    }

    Ok(())
}

pub fn create_new_encryption_key(
    aws_region: &str,
    aws_key_id: &str,
    aws_secret_key: &str,
    aws_session_token: &str,
    aws_kms_key_id: &str,
) -> Result<GenKeyResult, EncryptError> {
    tracing::info!("Creating new encryption key");
    tracing::debug!("Attempting to run kmstool_enclave_cli");
    let output = Command::new("/bin/kmstool_enclave_cli")
        .arg("genkey")
        .arg("--region")
        .arg(aws_region)
        .arg("--proxy-port")
        .arg("8000")
        .arg("--aws-access-key-id")
        .arg(aws_key_id)
        .arg("--aws-secret-access-key")
        .arg(aws_secret_key)
        .arg("--aws-session-token")
        .arg(aws_session_token)
        .arg("--key-id")
        .arg(aws_kms_key_id)
        .arg("--key-spec")
        .arg("AES-256")
        .output()
        .map_err(|e| {
            tracing::error!("Failed to execute kmstool_enclave_cli: {}", e);
            EncryptError::KmsError(e.to_string())
        })?;

    if !output.status.success() {
        return Err(EncryptError::KmsError("kmstool genkey failed".to_string()));
    }

    let output_str =
        String::from_utf8(output.stdout).map_err(|e| EncryptError::KmsError(e.to_string()))?;
    parse_kmstool_genkey(&output_str)
}

const ENCLAVE_RNG_INFO: &[u8] = b"opensecret-enclave-rng-v1";
const ENCLAVE_RNG_MIX_INFO: &[u8] = b"opensecret-enclave-rng-mix-v1";
const ENCLAVE_RNG_MAX_OUTPUT_BYTES: usize = 4096;
const NSM_RESEED_INTERVAL: Duration = Duration::from_secs(300);
const NSM_RESEED_RETRY_BACKOFF: Duration = Duration::from_secs(30);
const NSM_RESEED_BYTES: usize = 64 * 1024;
const NSM_RANDOM_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_NSM_RANDOM_CONCURRENCY: usize = 1;
const KMSTOOL_GENRANDOM_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_KMSTOOL_GENRANDOM_CONCURRENCY: usize = 4;

struct EnclaveRngState {
    key: Zeroizing<[u8; 32]>,
    counter: u64,
    nsm_seeded: bool,
    bytes_since_nsm_reseed: usize,
    last_nsm_reseed: Option<Instant>,
    next_reseed_attempt_after: Option<Instant>,
}

impl Default for EnclaveRngState {
    fn default() -> Self {
        Self {
            key: Zeroizing::new([0u8; 32]),
            counter: 0,
            nsm_seeded: false,
            bytes_since_nsm_reseed: 0,
            last_nsm_reseed: None,
            next_reseed_attempt_after: None,
        }
    }
}

/// Fast-key-erasure HKDF-SHA256 CSPRNG that mixes OS `getrandom` on every draw
/// with mandatory Nitro Security Module (`Request::GetRandom`) hardware entropy
/// in enclave mode and optional boot-time KMS HSM entropy.
struct EnclaveRng {
    state: Mutex<EnclaveRngState>,
    reseed_lock: tokio::sync::Mutex<()>,
}

impl EnclaveRng {
    fn new() -> Self {
        Self {
            state: Mutex::new(EnclaveRngState::default()),
            reseed_lock: tokio::sync::Mutex::new(()),
        }
    }

    fn needs_nsm_reseed(state: &EnclaveRngState, now: Instant) -> bool {
        if !state.nsm_seeded {
            return true;
        }
        if state
            .next_reseed_attempt_after
            .is_some_and(|retry_after| now < retry_after)
        {
            return false;
        }
        state.bytes_since_nsm_reseed >= NSM_RESEED_BYTES
            || state
                .last_nsm_reseed
                .is_none_or(|last| now.saturating_duration_since(last) >= NSM_RESEED_INTERVAL)
    }

    /// Mixes additional high-entropy bytes (such as boot-time KMS `GenerateRandom`
    /// output) into the CSPRNG key using HKDF-SHA256.
    fn mix_external_entropy(&self, external: &[u8]) -> Result<(), EncryptError> {
        if external.is_empty() {
            return Ok(());
        }
        let mut os_entropy = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(&mut *os_entropy)
            .map_err(|e| EncryptError::EntropyError(format!("OS getrandom failed: {e}")))?;

        let mut state = self
            .state
            .lock()
            .map_err(|_| EncryptError::EntropyError("Enclave RNG lock poisoned".to_string()))?;

        let mut ikm = Zeroizing::new(Vec::with_capacity(
            os_entropy.len() + external.len() + std::mem::size_of::<u64>(),
        ));
        ikm.extend_from_slice(&*os_entropy);
        ikm.extend_from_slice(external);
        ikm.extend_from_slice(&state.counter.to_le_bytes());

        let hkdf = Hkdf::<Sha256>::new(Some(&*state.key), &ikm);
        let mut next_key = Zeroizing::new([0u8; 32]);
        hkdf.expand(ENCLAVE_RNG_MIX_INFO, &mut *next_key)
            .map_err(|_| EncryptError::KeyDerivationFailed)?;
        state.key = next_key;
        state.counter = state.counter.wrapping_add(1);
        Ok(())
    }

    async fn fill_bytes_with_source<const LENGTH: usize, F, Fut>(
        &self,
        require_nsm: bool,
        fetch_nsm: F,
    ) -> Result<[u8; LENGTH], EncryptError>
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = Result<Zeroizing<[u8; 32]>, EncryptError>>,
    {
        if LENGTH > ENCLAVE_RNG_MAX_OUTPUT_BYTES {
            return Err(EncryptError::EntropyError(format!(
                "Requested random length {LENGTH} exceeds maximum {ENCLAVE_RNG_MAX_OUTPUT_BYTES}"
            )));
        }

        let mut os_entropy = Zeroizing::new([0u8; 32]);
        getrandom::getrandom(&mut *os_entropy)
            .map_err(|e| EncryptError::EntropyError(format!("OS getrandom failed: {e}")))?;

        let mut nsm_entropy: Option<Zeroizing<[u8; 32]>> = None;
        // Keep the single-flight async guard alive until `self.state` publishes
        // `nsm_seeded` / `last_nsm_reseed` so concurrent callers cannot observe
        // stale state and fire duplicate `/dev/nsm` calls. `self.state` (sync
        // Mutex) is never held across an `.await`.
        let mut _reseed_guard = None;
        if require_nsm {
            let (need_reseed, initially_seeded) = {
                let state = self.state.lock().map_err(|_| {
                    EncryptError::EntropyError("Enclave RNG lock poisoned".to_string())
                })?;
                (
                    Self::needs_nsm_reseed(&state, Instant::now()),
                    state.nsm_seeded,
                )
            };

            if need_reseed {
                match tokio::time::timeout(NSM_RANDOM_TIMEOUT, self.reseed_lock.lock()).await {
                    Ok(guard) => {
                        let (still_needed, already_seeded) = {
                            let state = self.state.lock().map_err(|_| {
                                EncryptError::EntropyError("Enclave RNG lock poisoned".to_string())
                            })?;
                            (
                                Self::needs_nsm_reseed(&state, Instant::now()),
                                state.nsm_seeded,
                            )
                        };

                        if still_needed {
                            match fetch_nsm().await {
                                Ok(bytes) => {
                                    nsm_entropy = Some(bytes);
                                    _reseed_guard = Some(guard);
                                }
                                Err(err) => {
                                    if !already_seeded {
                                        return Err(err);
                                    }
                                    tracing::warn!(
                                        "Periodic NSM entropy reseed failed; continuing with seeded CSPRNG + OS getrandom: {}",
                                        err
                                    );
                                    if let Ok(mut state) = self.state.lock() {
                                        state.next_reseed_attempt_after =
                                            Some(Instant::now() + NSM_RESEED_RETRY_BACKOFF);
                                    }
                                }
                            }
                        }
                    }
                    Err(_) => {
                        if !initially_seeded {
                            return Err(EncryptError::EntropyError(
                                "Timed out waiting for initial NSM entropy seed".to_string(),
                            ));
                        }
                        tracing::warn!(
                            "Timed out waiting for periodic NSM reseed lock; continuing with seeded CSPRNG + OS getrandom"
                        );
                    }
                }
            }
        }

        let mut state = self
            .state
            .lock()
            .map_err(|_| EncryptError::EntropyError("Enclave RNG lock poisoned".to_string()))?;

        let mut ikm = Zeroizing::new(Vec::with_capacity(
            os_entropy.len()
                + nsm_entropy.as_ref().map_or(0, |b| b.len())
                + std::mem::size_of::<u64>() * 2,
        ));
        ikm.extend_from_slice(&*os_entropy);
        if let Some(ref nsm_bytes) = nsm_entropy {
            ikm.extend_from_slice(&**nsm_bytes);
        }
        ikm.extend_from_slice(&state.counter.to_le_bytes());
        ikm.extend_from_slice(&(LENGTH as u64).to_le_bytes());

        let hkdf = Hkdf::<Sha256>::new(Some(&*state.key), &ikm);
        let mut okm = Zeroizing::new(vec![0u8; 32 + LENGTH]);
        hkdf.expand(ENCLAVE_RNG_INFO, &mut okm)
            .map_err(|_| EncryptError::KeyDerivationFailed)?;

        let mut next_key = Zeroizing::new([0u8; 32]);
        next_key.copy_from_slice(&okm[..32]);
        let mut output = [0u8; LENGTH];
        output.copy_from_slice(&okm[32..]);

        state.key = next_key;
        state.counter = state.counter.wrapping_add(1);
        if nsm_entropy.is_some() {
            let now = Instant::now();
            state.nsm_seeded = true;
            state.bytes_since_nsm_reseed = LENGTH;
            state.last_nsm_reseed = Some(now);
            state.next_reseed_attempt_after = None;
        } else if require_nsm {
            state.bytes_since_nsm_reseed = state.bytes_since_nsm_reseed.saturating_add(LENGTH);
        }
        drop(state);
        drop(_reseed_guard);

        Ok(output)
    }
}

static ENCLAVE_RNG: LazyLock<EnclaveRng> = LazyLock::new(EnclaveRng::new);
static NSM_RANDOM_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_NSM_RANDOM_CONCURRENCY)));
static KMSTOOL_GENRANDOM_SEMAPHORE: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_KMSTOOL_GENRANDOM_CONCURRENCY)));

fn fetch_nsm_random_bytes_blocking() -> Result<Zeroizing<[u8; 32]>, EncryptError> {
    let nsm_fd = nsm_init();
    if nsm_fd < 0 {
        return Err(EncryptError::EntropyError(
            "Failed to open /dev/nsm for hardware entropy".to_string(),
        ));
    }

    let response = nsm_process_request(nsm_fd, NsmRequest::GetRandom);
    nsm_exit(nsm_fd);

    match response {
        NsmResponse::GetRandom { random } => {
            let random = Zeroizing::new(random);
            if random.len() < 32 {
                return Err(EncryptError::EntropyError(format!(
                    "NSM GetRandom returned insufficient entropy ({} bytes)",
                    random.len()
                )));
            }
            let mut out = Zeroizing::new([0u8; 32]);
            out.copy_from_slice(&random[..32]);
            Ok(out)
        }
        NsmResponse::Error(err) => Err(EncryptError::EntropyError(format!(
            "NSM GetRandom returned error: {err:?}"
        ))),
        _ => Err(EncryptError::EntropyError(
            "NSM GetRandom returned unexpected response".to_string(),
        )),
    }
}

async fn fetch_nsm_random_bytes() -> Result<Zeroizing<[u8; 32]>, EncryptError> {
    let deadline = tokio::time::Instant::now() + NSM_RANDOM_TIMEOUT;
    let permit =
        tokio::time::timeout_at(deadline, Arc::clone(&*NSM_RANDOM_SEMAPHORE).acquire_owned())
            .await
            .map_err(|_| {
                EncryptError::EntropyError("Timed out waiting for NSM random permit".to_string())
            })?
            .map_err(|_| EncryptError::EntropyError("NSM random semaphore closed".to_string()))?;

    tokio::time::timeout_at(
        deadline,
        tokio::task::spawn_blocking(move || {
            let result = fetch_nsm_random_bytes_blocking();
            drop(permit);
            result
        }),
    )
    .await
    .map_err(|_| EncryptError::EntropyError("NSM GetRandom timed out".to_string()))?
    .map_err(|e| EncryptError::EntropyError(format!("NSM GetRandom task failed: {e}")))?
}

/// Performs the mandatory initial Nitro Security Module (`Request::GetRandom`)
/// seed during non-local enclave startup so a broken `/dev/nsm` fails boot
/// immediately rather than passing `/health-check` and failing the first user
/// request.
pub async fn init_enclave_rng_from_nsm() -> Result<(), EncryptError> {
    let _discard = Zeroizing::new(
        ENCLAVE_RNG
            .fill_bytes_with_source::<32, _, _>(true, fetch_nsm_random_bytes)
            .await?,
    );
    tracing::info!("Initialized enclave CSPRNG with NSM hardware entropy");
    Ok(())
}

pub fn generate_random<const LENGTH: usize>() -> [u8; LENGTH] {
    let mut buffer = [0u8; LENGTH];
    getrandom::getrandom(&mut buffer).expect("Failed to generate random bytes");
    buffer
}

/// Generates cryptographic random bytes using the in-process fast-key-erasure
/// HKDF-SHA256 CSPRNG seeded from Nitro Security Module hardware entropy
/// (`Request::GetRandom`, fail-closed in enclave mode) and OS `getrandom` on
/// every draw, plus boot-time KMS HSM entropy when available.
///
/// Never spawns per-request `kmstool_enclave_cli` subprocesses and never panics
/// on entropy or credential faults (H-12).
pub async fn generate_random_enclave<const LENGTH: usize>(
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
) -> Result<[u8; LENGTH], EncryptError> {
    let enclave_mode = aws_credential_manager.read().await.is_some();
    ENCLAVE_RNG
        .fill_bytes_with_source::<LENGTH, _, _>(enclave_mode, fetch_nsm_random_bytes)
        .await
}

/// Best-effort boot-time mix of 32 bytes from AWS KMS `GenerateRandom` into the
/// enclave CSPRNG so non-local enclaves combine three independent entropy
/// sources (NSM hardware RNG + kernel `getrandom` + KMS HSM) without spawning
/// subprocesses on request paths.
pub async fn seed_enclave_rng_from_kms(
    aws_credential_manager: &Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
) {
    let Some(cred_manager) = aws_credential_manager.read().await.as_ref().cloned() else {
        return;
    };
    let Some(aws_creds) = cred_manager.get_credentials().await else {
        tracing::warn!(
            "Skipping boot-time KMS entropy mix because AWS credentials are not cached yet"
        );
        return;
    };

    match generate_random_bytes_from_enclave(
        &aws_creds.region,
        &aws_creds.access_key_id,
        &aws_creds.secret_access_key,
        &aws_creds.token,
        32,
    )
    .await
    {
        Ok(kms_bytes) => {
            let kms_bytes = Zeroizing::new(kms_bytes);
            if let Err(e) = ENCLAVE_RNG.mix_external_entropy(&kms_bytes) {
                tracing::warn!(
                    "Failed to mix boot-time KMS entropy into enclave RNG: {}",
                    e
                );
            } else {
                tracing::info!("Mixed boot-time KMS entropy into enclave CSPRNG");
            }
        }
        Err(e) => {
            tracing::warn!(
                "Boot-time KMS GenerateRandom unavailable; enclave CSPRNG will rely on NSM + OS getrandom: {}",
                e
            );
        }
    }
}

pub async fn generate_random_bytes_from_enclave(
    aws_region: &str,
    aws_key_id: &str,
    aws_secret_key: &str,
    aws_session_token: &str,
    length: usize,
) -> Result<Vec<u8>, EncryptError> {
    tracing::debug!("Attempting to run kmstool_enclave_cli for random byte generation");
    let deadline = tokio::time::Instant::now() + KMSTOOL_GENRANDOM_TIMEOUT;
    let _permit = tokio::time::timeout_at(
        deadline,
        Arc::clone(&*KMSTOOL_GENRANDOM_SEMAPHORE).acquire_owned(),
    )
    .await
    .map_err(|_| {
        EncryptError::KmsError("Timed out waiting for kmstool genrandom slot".to_string())
    })?
    .map_err(|_| EncryptError::KmsError("kmstool genrandom semaphore closed".to_string()))?;

    // An abandoned or timed-out caller must not leave an orphaned helper process running.
    let output = tokio::time::timeout_at(
        deadline,
        tokio::process::Command::new("/bin/kmstool_enclave_cli")
            .kill_on_drop(true)
            .arg("genrandom")
            .arg("--region")
            .arg(aws_region)
            .arg("--proxy-port")
            .arg("8000")
            .arg("--aws-access-key-id")
            .arg(aws_key_id)
            .arg("--aws-secret-access-key")
            .arg(aws_secret_key)
            .arg("--aws-session-token")
            .arg(aws_session_token)
            .arg("--length")
            .arg(length.to_string())
            .output(),
    )
    .await
    .map_err(|_| EncryptError::KmsError("kmstool genrandom timed out".to_string()))?
    .map_err(|e| {
        tracing::error!(
            "Failed to execute kmstool_enclave_cli for random byte generation: {}",
            e
        );
        EncryptError::KmsError(e.to_string())
    })?;

    if !output.status.success() {
        return Err(EncryptError::KmsError(
            "kmstool genrandom failed".to_string(),
        ));
    }

    let output_str = Zeroizing::new(
        String::from_utf8(output.stdout).map_err(|e| EncryptError::KmsError(e.to_string()))?,
    );

    parse_kmstool_plaintext(&output_str, "genrandom", Some(length))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kmstool_plaintext_output(bytes: &[u8]) -> String {
        format!("{KMSTOOL_PLAINTEXT_PREFIX}{}\n", STANDARD.encode(bytes))
    }

    fn kmstool_genkey_output(encrypted_key: &[u8], plaintext_key: &[u8]) -> String {
        format!(
            "{KMSTOOL_CIPHERTEXT_PREFIX}{}\n{KMSTOOL_PLAINTEXT_PREFIX}{}\n",
            STANDARD.encode(encrypted_key),
            STANDARD.encode(plaintext_key)
        )
    }

    #[tokio::test]
    async fn test_encryption_with_key() {
        let key = SecretKey::from_slice(&[1u8; 32]).unwrap();
        let content = [6u8; 32].to_vec();

        let encrypted = encrypt_with_key(&key, &content).await;

        let decrypted = decrypt_with_key(&key, &encrypted).unwrap();
        assert_eq!(content, decrypted);
    }

    #[tokio::test]
    async fn legacy_aes_gcm_ciphertext_has_no_owner_context_binding() {
        let root_key = SecretKey::from_slice(&[1u8; 32]).unwrap();
        let wrong_root_key = SecretKey::from_slice(&[2u8; 32]).unwrap();
        let victim_seed = b"victim seed mnemonic bytes";

        let encrypted_seed = encrypt_with_key(&root_key, victim_seed).await;

        assert!(
            decrypt_with_key(&wrong_root_key, &encrypted_seed).is_err(),
            "legacy AES-GCM still authenticates the root key"
        );

        let attacker_row_decrypt = decrypt_with_key(&root_key, &encrypted_seed).unwrap();
        assert_eq!(
            victim_seed.to_vec(),
            attacker_row_decrypt,
            "legacy ciphertext has no AAD parameter for user, credential, table, or row ownership"
        );
    }

    #[test]
    fn canonical_bytes_are_length_delimited() {
        let mut first = CanonicalBytes::new("domain");
        first.append_str("ab").append_str("c");

        let mut second = CanonicalBytes::new("domain");
        second.append_str("a").append_str("bc");

        assert_ne!(first.as_bytes(), second.as_bytes());
        assert_ne!(first.into_bytes(), second.into_bytes());
    }

    #[test]
    fn canonical_bytes_debug_redacts_payload_and_growth_preserves_bytes() {
        let secret_marker = "canonical-secret-verifier-marker";
        let large_chunk = vec![0x5Au8; 600];

        let mut canonical = CanonicalBytes::new("os.test-canonical.v1");
        canonical
            .append_str(secret_marker)
            .append_bytes(&large_chunk);

        let compact = format!("{canonical:?}");
        let pretty = format!("{canonical:#?}");
        for formatted in [&compact, &pretty] {
            assert!(!formatted.contains(secret_marker));
            assert!(!formatted.contains("90, 90, 90"));
            assert!(formatted.contains("[redacted]"));
        }

        let borrowed = canonical.as_bytes().to_vec();
        let zeroizing_copy = canonical.clone().into_zeroizing_bytes();
        let plain_copy = canonical.into_bytes();
        assert_eq!(borrowed, *zeroizing_copy);
        assert_eq!(borrowed, plain_copy);
    }

    #[test]
    fn aead_v1_authenticates_aad() {
        let key = derive_key(&[1u8; 32], b"test.aead-v1").unwrap();
        let content = b"plaintext";
        let encrypted = encrypt_aead_v1(&key, content, b"aad:victim").unwrap();

        let decrypted = decrypt_aead_v1(&key, &encrypted, b"aad:victim").unwrap();
        assert_eq!(content.to_vec(), decrypted);

        assert!(decrypt_aead_v1(&key, &encrypted, b"aad:attacker").is_err());
    }

    #[test]
    fn test_deterministic_encryption() {
        let key = SecretKey::from_slice(&[1u8; 32]).unwrap();
        let content = b"test_key";

        let encrypted = encrypt_key_deterministic(&key, content);
        assert_eq!(encrypted, encrypt_key_deterministic(&key, content));
        assert_ne!(encrypted, content.to_vec());
    }

    #[test]
    fn kmstool_decrypt_stdout_contract_is_exact() {
        let plaintext = b"existing KMS plaintext";
        let output = kmstool_plaintext_output(plaintext);

        assert_eq!(
            parse_kmstool_plaintext(&output, "decrypt", None).unwrap(),
            plaintext
        );

        let without_final_newline = output.strip_suffix('\n').unwrap();
        assert_eq!(
            parse_kmstool_plaintext(without_final_newline, "decrypt", None).unwrap(),
            plaintext
        );

        for malformed in [
            format!("LOG: message\n{output}"),
            format!("{output}EXTRA: line\n"),
            format!("{output}\n"),
            output.replace(KMSTOOL_PLAINTEXT_PREFIX, "PLAINTEXT:"),
            output.replace(KMSTOOL_PLAINTEXT_PREFIX, "plaintext: "),
            output.replace('\n', "\r\n"),
        ] {
            assert!(
                parse_kmstool_plaintext(&malformed, "decrypt", None).is_err(),
                "accepted malformed decrypt output: {malformed:?}"
            );
        }
    }

    #[test]
    fn kmstool_genrandom_stdout_requires_requested_length() {
        let requested_length = 32;
        let output = kmstool_plaintext_output(&[7u8; 32]);
        assert_eq!(
            parse_kmstool_plaintext(&output, "genrandom", Some(requested_length)).unwrap(),
            vec![7u8; requested_length]
        );

        for wrong_length in [requested_length - 1, requested_length + 1] {
            let malformed = kmstool_plaintext_output(&vec![7u8; wrong_length]);
            assert!(
                parse_kmstool_plaintext(&malformed, "genrandom", Some(requested_length)).is_err(),
                "accepted {wrong_length} bytes for a {requested_length}-byte request"
            );
        }
    }

    #[test]
    fn kmstool_genkey_stdout_contract_preserves_aes_256_key() {
        let encrypted_key = vec![9u8; 48];
        let plaintext_key = vec![7u8; AES_256_KEY_LENGTH];
        let output = kmstool_genkey_output(&encrypted_key, &plaintext_key);

        let parsed = parse_kmstool_genkey(&output).unwrap();
        assert_eq!(parsed.encrypted_key, encrypted_key);
        assert_eq!(parsed.key, plaintext_key);
    }

    #[test]
    fn kmstool_genkey_stdout_rejects_schema_drift_without_panicking() {
        let encrypted_key_b64 = STANDARD.encode([9u8; 48]);
        let plaintext_key_b64 = STANDARD.encode([7u8; AES_256_KEY_LENGTH]);
        let valid = format!(
            "{KMSTOOL_CIPHERTEXT_PREFIX}{encrypted_key_b64}\n{KMSTOOL_PLAINTEXT_PREFIX}{plaintext_key_b64}\n"
        );

        for malformed in [
            String::new(),
            format!("{KMSTOOL_CIPHERTEXT_PREFIX}{encrypted_key_b64}\n"),
            format!(
                "{KMSTOOL_PLAINTEXT_PREFIX}{plaintext_key_b64}\n{KMSTOOL_CIPHERTEXT_PREFIX}{encrypted_key_b64}\n"
            ),
            valid.replace(KMSTOOL_CIPHERTEXT_PREFIX, "ENCRYPTED: "),
            format!("{valid}EXTRA: line\n"),
            format!("{valid}\n"),
            valid.replace('\n', "\r\n"),
        ] {
            assert!(
                parse_kmstool_genkey(&malformed).is_err(),
                "accepted malformed genkey output: {malformed:?}"
            );
        }
    }

    #[test]
    fn kmstool_genkey_stdout_rejects_non_aes_256_key_lengths() {
        let encrypted_key = [9u8; 48];

        for wrong_length in [AES_256_KEY_LENGTH - 1, AES_256_KEY_LENGTH + 1] {
            let output = kmstool_genkey_output(&encrypted_key, &vec![7u8; wrong_length]);
            assert!(
                parse_kmstool_genkey(&output).is_err(),
                "accepted {wrong_length}-byte plaintext as an AES-256 key"
            );
        }
    }

    #[tokio::test]
    async fn enclave_rng_local_mode_draws_distinct_bytes_without_nsm() {
        let rng = EnclaveRng::new();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);

        let a = rng
            .fill_bytes_with_source::<32, _, _>(false, || {
                calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Ok(Zeroizing::new([0xAAu8; 32])) }
            })
            .await
            .expect("local draw should succeed");
        let b = rng
            .fill_bytes_with_source::<32, _, _>(false, || {
                calls_ref.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Ok(Zeroizing::new([0xBBu8; 32])) }
            })
            .await
            .expect("second local draw should succeed");

        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_ne!(a, [0u8; 32]);
        assert_ne!(b, [0u8; 32]);
        assert_ne!(a, b);
    }

    #[tokio::test]
    async fn enclave_rng_fails_closed_if_initial_nsm_seed_fails() {
        let rng = EnclaveRng::new();
        let err = rng
            .fill_bytes_with_source::<16, _, _>(true, || async {
                Err(EncryptError::EntropyError("no /dev/nsm".to_string()))
            })
            .await
            .expect_err("initial enclave draw without NSM must fail closed");

        assert!(matches!(err, EncryptError::EntropyError(_)));
    }

    #[tokio::test]
    async fn enclave_rng_reuses_nsm_seed_reseeds_on_byte_limit_and_survives_transient_reseed_error()
    {
        let rng = EnclaveRng::new();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));

        // Initial seed hits NSM once.
        let c = Arc::clone(&calls);
        let first = rng
            .fill_bytes_with_source::<32, _, _>(true, || {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Ok(Zeroizing::new([0x42u8; 32])) }
            })
            .await
            .expect("initial seeded draw");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);

        // Subsequent draw within byte/time thresholds reuses seeded CSPRNG (fast-key-erasure).
        let key_after_first = *rng.state.lock().unwrap().key;
        let c = Arc::clone(&calls);
        let second = rng
            .fill_bytes_with_source::<32, _, _>(true, || {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Ok(Zeroizing::new([0x99u8; 32])) }
            })
            .await
            .expect("cached seeded draw");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_ne!(first, second);
        assert_ne!(*rng.state.lock().unwrap().key, key_after_first);

        // External (boot-time KMS) entropy mixes cleanly and rotates internal key.
        let key_before_mix = *rng.state.lock().unwrap().key;
        rng.mix_external_entropy(&[0x77u8; 32])
            .expect("external entropy mix");
        assert_ne!(*rng.state.lock().unwrap().key, key_before_mix);

        // Exceeding byte threshold triggers one periodic reseed; transient failure
        // degrades gracefully without panicking and backs off before retrying.
        rng.state.lock().unwrap().bytes_since_nsm_reseed = NSM_RESEED_BYTES;
        let c = Arc::clone(&calls);
        let third = rng
            .fill_bytes_with_source::<16, _, _>(true, || {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Err(EncryptError::EntropyError("transient nsm busy".to_string())) }
            })
            .await
            .expect("seeded CSPRNG should survive transient periodic reseed error");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert_ne!(third, [0u8; 16]);

        // Backoff prevents hammering NSM on the immediate next call.
        let c = Arc::clone(&calls);
        let _ = rng
            .fill_bytes_with_source::<16, _, _>(true, || {
                c.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Ok(Zeroizing::new([0x11u8; 32])) }
            })
            .await
            .expect("draw during backoff");
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn enclave_rng_rejects_excessive_output_length_without_panicking() {
        let rng = EnclaveRng::new();
        let err = rng
            .fill_bytes_with_source::<{ ENCLAVE_RNG_MAX_OUTPUT_BYTES + 1 }, _, _>(false, || async {
                Ok(Zeroizing::new([0u8; 32]))
            })
            .await
            .expect_err("oversized output request should return error");
        assert!(matches!(err, EncryptError::EntropyError(_)));
    }

    #[tokio::test]
    async fn enclave_rng_coalesces_concurrent_initial_nsm_seeds_without_publication_race() {
        let rng = Arc::new(EnclaveRng::new());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let start_barrier = Arc::new(tokio::sync::Barrier::new(8));

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let rng = Arc::clone(&rng);
            let calls = Arc::clone(&calls);
            let barrier = Arc::clone(&start_barrier);
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                rng.fill_bytes_with_source::<32, _, _>(true, || {
                    calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        Ok(Zeroizing::new([0x5Au8; 32]))
                    }
                })
                .await
            }));
        }

        let mut outputs = std::collections::HashSet::new();
        for task in tasks {
            let bytes = task.await.unwrap().expect("concurrent draw should succeed");
            assert_ne!(bytes, [0u8; 32]);
            outputs.insert(bytes);
        }

        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "all concurrent cold-start callers must share a single NSM GetRandom call"
        );
        assert_eq!(outputs.len(), 8);
    }
}
