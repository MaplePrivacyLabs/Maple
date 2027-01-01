use std::fmt;

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::encrypt::{
    decrypt_aead_v1, derive_key, derive_key_with_salt, encrypt_aead_v1, AeadKey, CanonicalBytes,
    EncryptError,
};
use crate::models::user_seed_wrappings::NewUserSeedWrapping;
use crate::models::users::User;
use crate::recovery_code::RecoveryCode;

type HmacSha256 = Hmac<Sha256>;

const AUTH_BINDING_MAC_INFO: &[u8] = b"os.auth-binding-mac.v1";
const CREDENTIAL_LOOKUP_MAC_INFO: &[u8] = b"os.credential-lookup-mac.v1";
const PASSWORD_RESET_CODE_MAC_INFO: &[u8] = b"os.password-reset-code-mac.v1";
const SEED_WRAP_ROOT_INFO: &[u8] = b"os.seed-wrap-root.v1";
const SEED_WRAP_AEAD_KEY_INFO: &[u8] = b"os.seed-wrap-aead-key.v1";

const PASSWORD_AUTH_BINDING_DOMAIN: &str = "os.password-auth-binding.v1";
const PASSWORD_LOOKUP_DOMAIN: &str = "os.password-lookup.v1";
const PASSWORD_RESET_CODE_DOMAIN: &str = "os.password-reset-code.v1";
const OAUTH_AUTH_BINDING_DOMAIN: &str = "os.oauth-auth-binding.v1";
const OAUTH_LOOKUP_DOMAIN: &str = "os.oauth-lookup.v1";
const SEED_WRAP_DOMAIN: &str = "os.seed-wrap.v1";

const RECOVERY_LOOKUP_DOMAIN: &str = "os.recovery-lookup.v1";
const RECOVERY_AUTH_BINDING_DOMAIN: &str = "os.recovery-auth-binding.v1";

const PASSWORD_PASSKEY_LOOKUP_DOMAIN: &str = "os.password-passkey-lookup.v1";
const PASSWORD_PASSKEY_AUTH_BINDING_DOMAIN: &str = "os.password-passkey-auth-binding.v1";

pub const SEED_WRAP_VERSION_V1: i16 = 1;
// BIP-39 supports at most 24 English words, each at most eight ASCII bytes,
// separated by 23 spaces. AES-GCM adds a 12-byte nonce and 16-byte tag.
pub const MAX_RECOVERY_SEED_BYTES: usize = 24 * 8 + 23;
pub const MIN_RECOVERY_ENVELOPE_BYTES: usize = 12 + 16;
pub const MAX_RECOVERY_ENVELOPE_BYTES: usize =
    MAX_RECOVERY_SEED_BYTES + MIN_RECOVERY_ENVELOPE_BYTES;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    Password,
    OAuth,
    Recovery,
    PasswordPasskey,
}

impl CredentialKind {
    pub fn as_str(self) -> &'static str {
        match self {
            CredentialKind::Password => "password",
            CredentialKind::OAuth => "oauth",
            CredentialKind::Recovery => "recovery",
            CredentialKind::PasswordPasskey => "password_passkey",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordLoginIdentifierKind {
    Email,
    GuestUuid,
}

impl PasswordLoginIdentifierKind {
    fn as_str(self) -> &'static str {
        match self {
            PasswordLoginIdentifierKind::Email => "email",
            PasswordLoginIdentifierKind::GuestUuid => "guest_uuid",
        }
    }
}

pub fn normalize_email_login_identifier(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

pub fn normalize_guest_login_identifier(user_uuid: Uuid) -> String {
    user_uuid.to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuthBinding([u8; 32]);

impl AuthBinding {
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CredentialLookupHash([u8; 32]);

impl CredentialLookupHash {
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

pub fn compute_password_auth_binding(
    root_key: &[u8],
    project_id: i32,
    user_uuid: Uuid,
    login_identifier_kind: PasswordLoginIdentifierKind,
    normalized_login_identifier: &str,
    decrypted_password_verifier: &str,
) -> Result<AuthBinding, EncryptError> {
    let mut facts = CanonicalBytes::new(PASSWORD_AUTH_BINDING_DOMAIN);
    facts
        .append_i32(project_id)
        .append_uuid(user_uuid)
        .append_str(login_identifier_kind.as_str())
        .append_str(normalized_login_identifier)
        .append_str(decrypted_password_verifier);

    Ok(AuthBinding(hmac_with_root_domain_key(
        root_key,
        AUTH_BINDING_MAC_INFO,
        facts.as_bytes(),
    )?))
}

pub fn compute_oauth_auth_binding(
    root_key: &[u8],
    project_id: i32,
    user_uuid: Uuid,
    provider: &str,
    provider_user_id: &str,
) -> Result<AuthBinding, EncryptError> {
    let mut facts = CanonicalBytes::new(OAUTH_AUTH_BINDING_DOMAIN);
    facts
        .append_i32(project_id)
        .append_uuid(user_uuid)
        .append_str(provider)
        .append_str(provider_user_id);

    Ok(AuthBinding(hmac_with_root_domain_key(
        root_key,
        AUTH_BINDING_MAC_INFO,
        facts.as_bytes(),
    )?))
}

pub fn password_credential_lookup_hash(
    root_key: &[u8],
    project_id: i32,
    user_uuid: Uuid,
) -> Result<CredentialLookupHash, EncryptError> {
    let mut facts = CanonicalBytes::new(PASSWORD_LOOKUP_DOMAIN);
    facts.append_i32(project_id).append_uuid(user_uuid);

    Ok(CredentialLookupHash(hmac_with_root_domain_key(
        root_key,
        CREDENTIAL_LOOKUP_MAC_INFO,
        facts.as_bytes(),
    )?))
}

pub fn oauth_credential_lookup_hash(
    root_key: &[u8],
    project_id: i32,
    user_uuid: Uuid,
    provider: &str,
    provider_user_id: &str,
) -> Result<CredentialLookupHash, EncryptError> {
    let mut facts = CanonicalBytes::new(OAUTH_LOOKUP_DOMAIN);
    facts
        .append_i32(project_id)
        .append_uuid(user_uuid)
        .append_str(provider)
        .append_str(provider_user_id);

    Ok(CredentialLookupHash(hmac_with_root_domain_key(
        root_key,
        CREDENTIAL_LOOKUP_MAC_INFO,
        facts.as_bytes(),
    )?))
}

pub fn password_reset_code_mac(
    root_key: &[u8],
    project_id: i32,
    user_uuid: Uuid,
    alphanumeric_code: &str,
) -> Result<[u8; 32], EncryptError> {
    let mut facts = CanonicalBytes::new(PASSWORD_RESET_CODE_DOMAIN);
    facts
        .append_i32(project_id)
        .append_uuid(user_uuid)
        .append_str(alphanumeric_code);

    hmac_with_root_domain_key(root_key, PASSWORD_RESET_CODE_MAC_INFO, facts.as_bytes())
}

pub fn compute_recovery_auth_binding(
    root_key: &[u8],
    project_id: i32,
    user_uuid: Uuid,
    recovery_secret: &[u8; 32],
) -> Result<AuthBinding, EncryptError> {
    let secret_hash = Zeroizing::new(Sha256::digest(recovery_secret));
    let mut facts = CanonicalBytes::new(RECOVERY_AUTH_BINDING_DOMAIN);
    facts
        .append_i32(project_id)
        .append_uuid(user_uuid)
        .append_bytes(secret_hash.as_slice());

    Ok(AuthBinding(hmac_with_root_domain_key(
        root_key,
        AUTH_BINDING_MAC_INFO,
        facts.as_bytes(),
    )?))
}

pub fn recovery_credential_lookup_hash(
    root_key: &[u8],
    project_id: i32,
    user_uuid: Uuid,
) -> Result<CredentialLookupHash, EncryptError> {
    let mut facts = CanonicalBytes::new(RECOVERY_LOOKUP_DOMAIN);
    facts.append_i32(project_id).append_uuid(user_uuid);

    Ok(CredentialLookupHash(hmac_with_root_domain_key(
        root_key,
        CREDENTIAL_LOOKUP_MAC_INFO,
        facts.as_bytes(),
    )?))
}

// NOTE: recovery wraps are sealed and opened through the generic seed-wrap
// path (`encrypt_seed_v1` / `decrypt_seed_v1` with `CredentialKind::Recovery`
// and a recovery-specific `AuthBinding` that incorporates the recovery
// secret). The recovery reset completion opens the stored wrap through
// `decrypt_seed_v1` with `compute_recovery_auth_binding`; there is no
// separate recovery-wrap key/AAD envelope representation.
//
// INVARIANT: a recovery wrap is bound to the exact seed bytes it was sealed
// over, and nothing re-checks that binding later. Every flow that REPLACES a
// user's stored seed must therefore delete or re-seal the recovery wrap in the
// same transaction, or a preserving reset will happily install a password
// credential over the abandoned seed. Today only the destructive reset creates
// a new seed, and it deletes every wrapping row; a future seed-rotation or
// seed-restore flow owns the same obligation.
pub fn new_recovery_seed_wrapping(
    root_key: &[u8],
    user: &User,
    code: &RecoveryCode,
    seed: &[u8],
) -> Result<NewUserSeedWrapping, EncryptError> {
    let auth_binding =
        compute_recovery_auth_binding(root_key, user.project_id, user.uuid, code.secret_bytes())?;

    let seed_enc = encrypt_seed_v1(
        root_key,
        seed,
        user.uuid,
        user.project_id,
        CredentialKind::Recovery,
        &auth_binding,
    )?;

    let credential_lookup_hash =
        recovery_credential_lookup_hash(root_key, user.project_id, user.uuid)?;

    let wrapping = NewUserSeedWrapping::new(
        user.uuid,
        CredentialKind::Recovery.as_str(),
        credential_lookup_hash.as_bytes().to_vec(),
        SEED_WRAP_VERSION_V1,
        seed_enc,
    );

    verify_recovery_seed_wrapping(root_key, user, code, seed, &wrapping)?;
    Ok(wrapping)
}

pub fn verify_recovery_seed_wrapping(
    root_key: &[u8],
    user: &User,
    code: &RecoveryCode,
    seed: &[u8],
    wrapping: &NewUserSeedWrapping,
) -> Result<(), EncryptError> {
    let auth_binding =
        compute_recovery_auth_binding(root_key, user.project_id, user.uuid, code.secret_bytes())?;
    let decrypted_seed = Zeroizing::new(decrypt_seed_v1(
        root_key,
        &wrapping.seed_enc,
        user.uuid,
        user.project_id,
        CredentialKind::Recovery,
        &auth_binding,
    )?);

    if decrypted_seed.as_slice() != seed {
        return Err(EncryptError::BadData);
    }

    Ok(())
}

/// Short-lived synchronous view of verified facts a composite
/// `password_passkey` wrap commits to: the step-1 password snapshot plus the
/// step-2 verified passkey public key.
///
/// `decrypted_password_verifier` borrows from a `Zeroizing<String>` owner
/// (such as `VerifiedPasswordSnapshot`, a pending passkey challenge, or a
/// `StepUpGrant`) for the duration of one binding computation and is never
/// stored across an await point.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct PasswordPasskeyFacts<'a> {
    pub login_identifier_kind: PasswordLoginIdentifierKind,
    pub normalized_login_identifier: &'a str,
    pub decrypted_password_verifier: &'a str,
    pub rp_id: &'a str,
    pub credential_id: &'a [u8],
    /// Canonical bytes from `crate::passkeys::canonical_public_key_bytes`.
    pub canonical_public_key: &'a [u8],
}

impl fmt::Debug for PasswordPasskeyFacts<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PasswordPasskeyFacts")
            .field("login_identifier_kind", &self.login_identifier_kind)
            .field("normalized_login_identifier", &"[redacted]")
            .field("decrypted_password_verifier", &"[redacted]")
            .field("rp_id", &self.rp_id)
            .field("credential_id_len", &self.credential_id.len())
            .field("canonical_public_key_len", &self.canonical_public_key.len())
            .finish()
    }
}

/// Domain-separated lookup key for one passkey's `password_passkey` wrap so
/// multiple passkeys coexist per account and `DELETE` targets one exact wrap.
pub fn passkey_credential_lookup_hash(
    root_key: &[u8],
    project_id: i32,
    user_uuid: Uuid,
    rp_id: &str,
    credential_id: &[u8],
) -> Result<CredentialLookupHash, EncryptError> {
    let mut facts = CanonicalBytes::new(PASSWORD_PASSKEY_LOOKUP_DOMAIN);
    facts
        .append_i32(project_id)
        .append_uuid(user_uuid)
        .append_str(rp_id)
        .append_bytes(credential_id);

    Ok(CredentialLookupHash(hmac_with_root_domain_key(
        root_key,
        CREDENTIAL_LOOKUP_MAC_INFO,
        facts.as_bytes(),
    )?))
}

pub fn compute_password_passkey_auth_binding(
    root_key: &[u8],
    project_id: i32,
    user_uuid: Uuid,
    facts: &PasswordPasskeyFacts<'_>,
) -> Result<AuthBinding, EncryptError> {
    let mut canonical = CanonicalBytes::new(PASSWORD_PASSKEY_AUTH_BINDING_DOMAIN);
    canonical
        .append_i32(project_id)
        .append_uuid(user_uuid)
        .append_str(facts.login_identifier_kind.as_str())
        .append_str(facts.normalized_login_identifier)
        .append_str(facts.decrypted_password_verifier)
        .append_str(facts.rp_id)
        .append_bytes(facts.credential_id)
        .append_bytes(facts.canonical_public_key);

    Ok(AuthBinding(hmac_with_root_domain_key(
        root_key,
        AUTH_BINDING_MAC_INFO,
        canonical.as_bytes(),
    )?))
}

pub fn new_password_passkey_seed_wrapping(
    root_key: &[u8],
    user: &User,
    facts: &PasswordPasskeyFacts<'_>,
    plaintext_seed: &[u8],
) -> Result<NewUserSeedWrapping, EncryptError> {
    let auth_binding =
        compute_password_passkey_auth_binding(root_key, user.project_id, user.uuid, facts)?;

    let seed_enc = encrypt_seed_v1(
        root_key,
        plaintext_seed,
        user.uuid,
        user.project_id,
        CredentialKind::PasswordPasskey,
        &auth_binding,
    )?;

    let credential_lookup_hash = passkey_credential_lookup_hash(
        root_key,
        user.project_id,
        user.uuid,
        facts.rp_id,
        facts.credential_id,
    )?;

    let wrapping = NewUserSeedWrapping::new(
        user.uuid,
        CredentialKind::PasswordPasskey.as_str(),
        credential_lookup_hash.as_bytes().to_vec(),
        SEED_WRAP_VERSION_V1,
        seed_enc,
    );

    verify_password_passkey_seed_wrapping(root_key, user, facts, plaintext_seed, &wrapping)?;
    Ok(wrapping)
}

pub fn verify_password_passkey_seed_wrapping(
    root_key: &[u8],
    user: &User,
    facts: &PasswordPasskeyFacts<'_>,
    plaintext_seed: &[u8],
    wrapping: &NewUserSeedWrapping,
) -> Result<(), EncryptError> {
    let auth_binding =
        compute_password_passkey_auth_binding(root_key, user.project_id, user.uuid, facts)?;
    let decrypted_seed = Zeroizing::new(decrypt_seed_v1(
        root_key,
        &wrapping.seed_enc,
        user.uuid,
        user.project_id,
        CredentialKind::PasswordPasskey,
        &auth_binding,
    )?);

    if decrypted_seed.as_slice() != plaintext_seed {
        return Err(EncryptError::BadData);
    }

    Ok(())
}

pub fn encrypt_seed_v1(
    root_key: &[u8],
    plaintext_seed: &[u8],
    user_uuid: Uuid,
    project_id: i32,
    credential_kind: CredentialKind,
    auth_binding: &AuthBinding,
) -> Result<Vec<u8>, EncryptError> {
    if credential_kind == CredentialKind::Recovery && plaintext_seed.len() > MAX_RECOVERY_SEED_BYTES
    {
        return Err(EncryptError::BadData);
    }
    let aead_key = Zeroizing::new(derive_seed_wrap_aead_key(root_key, auth_binding)?);
    let aad = seed_wrap_aad_v1(user_uuid, project_id, credential_kind, auth_binding);
    encrypt_aead_v1(&aead_key, plaintext_seed, &aad)
}

pub fn decrypt_seed_v1(
    root_key: &[u8],
    encrypted_seed: &[u8],
    user_uuid: Uuid,
    project_id: i32,
    credential_kind: CredentialKind,
    auth_binding: &AuthBinding,
) -> Result<Vec<u8>, EncryptError> {
    if credential_kind == CredentialKind::Recovery
        && encrypted_seed.len() > MAX_RECOVERY_ENVELOPE_BYTES
    {
        return Err(EncryptError::BadData);
    }
    let aead_key = Zeroizing::new(derive_seed_wrap_aead_key(root_key, auth_binding)?);
    let aad = seed_wrap_aad_v1(user_uuid, project_id, credential_kind, auth_binding);
    decrypt_aead_v1(&aead_key, encrypted_seed, &aad)
}

fn derive_seed_wrap_aead_key(
    root_key: &[u8],
    auth_binding: &AuthBinding,
) -> Result<AeadKey, EncryptError> {
    let seed_wrap_root_key = Zeroizing::new(derive_key(root_key, SEED_WRAP_ROOT_INFO)?);
    derive_key_with_salt(
        &*seed_wrap_root_key,
        auth_binding.as_bytes(),
        SEED_WRAP_AEAD_KEY_INFO,
    )
}

fn seed_wrap_aad_v1(
    user_uuid: Uuid,
    project_id: i32,
    credential_kind: CredentialKind,
    auth_binding: &AuthBinding,
) -> Zeroizing<Vec<u8>> {
    let mut aad = CanonicalBytes::new(SEED_WRAP_DOMAIN);
    aad.append_uuid(user_uuid)
        .append_i32(project_id)
        .append_str(credential_kind.as_str())
        .append_i16(SEED_WRAP_VERSION_V1)
        .append_bytes(auth_binding.as_bytes());
    aad.into_zeroizing_bytes()
}

fn hmac_with_root_domain_key(
    root_key: &[u8],
    key_info: &[u8],
    message: &[u8],
) -> Result<[u8; 32], EncryptError> {
    let mac_key = Zeroizing::new(derive_key(root_key, key_info)?);
    let mut mac =
        HmacSha256::new_from_slice(&*mac_key).map_err(|_| EncryptError::KeyDerivationFailed)?;
    mac.update(message);

    let bytes = mac.finalize().into_bytes();
    let mut output = [0u8; 32];
    output.copy_from_slice(&bytes);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT_KEY: [u8; 32] = [7u8; 32];
    const USER_UUID: Uuid = Uuid::from_u128(0x2f4f7d9c1cf84c0c8c1a5e9b3e8bde12);
    const ATTACKER_UUID: Uuid = Uuid::from_u128(0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa);
    const PROJECT_ID: i32 = 42;
    const PASSWORD_VERIFIER: &str = "$argon2id$v=19$m=19456,t=2,p=1$fake-salt$fake-password-hash";
    const ATTACKER_PASSWORD_VERIFIER: &str =
        "$argon2id$v=19$m=19456,t=2,p=1$attacker-salt$attacker-password-hash";

    fn password_binding() -> AuthBinding {
        compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::Email,
            "alice@example.com",
            PASSWORD_VERIFIER,
        )
        .unwrap()
    }

    #[test]
    fn password_auth_binding_changes_with_verified_facts() {
        let base = password_binding();

        let changed_verifier = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::Email,
            "alice@example.com",
            "$argon2id$v=19$m=19456,t=2,p=1$other-salt$other-password-hash",
        )
        .unwrap();

        let changed_identifier = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::Email,
            "bob@example.com",
            PASSWORD_VERIFIER,
        )
        .unwrap();

        assert_ne!(base, changed_verifier);
        assert_ne!(base, changed_identifier);
    }

    #[test]
    fn oauth_auth_binding_changes_with_verified_provider_subject() {
        let base = compute_oauth_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            "google",
            "google-sub-123",
        )
        .unwrap();

        let changed_subject = compute_oauth_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            "google",
            "google-sub-456",
        )
        .unwrap();

        assert_ne!(base, changed_subject);
    }

    #[test]
    fn guest_password_auth_binding_uses_guest_identifier_kind() {
        let email_binding = password_binding();
        let guest_identifier = normalize_guest_login_identifier(USER_UUID);
        let guest_binding = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::GuestUuid,
            &guest_identifier,
            PASSWORD_VERIFIER,
        )
        .unwrap();

        assert_ne!(email_binding, guest_binding);
    }

    #[test]
    fn login_identifier_normalization_is_deterministic() {
        assert_eq!(
            normalize_email_login_identifier("  Alice@Example.COM "),
            "alice@example.com"
        );
        assert_eq!(
            normalize_guest_login_identifier(USER_UUID),
            "2f4f7d9c-1cf8-4c0c-8c1a-5e9b3e8bde12"
        );
    }

    #[test]
    fn credential_lookup_hash_is_not_the_auth_binding() {
        let binding = password_binding();
        let lookup_hash =
            password_credential_lookup_hash(&ROOT_KEY, PROJECT_ID, USER_UUID).unwrap();

        assert_ne!(binding.as_bytes(), lookup_hash.as_bytes());
    }

    #[test]
    fn oauth_credential_lookup_hash_is_scoped_to_provider_subject() {
        let google_lookup = oauth_credential_lookup_hash(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            "google",
            "google-sub-123",
        )
        .unwrap();
        let github_lookup = oauth_credential_lookup_hash(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            "github",
            "github-user-123",
        )
        .unwrap();

        assert_ne!(google_lookup, github_lookup);
    }

    #[test]
    fn password_reset_code_mac_is_bound_to_user_and_project() {
        let base = password_reset_code_mac(&ROOT_KEY, PROJECT_ID, USER_UUID, "ABC12345").unwrap();
        let other_user = password_reset_code_mac(
            &ROOT_KEY,
            PROJECT_ID,
            Uuid::from_u128(0xbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb),
            "ABC12345",
        )
        .unwrap();
        let other_project =
            password_reset_code_mac(&ROOT_KEY, PROJECT_ID + 1, USER_UUID, "ABC12345").unwrap();

        assert_ne!(base, other_user);
        assert_ne!(base, other_project);
    }

    #[test]
    fn seed_wrap_round_trips_with_matching_auth_binding() {
        let binding = password_binding();
        let seed = b"abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &binding,
        )
        .unwrap();

        let decrypted = decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &binding,
        )
        .unwrap();

        assert_eq!(seed.to_vec(), decrypted);
    }

    #[test]
    fn seed_wrap_rejects_wrong_auth_binding() {
        let victim_binding = password_binding();
        let attacker_binding = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::Email,
            "attacker@example.com",
            PASSWORD_VERIFIER,
        )
        .unwrap();
        let seed = b"victim mnemonic";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &victim_binding,
        )
        .unwrap();

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &attacker_binding,
        )
        .is_err());
    }

    #[test]
    fn copied_password_seed_wrap_cannot_unwrap_under_attacker_account_context() {
        let victim_binding = password_binding();
        let attacker_binding = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            ATTACKER_UUID,
            PasswordLoginIdentifierKind::Email,
            "attacker@example.com",
            ATTACKER_PASSWORD_VERIFIER,
        )
        .unwrap();
        let victim_seed = b"victim mnemonic";

        let victim_seed_enc = encrypt_seed_v1(
            &ROOT_KEY,
            victim_seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &victim_binding,
        )
        .unwrap();

        let copied_into_attacker_row = victim_seed_enc;
        let attacker_unwrap = decrypt_seed_v1(
            &ROOT_KEY,
            &copied_into_attacker_row,
            ATTACKER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &attacker_binding,
        );

        assert!(attacker_unwrap.is_err());
    }

    #[test]
    fn swapped_password_verifier_cannot_unwrap_victim_seed() {
        let victim_binding = password_binding();
        let binding_after_attacker_password_enc_swap = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::Email,
            "alice@example.com",
            ATTACKER_PASSWORD_VERIFIER,
        )
        .unwrap();
        let victim_seed = b"victim mnemonic";

        let victim_seed_enc = encrypt_seed_v1(
            &ROOT_KEY,
            victim_seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &victim_binding,
        )
        .unwrap();

        let victim_shell_unwrap = decrypt_seed_v1(
            &ROOT_KEY,
            &victim_seed_enc,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &binding_after_attacker_password_enc_swap,
        );

        assert!(victim_shell_unwrap.is_err());
    }

    #[test]
    fn password_change_rewrap_invalidates_old_password_binding() {
        let old_binding = password_binding();
        let new_password_verifier = "$argon2id$v=19$m=19456,t=2,p=1$new-salt$new-password-hash";
        let new_binding = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::Email,
            "alice@example.com",
            new_password_verifier,
        )
        .unwrap();
        let seed = b"same user seed after password change";

        let rewrapped_seed = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &new_binding,
        )
        .unwrap();

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &rewrapped_seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &old_binding,
        )
        .is_err());

        let decrypted = decrypt_seed_v1(
            &ROOT_KEY,
            &rewrapped_seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &new_binding,
        )
        .unwrap();
        assert_eq!(seed.to_vec(), decrypted);
    }

    #[test]
    fn copied_oauth_seed_wrap_cannot_unwrap_under_attacker_provider_subject() {
        let victim_binding = compute_oauth_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            "google",
            "victim-google-sub",
        )
        .unwrap();
        let attacker_binding = compute_oauth_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            ATTACKER_UUID,
            "google",
            "attacker-google-sub",
        )
        .unwrap();
        let victim_seed = b"victim oauth mnemonic";

        let victim_seed_enc = encrypt_seed_v1(
            &ROOT_KEY,
            victim_seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::OAuth,
            &victim_binding,
        )
        .unwrap();

        let copied_into_attacker_row = victim_seed_enc;
        let attacker_unwrap = decrypt_seed_v1(
            &ROOT_KEY,
            &copied_into_attacker_row,
            ATTACKER_UUID,
            PROJECT_ID,
            CredentialKind::OAuth,
            &attacker_binding,
        );

        assert!(attacker_unwrap.is_err());
    }

    #[test]
    fn seed_wrap_rejects_wrong_account_context() {
        let binding = password_binding();
        let seed = b"victim mnemonic";
        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &binding,
        )
        .unwrap();

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            ATTACKER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &binding,
        )
        .is_err());

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID + 1,
            CredentialKind::Password,
            &binding,
        )
        .is_err());
    }

    #[test]
    fn oauth_seed_wrap_uses_oauth_credential_domain() {
        let binding = compute_oauth_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            "google",
            "google-sub-123",
        )
        .unwrap();
        let seed = b"oauth mnemonic";
        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::OAuth,
            &binding,
        )
        .unwrap();

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &binding,
        )
        .is_err());

        let decrypted = decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::OAuth,
            &binding,
        )
        .unwrap();

        assert_eq!(seed.to_vec(), decrypted);
    }

    // Recovery wrapping helpers
    fn recovery_code_fixture(secret: [u8; 32]) -> RecoveryCode {
        RecoveryCode {
            secret: zeroize::Zeroizing::new(secret),
        }
    }

    #[test]
    fn recovery_credential_kind_as_str() {
        assert_eq!(CredentialKind::Recovery.as_str(), "recovery");
    }

    #[test]
    fn credential_kind_as_str_round_trip() {
        let kinds = [
            CredentialKind::Password,
            CredentialKind::OAuth,
            CredentialKind::Recovery,
            CredentialKind::PasswordPasskey,
        ];
        for kind in kinds {
            let s = kind.as_str();
            let parsed = match s {
                "password" => CredentialKind::Password,
                "oauth" => CredentialKind::OAuth,
                "recovery" => CredentialKind::Recovery,
                "password_passkey" => CredentialKind::PasswordPasskey,
                other => panic!("unexpected credential_kind: {}", other),
            };
            assert_eq!(kind, parsed, "round-trip failed for {:?}", kind);
        }
    }

    #[test]
    fn recovery_wrap_round_trip() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let auth_binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed bytes";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &auth_binding,
        )
        .unwrap();

        let decrypted = decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &auth_binding,
        )
        .unwrap();

        assert_eq!(seed.to_vec(), decrypted);
    }

    #[test]
    fn recovery_wrap_rejects_wrong_code() {
        let victim_code = recovery_code_fixture([0xABu8; 32]);
        let attacker_code = recovery_code_fixture([0xCDu8; 32]);
        let victim_binding = compute_recovery_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            victim_code.secret_bytes(),
        )
        .unwrap();
        let attacker_binding = compute_recovery_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            attacker_code.secret_bytes(),
        )
        .unwrap();
        let seed = b"recovery test seed";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &victim_binding,
        )
        .unwrap();

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &attacker_binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_wrong_root_key() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .unwrap();

        let wrong_root = [0xFFu8; 32];
        assert!(decrypt_seed_v1(
            &wrong_root,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_wrong_user() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .unwrap();

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            ATTACKER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_wrong_project() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .unwrap();

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID + 1,
            CredentialKind::Recovery,
            &binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_wrong_credential_kind() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let recovery_binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let password_binding = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::Email,
            "alice@example.com",
            PASSWORD_VERIFIER,
        )
        .unwrap();
        let seed = b"recovery test seed";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &recovery_binding,
        )
        .unwrap();

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &password_binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_tampered_nonce() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed";

        let mut encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .unwrap();

        encrypted[0] ^= 0xFF;
        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_tampered_ciphertext() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed";

        let mut encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .unwrap();

        encrypted[13] ^= 0xFF;
        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_tampered_tag() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed";

        let mut encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .unwrap();

        let last = encrypted.len() - 1;
        encrypted[last] ^= 0xFF;
        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_wrong_aad_version() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed";

        let aead_key = derive_seed_wrap_aead_key(&ROOT_KEY, &binding).unwrap();
        let mut wrong_aad = CanonicalBytes::new(SEED_WRAP_DOMAIN);
        wrong_aad
            .append_uuid(USER_UUID)
            .append_i32(PROJECT_ID)
            .append_str(CredentialKind::Recovery.as_str())
            .append_i16(99)
            .append_bytes(binding.as_bytes());
        let wrong_aad = wrong_aad.into_bytes();

        let encrypted = encrypt_aead_v1(&aead_key, seed, &wrong_aad).unwrap();

        let correct_aad =
            seed_wrap_aad_v1(USER_UUID, PROJECT_ID, CredentialKind::Recovery, &binding);
        assert!(decrypt_aead_v1(&aead_key, &encrypted, &correct_aad).is_err());
    }

    #[test]
    fn recovery_wrap_rejects_oversized_envelope() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed";

        let mut encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .unwrap();

        encrypted.push(0xFF);
        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_authenticated_oversized_plaintext() {
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, &[1; 32]).unwrap();
        let seed = vec![b'a'; MAX_RECOVERY_SEED_BYTES + 1];
        let key = derive_seed_wrap_aead_key(&ROOT_KEY, &binding).unwrap();
        let aad = seed_wrap_aad_v1(USER_UUID, PROJECT_ID, CredentialKind::Recovery, &binding);
        let oversized = encrypt_aead_v1(&key, &seed, &aad).unwrap();
        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &oversized,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding
        )
        .is_err());
        assert!(encrypt_seed_v1(
            &ROOT_KEY,
            &seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding
        )
        .is_err());
    }

    #[test]
    fn recovery_wrap_rejects_undersized_envelope() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let seed = b"recovery test seed";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .unwrap();

        let truncated = &encrypted[..12];
        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            truncated,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &binding,
        )
        .is_err());
    }

    #[test]
    fn recovery_credential_lookup_hash_is_stable() {
        let hash1 = recovery_credential_lookup_hash(&ROOT_KEY, PROJECT_ID, USER_UUID).unwrap();
        let hash2 = recovery_credential_lookup_hash(&ROOT_KEY, PROJECT_ID, USER_UUID).unwrap();
        assert_eq!(hash1, hash2);
    }

    #[test]
    fn recovery_credential_lookup_hash_is_scoped_to_user_and_project() {
        let base = recovery_credential_lookup_hash(&ROOT_KEY, PROJECT_ID, USER_UUID).unwrap();
        let other_user =
            recovery_credential_lookup_hash(&ROOT_KEY, PROJECT_ID, ATTACKER_UUID).unwrap();
        let other_project =
            recovery_credential_lookup_hash(&ROOT_KEY, PROJECT_ID + 1, USER_UUID).unwrap();
        assert_ne!(base, other_user);
        assert_ne!(base, other_project);
    }

    #[test]
    fn recovery_auth_binding_changes_with_secret() {
        let base =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, &[0xABu8; 32]).unwrap();
        let changed_secret =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, &[0xCDu8; 32]).unwrap();
        assert_ne!(base, changed_secret);
    }

    #[test]
    fn recovery_password_oauth_domain_separation() {
        let code = recovery_code_fixture([0xABu8; 32]);
        let recovery_binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, code.secret_bytes())
                .unwrap();
        let password_binding = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::Email,
            "alice@example.com",
            PASSWORD_VERIFIER,
        )
        .unwrap();
        let seed = b"domain separation test";

        let encrypted = encrypt_seed_v1(
            &ROOT_KEY,
            seed,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Recovery,
            &recovery_binding,
        )
        .unwrap();

        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &encrypted,
            USER_UUID,
            PROJECT_ID,
            CredentialKind::Password,
            &password_binding,
        )
        .is_err());
    }

    #[test]
    fn new_recovery_seed_wrapping_round_trip() {
        let user: User = serde_json::from_str(
            r#"{
                "id": 1,
                "uuid": "2f4f7d9c-1cf8-4c0c-8c1a-5e9b3e8bde12",
                "name": null,
                "email": null,
                "password_enc": null,
                "created_at": "2024-01-01T00:00:00Z",
                "updated_at": "2024-01-01T00:00:00Z",
                "project_id": 42
            }"#,
        )
        .unwrap();
        let code = recovery_code_fixture([0xABu8; 32]);
        let seed = b"new recovery wrapping test seed";

        let wrapping = new_recovery_seed_wrapping(&ROOT_KEY, &user, &code, seed).unwrap();
        assert_eq!(wrapping.user_id, user.uuid);
        assert_eq!(wrapping.credential_kind, "recovery");
        assert_eq!(wrapping.wrapping_version, SEED_WRAP_VERSION_V1);

        verify_recovery_seed_wrapping(&ROOT_KEY, &user, &code, seed, &wrapping).unwrap();
    }

    #[test]
    fn verify_recovery_seed_wrapping_rejects_wrong_code() {
        let user: User = serde_json::from_str(
            r#"{
                "id": 1,
                "uuid": "2f4f7d9c-1cf8-4c0c-8c1a-5e9b3e8bde12",
                "name": null,
                "email": null,
                "password_enc": null,
                "created_at": "2024-01-01T00:00:00Z",
                "updated_at": "2024-01-01T00:00:00Z",
                "project_id": 42
            }"#,
        )
        .unwrap();
        let code = recovery_code_fixture([0xABu8; 32]);
        let wrong_code = recovery_code_fixture([0xCDu8; 32]);
        let seed = b"verify wrong code test seed";

        let wrapping = new_recovery_seed_wrapping(&ROOT_KEY, &user, &code, seed).unwrap();
        assert!(
            verify_recovery_seed_wrapping(&ROOT_KEY, &user, &wrong_code, seed, &wrapping).is_err()
        );
    }

    // Composite password_passkey wrapping helpers
    fn test_user() -> User {
        serde_json::from_str(
            r#"{
                "id": 1,
                "uuid": "2f4f7d9c-1cf8-4c0c-8c1a-5e9b3e8bde12",
                "name": null,
                "email": null,
                "password_enc": null,
                "created_at": "2024-01-01T00:00:00Z",
                "updated_at": "2024-01-01T00:00:00Z",
                "project_id": 42
            }"#,
        )
        .unwrap()
    }

    fn passkey_facts<'a>() -> PasswordPasskeyFacts<'a> {
        PasswordPasskeyFacts {
            login_identifier_kind: PasswordLoginIdentifierKind::Email,
            normalized_login_identifier: "alice@example.com",
            decrypted_password_verifier: PASSWORD_VERIFIER,
            rp_id: "maple.ai",
            credential_id: b"credential-id-1",
            canonical_public_key: b"canonical-public-key-1",
        }
    }

    #[test]
    fn password_passkey_auth_binding_changes_with_every_verified_fact() {
        let base = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            &passkey_facts(),
        )
        .unwrap();

        let changed_project = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID + 1,
            USER_UUID,
            &passkey_facts(),
        )
        .unwrap();
        assert_ne!(base, changed_project);

        let changed_user = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            ATTACKER_UUID,
            &passkey_facts(),
        )
        .unwrap();
        assert_ne!(base, changed_user);

        let changed_identifier = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            &PasswordPasskeyFacts {
                normalized_login_identifier: "mallory@example.com",
                ..passkey_facts()
            },
        )
        .unwrap();
        assert_ne!(base, changed_identifier);

        let changed_identifier_kind = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            &PasswordPasskeyFacts {
                login_identifier_kind: PasswordLoginIdentifierKind::GuestUuid,
                normalized_login_identifier: &normalize_guest_login_identifier(USER_UUID),
                ..passkey_facts()
            },
        )
        .unwrap();
        assert_ne!(base, changed_identifier_kind);

        let changed_verifier = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            &PasswordPasskeyFacts {
                decrypted_password_verifier: ATTACKER_PASSWORD_VERIFIER,
                ..passkey_facts()
            },
        )
        .unwrap();
        assert_ne!(base, changed_verifier);

        let changed_rp_id = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            &PasswordPasskeyFacts {
                rp_id: "localhost",
                ..passkey_facts()
            },
        )
        .unwrap();
        assert_ne!(base, changed_rp_id);

        let changed_credential_id = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            &PasswordPasskeyFacts {
                credential_id: b"credential-id-2",
                ..passkey_facts()
            },
        )
        .unwrap();
        assert_ne!(base, changed_credential_id);

        let changed_public_key = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            &PasswordPasskeyFacts {
                canonical_public_key: b"canonical-public-key-2",
                ..passkey_facts()
            },
        )
        .unwrap();
        assert_ne!(base, changed_public_key);
    }

    #[test]
    fn password_passkey_auth_binding_is_domain_separated_from_other_kinds() {
        let passkey_binding = compute_password_passkey_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            &passkey_facts(),
        )
        .unwrap();

        let password_binding = compute_password_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            PasswordLoginIdentifierKind::Email,
            "alice@example.com",
            PASSWORD_VERIFIER,
        )
        .unwrap();
        assert_ne!(passkey_binding, password_binding);

        let oauth_binding = compute_oauth_auth_binding(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            "google",
            "google-sub-123",
        )
        .unwrap();
        assert_ne!(passkey_binding, oauth_binding);

        let recovery_binding =
            compute_recovery_auth_binding(&ROOT_KEY, PROJECT_ID, USER_UUID, &[0xABu8; 32]).unwrap();
        assert_ne!(passkey_binding, recovery_binding);
    }

    #[test]
    fn passkey_credential_lookup_hash_is_scoped_to_user_project_and_credential() {
        let base =
            passkey_credential_lookup_hash(&ROOT_KEY, PROJECT_ID, USER_UUID, "maple.ai", b"cred-1")
                .unwrap();

        let same =
            passkey_credential_lookup_hash(&ROOT_KEY, PROJECT_ID, USER_UUID, "maple.ai", b"cred-1")
                .unwrap();
        assert_eq!(base, same);

        let other_user = passkey_credential_lookup_hash(
            &ROOT_KEY,
            PROJECT_ID,
            ATTACKER_UUID,
            "maple.ai",
            b"cred-1",
        )
        .unwrap();
        assert_ne!(base, other_user);

        let other_project = passkey_credential_lookup_hash(
            &ROOT_KEY,
            PROJECT_ID + 1,
            USER_UUID,
            "maple.ai",
            b"cred-1",
        )
        .unwrap();
        assert_ne!(base, other_project);

        let other_rp = passkey_credential_lookup_hash(
            &ROOT_KEY,
            PROJECT_ID,
            USER_UUID,
            "localhost",
            b"cred-1",
        )
        .unwrap();
        assert_ne!(base, other_rp);

        let other_credential =
            passkey_credential_lookup_hash(&ROOT_KEY, PROJECT_ID, USER_UUID, "maple.ai", b"cred-2")
                .unwrap();
        assert_ne!(base, other_credential);
    }

    #[test]
    fn password_passkey_wrap_round_trips_with_matching_facts() {
        let user = test_user();
        let facts = passkey_facts();
        let seed = b"passkey wrap round trip seed";

        let wrapping = new_password_passkey_seed_wrapping(&ROOT_KEY, &user, &facts, seed).unwrap();
        assert_eq!(wrapping.user_id, user.uuid);
        assert_eq!(wrapping.credential_kind, "password_passkey");
        assert_eq!(wrapping.wrapping_version, SEED_WRAP_VERSION_V1);

        verify_password_passkey_seed_wrapping(&ROOT_KEY, &user, &facts, seed, &wrapping).unwrap();
    }

    #[test]
    fn password_passkey_wrap_rejects_changed_facts() {
        let user = test_user();
        let facts = passkey_facts();
        let seed = b"passkey wrap changed facts seed";
        let wrapping = new_password_passkey_seed_wrapping(&ROOT_KEY, &user, &facts, seed).unwrap();

        let changed_verifier = PasswordPasskeyFacts {
            decrypted_password_verifier: ATTACKER_PASSWORD_VERIFIER,
            ..passkey_facts()
        };
        assert!(verify_password_passkey_seed_wrapping(
            &ROOT_KEY,
            &user,
            &changed_verifier,
            seed,
            &wrapping
        )
        .is_err());

        let changed_public_key = PasswordPasskeyFacts {
            canonical_public_key: b"canonical-public-key-2",
            ..passkey_facts()
        };
        assert!(verify_password_passkey_seed_wrapping(
            &ROOT_KEY,
            &user,
            &changed_public_key,
            seed,
            &wrapping
        )
        .is_err());

        let changed_credential = PasswordPasskeyFacts {
            credential_id: b"credential-id-2",
            ..passkey_facts()
        };
        assert!(verify_password_passkey_seed_wrapping(
            &ROOT_KEY,
            &user,
            &changed_credential,
            seed,
            &wrapping
        )
        .is_err());

        let wrong_seed = b"a different seed entirely";
        assert!(verify_password_passkey_seed_wrapping(
            &ROOT_KEY, &user, &facts, wrong_seed, &wrapping
        )
        .is_err());
    }

    #[test]
    fn copied_password_passkey_wrap_cannot_unwrap_as_password_kind() {
        let user = test_user();
        let facts = passkey_facts();
        let seed = b"passkey domain separation seed";
        let wrapping = new_password_passkey_seed_wrapping(&ROOT_KEY, &user, &facts, seed).unwrap();

        // A standalone password binding over the same verified password
        // snapshot must not open the composite wrap: the passkey public key
        // is part of the AAD.
        let password_binding = compute_password_auth_binding(
            &ROOT_KEY,
            user.project_id,
            user.uuid,
            PasswordLoginIdentifierKind::Email,
            "alice@example.com",
            PASSWORD_VERIFIER,
        )
        .unwrap();
        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &wrapping.seed_enc,
            user.uuid,
            user.project_id,
            CredentialKind::Password,
            &password_binding,
        )
        .is_err());

        // The composite binding under the other credential kinds also
        // fails: the credential kind itself is committed to the AAD.
        let passkey_binding =
            compute_password_passkey_auth_binding(&ROOT_KEY, user.project_id, user.uuid, &facts)
                .unwrap();
        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &wrapping.seed_enc,
            user.uuid,
            user.project_id,
            CredentialKind::OAuth,
            &passkey_binding,
        )
        .is_err());
        assert!(decrypt_seed_v1(
            &ROOT_KEY,
            &wrapping.seed_enc,
            user.uuid,
            user.project_id,
            CredentialKind::Recovery,
            &passkey_binding,
        )
        .is_err());
    }

    #[test]
    fn password_passkey_wrap_rejects_attacker_account_context() {
        let victim = test_user();
        let attacker: User = serde_json::from_str(
            r#"{
                "id": 2,
                "uuid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                "name": null,
                "email": null,
                "password_enc": null,
                "created_at": "2024-01-01T00:00:00Z",
                "updated_at": "2024-01-01T00:00:00Z",
                "project_id": 42
            }"#,
        )
        .unwrap();
        let facts = passkey_facts();
        let victim_seed = b"victim passkey seed";

        let victim_wrapping =
            new_password_passkey_seed_wrapping(&ROOT_KEY, &victim, &facts, victim_seed).unwrap();

        let attacker_facts = PasswordPasskeyFacts {
            normalized_login_identifier: "attacker@example.com",
            decrypted_password_verifier: ATTACKER_PASSWORD_VERIFIER,
            credential_id: b"attacker-credential-id",
            canonical_public_key: b"attacker-canonical-public-key",
            ..passkey_facts()
        };
        assert!(verify_password_passkey_seed_wrapping(
            &ROOT_KEY,
            &attacker,
            &attacker_facts,
            victim_seed,
            &victim_wrapping
        )
        .is_err());
    }

    #[test]
    fn password_passkey_facts_debug_redacts_verifier_identifier_and_raw_bytes() {
        let identifier_marker = "alice-login-marker@example.com";
        let verifier_marker = "$argon2id$v=19$unique-password-verifier-marker";
        let credential_id = [0xDE, 0xAD, 0xBE, 0xEF];
        let public_key = [0xCA, 0xFE, 0xBA, 0xBE];
        let facts = PasswordPasskeyFacts {
            login_identifier_kind: PasswordLoginIdentifierKind::Email,
            normalized_login_identifier: identifier_marker,
            decrypted_password_verifier: verifier_marker,
            rp_id: "maple.ai",
            credential_id: &credential_id,
            canonical_public_key: &public_key,
        };

        let compact = format!("{facts:?}");
        let pretty = format!("{facts:#?}");
        let raw_credential_bytes = format!("{credential_id:?}");
        let raw_public_key_bytes = format!("{public_key:?}");

        for formatted in [&compact, &pretty] {
            assert!(!formatted.contains(identifier_marker));
            assert!(!formatted.contains(verifier_marker));
            assert!(!formatted.contains(&raw_credential_bytes));
            assert!(!formatted.contains(&raw_public_key_bytes));
            assert!(formatted.contains("[redacted]"));
            assert!(formatted.contains("maple.ai"));
            assert!(formatted.contains("credential_id_len"));
            assert!(formatted.contains("canonical_public_key_len"));
        }
    }
}
