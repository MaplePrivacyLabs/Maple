use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use uuid::Uuid;

// Public attestation document types (`GET /attestation/{nonce}`). The client's
// own sessions use Transport V2 and do not fetch this document.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttestationRequest {
    pub nonce: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttestationResponse {
    pub attestation_document: String,
}

// Token Management Types
#[derive(Debug, Clone)]
pub struct TokenPair {
    pub access_token: String,
    pub refresh_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshRequest {
    pub refresh_token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefreshResponse {
    pub access_token: String,
    pub refresh_token: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CredentialUpdateResponse {
    #[serde(default)]
    pub message: String,
    pub access_token: Option<String>,
    pub refresh_token: Option<String>,
}

impl std::fmt::Debug for CredentialUpdateResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialUpdateResponse")
            .field("message", &self.message)
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

// Auth Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LoginCredentials {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<Uuid>,
    pub password: String,
    pub client_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegisterCredentials {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub password: String,
    pub client_id: Uuid,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct LoginResponse {
    pub id: Uuid,
    pub email: Option<String>,
    pub access_token: String,
    pub refresh_token: String,
}

impl std::fmt::Debug for LoginResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginResponse")
            .field("id", &self.id)
            .field("email", &self.email)
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LogoutRequest {
    pub refresh_token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push_device_id: Option<Uuid>,
}

impl std::fmt::Debug for LogoutRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogoutRequest")
            .field("refresh_token", &"[REDACTED]")
            .field("push_device_id", &self.push_device_id)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NullableField<T> {
    #[default]
    Missing,
    Null,
    Value(T),
}

impl<T> NullableField<T> {
    pub fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }

    pub fn null() -> Self {
        Self::Null
    }

    pub fn value(value: T) -> Self {
        Self::Value(value)
    }
}

impl<T> Serialize for NullableField<T>
where
    T: Serialize,
{
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match self {
            Self::Missing | Self::Null => serializer.serialize_none(),
            Self::Value(value) => value.serialize(serializer),
        }
    }
}

impl<'de, T> Deserialize<'de> for NullableField<T>
where
    T: Deserialize<'de>,
{
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Ok(match Option::<T>::deserialize(deserializer)? {
            Some(value) => Self::Value(value),
            None => Self::Null,
        })
    }
}

// OAuth Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthInitRequest {
    pub client_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GithubAuthResponse {
    pub auth_url: String,
    #[serde(alias = "csrf_token")]
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoogleAuthResponse {
    pub auth_url: String,
    #[serde(alias = "csrf_token")]
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppleAuthResponse {
    pub auth_url: String,
    pub state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthCallbackRequest {
    pub code: String,
    pub state: String,
    pub invite_code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppleNativeSignInRequest {
    pub user_identifier: String,
    pub identity_token: String,
    pub client_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub given_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nonce: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
}

// User Profile Types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginMethod {
    Email,
    Github,
    Google,
    Apple,
    Guest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppUser {
    pub id: Uuid,
    pub name: Option<String>,
    pub email: Option<String>,
    pub email_verified: bool,
    pub login_method: LoginMethod,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserResponse {
    pub user: AppUser,
}

// Push Notification Types
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PushPlatform {
    Ios,
    Android,
}

impl PushPlatform {
    pub fn provider(self) -> PushProvider {
        match self {
            Self::Ios => PushProvider::Apns,
            Self::Android => PushProvider::Fcm,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum PushProvider {
    Apns,
    Fcm,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum PushEnvironment {
    Dev,
    #[default]
    Prod,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PushKeyAlgorithm {
    P256EcdhV1,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RegisterPushDeviceRequest {
    pub installation_id: Uuid,
    pub platform: PushPlatform,
    pub provider: PushProvider,
    pub environment: PushEnvironment,
    pub app_id: String,
    pub push_token: String,
    pub notification_public_key: String,
    pub key_algorithm: PushKeyAlgorithm,
    #[serde(default)]
    pub supports_encrypted_preview: bool,
    #[serde(default)]
    pub supports_background_processing: bool,
}

impl RegisterPushDeviceRequest {
    pub fn new(
        installation_id: Uuid,
        platform: PushPlatform,
        environment: PushEnvironment,
        app_id: impl Into<String>,
        push_token: impl Into<String>,
        notification_public_key: impl Into<String>,
    ) -> Self {
        Self {
            installation_id,
            platform,
            provider: platform.provider(),
            environment,
            app_id: app_id.into(),
            push_token: push_token.into(),
            notification_public_key: notification_public_key.into(),
            key_algorithm: PushKeyAlgorithm::P256EcdhV1,
            supports_encrypted_preview: false,
            supports_background_processing: false,
        }
    }

    pub fn supports_encrypted_preview(mut self, supports_encrypted_preview: bool) -> Self {
        self.supports_encrypted_preview = supports_encrypted_preview;
        self
    }

    pub fn supports_background_processing(mut self, supports_background_processing: bool) -> Self {
        self.supports_background_processing = supports_background_processing;
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushDevice {
    pub id: Uuid,
    pub object: String,
    pub installation_id: Uuid,
    pub platform: PushPlatform,
    pub provider: PushProvider,
    pub environment: PushEnvironment,
    pub app_id: String,
    pub key_algorithm: PushKeyAlgorithm,
    pub supports_encrypted_preview: bool,
    pub supports_background_processing: bool,
    pub last_seen_at: DateTime<Utc>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PushDeviceListResponse {
    pub object: String,
    pub data: Vec<PushDevice>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeletedPushDeviceResponse {
    pub id: Uuid,
    pub object: String,
    pub deleted: bool,
}

// Third Party Token Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThirdPartyTokenRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audience: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThirdPartyTokenResponse {
    pub token: String,
}

// Account Management Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordResetRequest {
    pub email: String,
    pub hashed_secret: String,
    pub client_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordResetConfirmRequest {
    pub email: String,
    pub alphanumeric_code: String,
    pub plaintext_secret: String,
    pub new_password: String,
    pub client_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestVerificationCodeRequest {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitiateAccountDeletionRequest {
    pub hashed_secret: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfirmAccountDeletionRequest {
    pub confirmation_code: String,
    pub plaintext_secret: String,
}

/// The emailed reset code and client secret that prove a pending password
/// reset, scoped to one project's account space.
#[derive(Clone, Serialize, Deserialize)]
pub struct PasswordResetProof {
    pub email: String,
    pub alphanumeric_code: String,
    pub plaintext_secret: String,
    pub client_id: Uuid,
}

impl std::fmt::Debug for PasswordResetProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasswordResetProof")
            .field("email", &self.email)
            .field("alphanumeric_code", &"[REDACTED]")
            .field("plaintext_secret", &"[REDACTED]")
            .field("client_id", &self.client_id)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasswordResetOptionsRequest {
    pub proof: PasswordResetProof,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasswordResetOptions {
    pub recovery_enrolled: bool,
    /// True when the account has at least one passkey enrolled. Servers
    /// predating passkey two-factor omit the field.
    #[serde(default)]
    pub passkeys_enrolled: bool,
    pub destructive_reset_available: bool,
}

/// How a V2 password reset completes.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasswordResetCompletion {
    /// Opens the enrolled seed with the recovery code and keeps all encrypted
    /// data. A well-formed but wrong code consumes the reset request.
    Preserve { recovery_code: String },
    /// Opens the enrolled seed with the recovery code, keeps the encrypted
    /// data, and removes every enrolled passkey, leaving a password-only
    /// account. No session is issued; the user signs in with the new
    /// password.
    RecoverPasskeys { recovery_code: String },
    /// Replaces the seed and loses all encrypted data. The server rejects the
    /// request unless `acknowledge_data_loss` is true.
    Destructive { acknowledge_data_loss: bool },
}

impl std::fmt::Debug for PasswordResetCompletion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Preserve { .. } => f
                .debug_struct("Preserve")
                .field("recovery_code", &"[REDACTED]")
                .finish(),
            Self::RecoverPasskeys { .. } => f
                .debug_struct("RecoverPasskeys")
                .field("recovery_code", &"[REDACTED]")
                .finish(),
            Self::Destructive {
                acknowledge_data_loss,
            } => f
                .debug_struct("Destructive")
                .field("acknowledge_data_loss", acknowledge_data_loss)
                .finish(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CompletePasswordResetRequest {
    pub proof: PasswordResetProof,
    pub new_password: String,
    pub mode: PasswordResetCompletion,
    /// Accepts a completion that issues no tokens. Omitted when false, since
    /// servers predating passkey two-factor reject unknown fields.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_tokenless_completion: bool,
}

impl std::fmt::Debug for CompletePasswordResetRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompletePasswordResetRequest")
            .field("proof", &self.proof)
            .field("new_password", &"[REDACTED]")
            .field("mode", &self.mode)
            .field(
                "allow_tokenless_completion",
                &self.allow_tokenless_completion,
            )
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CompletePasswordResetResponse {
    pub message: String,
    /// Absent when the reset kept a passkey-protected account, or discarded
    /// its passkeys; the user then signs in again with the new password.
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    /// True when the reset kept the account's passkeys, so the next sign-in
    /// needs the passkey step again.
    #[serde(default)]
    pub passkey_login_required: Option<bool>,
    /// The reset account. Servers predating passkey two-factor omit it;
    /// tokens are then attributed by their subject.
    #[serde(default)]
    pub user_id: Option<Uuid>,
}

impl std::fmt::Debug for CompletePasswordResetResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompletePasswordResetResponse")
            .field("message", &self.message)
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .field("passkey_login_required", &self.passkey_login_required)
            .field("user_id", &self.user_id)
            .finish()
    }
}

// Recovery Code Types

/// The current password, required as a step-up to enroll, rotate, or disable a
/// recovery code.
#[derive(Clone, Serialize, Deserialize)]
pub struct RecoveryCodePasswordRequest {
    pub current_password: String,
}

impl std::fmt::Debug for RecoveryCodePasswordRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryCodePasswordRequest")
            .field("current_password", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryCodeStatus {
    pub enrolled: bool,
    /// When the current code was issued; replacement starts a new issuance.
    pub issued_at: Option<DateTime<Utc>>,
    /// Last seed-preserving password reset that used the enrolled code.
    pub last_used_at: Option<DateTime<Utc>>,
    pub use_count: i32,
}

/// A newly enrolled or rotated recovery code. The server returns it only once.
#[derive(Clone, Serialize, Deserialize)]
pub struct RecoveryCodeResponse {
    pub recovery_code: String,
}

impl std::fmt::Debug for RecoveryCodeResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryCodeResponse")
            .field("recovery_code", &"[REDACTED]")
            .finish()
    }
}

// Passkey Two-Factor Types

/// Sensitive actions gated by the two-step passkey step-up ceremony. The
/// action is fixed when the ceremony starts and authorizes exactly one call
/// to the matching endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PasskeyStepUpAction {
    RegisterPasskey,
    DeletePasskey,
    ChangePassword,
    RecoveryEnroll,
    RecoveryRotate,
    RecoveryDisable,
}

/// Response of the password step of two-step sign-in (`POST /login/v2`).
/// Accounts without passkeys are signed in immediately; accounts with
/// passkey two-factor return a challenge to finish with
/// [`crate::OpenSecretClient::finish_passkey_login`].
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LoginV2Response {
    Authenticated(LoginResponse),
    PasskeyRequired {
        challenge_id: String,
        /// WebAuthn `PublicKeyCredentialRequestOptions` exactly as served;
        /// pass it to the platform authenticator.
        public_key_options: serde_json::Value,
    },
}

impl std::fmt::Debug for LoginV2Response {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authenticated(response) => {
                f.debug_tuple("Authenticated").field(response).finish()
            }
            Self::PasskeyRequired { .. } => f
                .debug_struct("PasskeyRequired")
                .field("challenge_id", &"[REDACTED]")
                .field("public_key_options", &"[REDACTED]")
                .finish(),
        }
    }
}

/// A started passkey ceremony: the WebAuthn options for the authenticator
/// prompt, and the challenge that identifies the result.
#[derive(Clone, Serialize, Deserialize)]
pub struct PasskeyChallenge {
    pub challenge_id: String,
    /// WebAuthn options (`PublicKeyCredentialRequestOptions` for sign-in and
    /// step-up, `PublicKeyCredentialCreationOptions` for enrollment) exactly
    /// as served.
    pub public_key_options: serde_json::Value,
}

impl std::fmt::Debug for PasskeyChallenge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasskeyChallenge")
            .field("challenge_id", &"[REDACTED]")
            .field("public_key_options", &"[REDACTED]")
            .finish()
    }
}

/// One enrolled passkey.
#[derive(Clone, Serialize, Deserialize)]
pub struct PasskeyMetadata {
    pub id: Uuid,
    pub label: String,
    /// Lowercase algorithm name: `"es384"`, `"es256"`, or `"rs256"`.
    pub cose_alg: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
    pub backup_eligible: bool,
    pub backup_state: bool,
    pub transports: Vec<String>,
}

impl std::fmt::Debug for PasskeyMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasskeyMetadata")
            .field("id", &self.id)
            .field("label", &"[REDACTED]")
            .field("cose_alg", &self.cose_alg)
            .field("created_at", &self.created_at)
            .field("last_used_at", &self.last_used_at)
            .field("backup_eligible", &self.backup_eligible)
            .field("backup_state", &self.backup_state)
            .field("transports", &self.transports)
            .finish()
    }
}

/// Response of `GET /protected/passkeys`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasskeyListResponse {
    pub passkeys: Vec<PasskeyMetadata>,
}

/// Result of finishing a passkey enrollment.
#[derive(Clone, Serialize, Deserialize)]
pub struct PasskeyRegistrationResult {
    pub passkey: PasskeyMetadata,
    pub user_verified: bool,
    /// Present only when enrolling the first passkey, which signs out every
    /// other session and issues a fresh passkey session.
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub refresh_token: Option<String>,
}

impl std::fmt::Debug for PasskeyRegistrationResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasskeyRegistrationResult")
            .field("passkey", &self.passkey)
            .field("user_verified", &self.user_verified)
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &"[REDACTED]")
            .finish()
    }
}

/// A single-use step-up grant scoped to one action, from finishing a step-up
/// ceremony. It expires after `expires_in_seconds`.
#[derive(Clone, Serialize, Deserialize)]
pub struct PasskeyStepUpResult {
    pub step_up_token: String,
    pub action: PasskeyStepUpAction,
    pub passkey_id: Uuid,
    pub expires_in_seconds: u64,
}

impl std::fmt::Debug for PasskeyStepUpResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PasskeyStepUpResult")
            .field("step_up_token", &"[REDACTED]")
            .field("action", &self.action)
            .field("passkey_id", &self.passkey_id)
            .field("expires_in_seconds", &self.expires_in_seconds)
            .finish()
    }
}

/// Result of deleting a passkey. Deleting the last passkey turns the account
/// back into a password-only account; the server re-issues credentials for
/// the calling session, which the client installs.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PasskeyDeleteResult {
    pub deleted_id: Uuid,
    pub remaining_passkeys: usize,
    pub revoked_sessions: u64,
    /// Whether the deletion revoked this client's session. When it did and no
    /// replacement was issued, the client is now signed out. A server that
    /// predates this field is treated as having revoked it.
    pub current_session_revoked: bool,
}

/// Authorizes enrolling a passkey: the signed-in account's current password
/// for a first passkey, or a single-use step-up token from
/// [`crate::OpenSecretClient::finish_passkey_step_up`] with the
/// `register_passkey` action for additional passkeys on a passkey two-factor
/// account.
#[derive(Clone)]
pub enum PasskeyRegistrationAuthorization {
    CurrentPassword(String),
    StepUpToken(String),
}

impl std::fmt::Debug for PasskeyRegistrationAuthorization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CurrentPassword(_) => f
                .debug_struct("CurrentPassword")
                .field("current_password", &"[REDACTED]")
                .finish(),
            Self::StepUpToken(_) => f
                .debug_struct("StepUpToken")
                .field("step_up_token", &"[REDACTED]")
                .finish(),
        }
    }
}

// API Key Management Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKey {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_id: Option<Uuid>,
    pub name: String,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyListResponse {
    pub keys: Vec<ApiKey>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyCreateRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyCreateResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public_id: Option<Uuid>,
    pub key: String, // UUID format with dashes, only returned on creation
    pub name: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    pub id: Uuid,
    pub object: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    pub pinned: bool,
    pub created_at: i64,
    pub last_activity_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConversationCreateRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConversationUpdateRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
    #[serde(default, skip_serializing_if = "NullableField::is_missing")]
    pub project_id: NullableField<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

impl ConversationUpdateRequest {
    pub fn is_empty(&self) -> bool {
        self.metadata.is_none() && self.project_id.is_missing() && self.pinned.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConversationsListParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unassigned_project: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationsListResponse {
    pub object: String,
    pub data: Vec<Conversation>,
    pub first_id: Option<Uuid>,
    pub last_id: Option<Uuid>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationsDeleteResponse {
    pub object: String,
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchDeleteConversationsRequest {
    pub ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchDeleteItemResult {
    pub id: String,
    pub object: String,
    pub deleted: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchDeleteConversationsResponse {
    pub object: String,
    pub data: Vec<BatchDeleteItemResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchUpdateConversationProjectRequest {
    pub ids: Vec<Uuid>,
    pub project_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchUpdateConversationProjectResponse {
    pub success: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationProject {
    pub id: Uuid,
    pub object: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationProjectListItem {
    pub id: Uuid,
    pub object: String,
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationProjectsListResponse {
    pub object: String,
    pub data: Vec<ConversationProjectListItem>,
    pub first_id: Option<Uuid>,
    pub last_id: Option<Uuid>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConversationProjectCreateRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConversationProjectUpdateRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "NullableField::is_missing")]
    pub instructions: NullableField<String>,
}

impl ConversationProjectUpdateRequest {
    pub fn is_empty(&self) -> bool {
        self.name.is_none() && self.instructions.is_missing()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ConversationProjectListParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<String>,
}

// AI/OpenAI API Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    #[serde(default = "default_model_object")]
    pub object: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    /// Most output tokens a single request can generate (capped by both this
    /// value and the remaining context window after the prompt).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<u64>,
    /// How the model exposes reasoning effort; absent for models that never
    /// reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ModelReasoning>,
}

/// The reasoning controls a model accepts, as published in the catalog
/// `reasoning` object (the same shape OpenRouter publishes).
///
/// Send one of `supported_efforts` as `reasoning_effort` (Chat Completions)
/// or `reasoning.effort` (Responses). `none` turns reasoning off and is only
/// accepted when `mandatory` is false. A model without `supported_efforts`
/// has no tiers: any effort other than `none` turns reasoning on.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelReasoning {
    /// Reasoning cannot be turned off; `none` is rejected.
    #[serde(default)]
    pub mandatory: bool,
    /// The model reasons when a request names no effort.
    #[serde(default)]
    pub default_enabled: bool,
    /// Accepted efforts, highest first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supported_efforts: Option<Vec<String>>,
    /// The effort used when a request names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

impl ModelReasoning {
    /// Whether a request may name this effort for the model.
    pub fn accepts(&self, effort: &str) -> bool {
        if effort == "none" {
            return !self.mandatory;
        }
        self.supported_efforts
            .as_ref()
            .is_none_or(|efforts| efforts.iter().any(|accepted| accepted == effort))
    }
}

/// A catalog entry: model identity plus context and capability metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default = "default_model_object")]
    pub object: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_context_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<CatalogCapabilities>,
    /// Most output tokens a request can receive; see [`Model::max_completion_tokens`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<u64>,
    /// How the model exposes reasoning effort; absent for models that never
    /// reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ModelReasoning>,
    /// `false` while the server lists a model it does not serve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deprecated: Option<bool>,
    /// `false` for a model Maple Work does not offer for new tasks; absent on
    /// servers that predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_in_agent: Option<bool>,
    /// The id of the [`CatalogGroup`] the model lists under; absent for a
    /// model without one and on servers that predate groups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    /// Marks to show beside the model's name, such as `Popular`. The strings
    /// are stable keys a client may translate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub badges: Vec<String>,
    /// Fast-tier variant metadata when offered on this plan or as an upsell;
    /// absent on servers that predate fast variants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_variant: Option<CatalogFastVariant>,
    /// Base model id when this entry is a variant (such as a fast tier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_of: Option<String>,
    /// Variant role when `variant_of` is set (for example `"fast"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant_kind: Option<String>,
}

/// Fast-tier variant metadata advertised on a base model in `/v1/models/catalog`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogFastVariant {
    pub model_id: String,
    #[serde(default)]
    pub available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_multiplier: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_plan: Option<String>,
    #[serde(default)]
    pub experimental: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub badges: Vec<String>,
}

/// A section of the model picker. Clients translate the heading by `id` and
/// show `label` for an id they have no translation for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogGroup {
    pub id: String,
    /// The English heading.
    pub label: String,
}

/// Capability flags a catalog entry advertises.
///
/// Mirrors the server and TypeScript SDK `ModelCapabilities` contract.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogCapabilities {
    #[serde(default)]
    pub chat: bool,
    #[serde(default)]
    pub vision: bool,
    #[serde(default)]
    pub reasoning: bool,
    #[serde(default)]
    pub tool_use: bool,
}

/// A catalog alias resolving to a concrete model id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogAlias {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<CatalogCapabilities>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<u64>,
    /// The reasoning controls every model the alias may resolve to accepts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ModelReasoning>,
}

/// Default alias assignments from the catalog.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub powerful: Option<String>,
    /// The concrete model Maple Work suggests for a new task; absent on
    /// servers that predate it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// One voice endpoint the catalog advertises.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogAudioEndpoint {
    #[serde(default)]
    pub available: bool,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// The catalog's voice endpoints.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CatalogAudio {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcription: Option<CatalogAudioEndpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speech: Option<CatalogAudioEndpoint>,
}

/// The full model catalog from `/v1/models/catalog`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelCatalogResponse {
    pub object: String,
    pub data: Vec<CatalogModel>,
    /// The picker's sections in display order; empty on servers that predate
    /// groups.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<CatalogGroup>,
    #[serde(default)]
    pub aliases: Vec<CatalogAlias>,
    #[serde(default)]
    pub defaults: CatalogDefaults,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<CatalogAudio>,
}

fn default_model_object() -> String {
    "model".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsResponse {
    pub object: String,
    pub data: Vec<Model>,
}

// Tool Calling Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tool {
    #[serde(rename = "type")]
    pub tool_type: String,
    pub function: Function,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Function {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub parameters: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub tool_type: String,
    pub function: FunctionCall,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    #[serde(default)]
    pub content: Value, // Now accepts both string and array formats
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<ToolCall>>,
    /// The model's reasoning. Maple returns it in this field on every route;
    /// replaying it on an assistant message is accepted by every model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// The older spelling some OpenAI-compatible servers use. Maple never sends
    /// it; it stays readable and replayable for other servers and history
    /// recorded before `reasoning` existed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_content: Option<String>,
}

impl ChatMessage {
    /// The reasoning text, from whichever field is populated.
    pub fn reasoning_text(&self) -> Option<&str> {
        self.reasoning
            .as_deref()
            .or(self.reasoning_content.as_deref())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatCompletionRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    /// One of the model's catalog `reasoning.supported_efforts`, or `none`
    /// where reasoning is not mandatory. An unsupported value on an explicit
    /// model is rejected with OpenAI's `unsupported_value` error.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Tool>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StreamOptions {
    pub include_usage: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatCompletionResponse {
    pub id: String,
    pub object: String,
    pub created: i64,
    pub model: String,
    pub choices: Vec<ChatChoice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatChoice {
    pub index: i32,
    pub message: ChatMessage,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Usage {
    pub prompt_tokens: i32,
    pub completion_tokens: i32,
    pub total_tokens: i32,
}

// Streaming types - transparent Value wrapper for full passthrough of any backend JSON.
// This avoids deserialization failures when LLMs send null fields in streaming tool_call
// deltas or introduce new fields the SDK doesn't know about yet.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ChatCompletionChunk(pub Value);

// Embeddings Types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingRequest {
    pub input: EmbeddingInput,
    #[serde(default = "default_embedding_model")]
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub encoding_format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

fn default_embedding_model() -> String {
    "nomic-embed-text".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EmbeddingInput {
    Single(String),
    Multiple(Vec<String>),
}

impl From<String> for EmbeddingInput {
    fn from(s: String) -> Self {
        EmbeddingInput::Single(s)
    }
}

impl From<&str> for EmbeddingInput {
    fn from(s: &str) -> Self {
        EmbeddingInput::Single(s.to_string())
    }
}

impl From<Vec<String>> for EmbeddingInput {
    fn from(v: Vec<String>) -> Self {
        EmbeddingInput::Multiple(v)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingResponse {
    pub object: String,
    pub data: Vec<EmbeddingData>,
    pub model: String,
    pub usage: EmbeddingUsage,
}

/// An embedding vector in the representation requested by `encoding_format`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum EmbeddingVector {
    Float(Vec<f64>),
    Base64(String),
}

impl EmbeddingVector {
    pub fn as_floats(&self) -> Option<&[f64]> {
        match self {
            Self::Float(values) => Some(values),
            Self::Base64(_) => None,
        }
    }

    pub fn as_base64(&self) -> Option<&str> {
        match self {
            Self::Float(_) => None,
            Self::Base64(value) => Some(value),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingData {
    pub object: String,
    pub index: i32,
    pub embedding: EmbeddingVector,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbeddingUsage {
    pub prompt_tokens: i32,
    pub total_tokens: i32,
}

// Web API Types

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchWorkflow {
    #[default]
    Search,
    Images,
    Videos,
    News,
    Podcasts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchTimeRelative {
    Day,
    Week,
    Month,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchLens {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sites_included: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sites_excluded: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords_included: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keywords_excluded: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_relative: Option<WebSearchTimeRelative>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_region: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchFilters {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebSearchRequest {
    pub query: String,
    /// Search result class. The server defaults to [`WebSearchWorkflow::Search`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workflow: Option<WebSearchWorkflow>,
    /// One-based result page, from 1 through 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u8>,
    /// Maximum results to return, from 1 through 50. The server defaults to 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<u16>,
    /// Whether to omit potentially unsafe content. The server defaults to true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub safe_search: Option<bool>,
    /// Search collection timeout in seconds, from 0.5 through 4.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lens_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lens: Option<WebSearchLens>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filters: Option<WebSearchFilters>,
}

impl WebSearchRequest {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            workflow: None,
            page: None,
            limit: None,
            safe_search: None,
            timeout: None,
            lens_id: None,
            lens: None,
            filters: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchResult {
    pub category: String,
    pub url: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    pub results: Vec<WebSearchResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebExtractRequest {
    /// Public HTTPS URLs to extract, from 1 through 10 entries.
    pub urls: Vec<String>,
    /// Bulk extraction timeout in seconds, from 0.5 through 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout: Option<f64>,
}

impl WebExtractRequest {
    pub fn new(urls: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            urls: urls.into_iter().map(Into::into).collect(),
            timeout: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebExtractPageError {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebExtractPage {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<WebExtractPageError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebExtractResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    pub pages: Vec<WebExtractPage>,
}

/// Depth/speed tier for Web Search V2 (`POST /v2/web/search`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebSearchV2Type {
    /// Fastest cached-index mode (default).
    #[default]
    Lite,
    /// Balanced retrieval with live-crawl freshness support.
    Auto,
    /// Multi-step deep retrieval reserved for hard research queries.
    Deep,
}

/// Optional vertical filter for Web Search V2 (`POST /v2/web/search`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WebSearchV2Category {
    News,
    Publication,
    Company,
    People,
    PersonalSite,
    FinancialReport,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchV2Request {
    pub query: String,
    /// Optional broader task goal or recency preference to guide ranking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<String>,
    /// Search depth/speed tier. Defaults to [`WebSearchV2Type::Lite`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_type: Option<WebSearchV2Type>,
    /// Number of results to return, from 1 through 10. Defaults to 10.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub num_results: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<WebSearchV2Category>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_domains: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude_domains: Option<Vec<String>>,
    /// Inclusive lower publication date bound in `YYYY-MM-DD` format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_after: Option<String>,
    /// Inclusive upper publication date bound in `YYYY-MM-DD` format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub published_before: Option<String>,
    /// Optional page-content cache recrawl threshold in hours (`-1` cached, `0` live crawl, `1..=720`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freshness_hours: Option<i32>,
}

impl WebSearchV2Request {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            objective: None,
            search_type: None,
            num_results: None,
            category: None,
            include_domains: None,
            exclude_domains: None,
            published_after: None,
            published_before: None,
            freshness_hours: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchV2Result {
    pub url: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default)]
    pub highlights: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchV2Response {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    pub results: Vec<WebSearchV2Result>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebContentsV2Request {
    /// Public HTTPS URLs to fetch, from 1 through 10 entries.
    pub urls: Vec<String>,
    /// Optional cache freshness in hours (`-1` cached, `0` live crawl, `1..=720`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freshness_hours: Option<i32>,
    /// Optional per-page text character limit (`500..=30000`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_characters: Option<usize>,
}

impl WebContentsV2Request {
    pub fn new(urls: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            urls: urls.into_iter().map(Into::into).collect(),
            freshness_hours: None,
            max_characters: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WebContentSource {
    Cached,
    Live,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebContentPage {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<WebContentSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<WebExtractPageError>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebContentsV2Response {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    pub pages: Vec<WebContentPage>,
}

// Agent API Types

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentChatRequest {
    pub input: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct InitMainAgentRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitMainAgentResponse {
    pub id: Uuid,
    pub object: String,
    pub kind: String,
    pub conversation_id: Uuid,
    pub display_name: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub messages: Vec<ConversationItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSubagentRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub purpose: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SetMessageReactionRequest {
    pub emoji: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MainAgentResponse {
    pub id: Uuid,
    pub object: String,
    pub kind: String,
    pub conversation_id: Uuid,
    pub display_name: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentResponse {
    pub id: Uuid,
    pub object: String,
    pub kind: String,
    pub conversation_id: Uuid,
    pub display_name: String,
    pub purpose: String,
    pub created_by: String,
    pub created_at: i64,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AgentItemsListParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ListSubagentsParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub order: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ConversationContent {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "input_text")]
    InputText { text: String },
    #[serde(rename = "output_text")]
    OutputText { text: String },
    #[serde(rename = "input_image")]
    InputImage { image_url: String },
    #[serde(rename = "input_file")]
    InputFile { filename: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ReasoningContentItem {
    #[serde(rename = "text")]
    Text { text: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ConversationItem {
    #[serde(rename = "message")]
    Message {
        id: Uuid,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        role: String,
        content: Vec<ConversationContent>,
        #[serde(skip_serializing_if = "Option::is_none")]
        reaction: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        created_at: Option<i64>,
    },
    #[serde(rename = "function_call")]
    FunctionToolCall {
        id: Uuid,
        call_id: Uuid,
        name: String,
        arguments: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        created_at: Option<i64>,
    },
    #[serde(rename = "function_call_output")]
    FunctionToolCallOutput {
        id: Uuid,
        call_id: Uuid,
        output: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        created_at: Option<i64>,
    },
    #[serde(rename = "reasoning")]
    Reasoning {
        id: Uuid,
        content: Vec<ReasoningContentItem>,
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        created_at: Option<i64>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentItemsListResponse {
    pub object: String,
    pub data: Vec<ConversationItem>,
    pub first_id: Option<Uuid>,
    pub last_id: Option<Uuid>,
    pub has_more: bool,
}

pub type ConversationItemsResponse = AgentItemsListResponse;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubagentListResponse {
    pub object: String,
    pub data: Vec<SubagentResponse>,
    pub first_id: Option<Uuid>,
    pub last_id: Option<Uuid>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeletedObjectResponse {
    pub id: Uuid,
    pub object: String,
    pub deleted: bool,
}

// Agent SSE event types
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentMessageEvent {
    pub message_id: Uuid,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentReactionEvent {
    pub item_id: Uuid,
    pub emoji: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTypingEvent {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentDoneEvent {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentErrorEvent {
    pub error: String,
}

/// Parsed SSE event from the agent chat stream
#[derive(Debug, Clone)]
pub enum AgentSseEvent {
    Message(AgentMessageEvent),
    Reaction(AgentReactionEvent),
    Typing(AgentTypingEvent),
    Done(AgentDoneEvent),
    Error(AgentErrorEvent),
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_preserves_optional_model_and_alias_labels() {
        let catalog: super::ModelCatalogResponse = serde_json::from_value(serde_json::json!({
            "object": "list",
            "data": [
                {"id": "model-a", "short_name": "Compact", "display_name": "Full name"},
                {"id": "legacy-model"}
            ],
            "aliases": [
                {"id": "auto:quick", "short_name": "Quick", "label": "Automatic quick"},
                {"id": "legacy-alias"}
            ]
        }))
        .unwrap();
        assert_eq!(catalog.data[0].short_name.as_deref(), Some("Compact"));
        assert_eq!(catalog.data[0].display_name.as_deref(), Some("Full name"));
        assert_eq!(catalog.aliases[0].short_name.as_deref(), Some("Quick"));
        assert_eq!(catalog.aliases[0].label.as_deref(), Some("Automatic quick"));
        assert!(catalog.data[1].short_name.is_none());
        assert!(catalog.data[1].display_name.is_none());
        assert!(catalog.aliases[1].short_name.is_none());
        assert!(catalog.aliases[1].label.is_none());
        let serialized = serde_json::to_value(catalog).unwrap();
        assert_eq!(serialized["data"][0]["short_name"], "Compact");
        assert!(serialized["data"][1].get("short_name").is_none());
        assert!(serialized["aliases"][1].get("label").is_none());
    }

    #[test]
    fn catalog_preserves_optional_fast_variant_metadata() {
        let catalog: super::ModelCatalogResponse = serde_json::from_value(serde_json::json!({
            "object": "list",
            "data": [
                {
                    "id": "deepseek-v4-1-flash-1214",
                    "fast_variant": {
                        "model_id": "deepseek-v4-1-flash-1214-fast",
                        "available": true,
                        "speed_multiplier": 3.0,
                        "speed_label": "~3x",
                        "required_plan": "max",
                        "experimental": true,
                        "badges": ["Experimental"]
                    }
                },
                {
                    "id": "deepseek-v4-1-flash-1214-fast",
                    "variant_of": "deepseek-v4-1-flash-1214",
                    "variant_kind": "fast"
                },
                {
                    "id": "legacy-model"
                }
            ],
            "aliases": []
        }))
        .unwrap();

        let fast = catalog.data[0].fast_variant.as_ref().unwrap();
        assert_eq!(fast.model_id, "deepseek-v4-1-flash-1214-fast");
        assert!(fast.available);
        assert_eq!(fast.speed_multiplier, Some(3.0));
        assert_eq!(fast.speed_label.as_deref(), Some("~3x"));
        assert_eq!(fast.required_plan.as_deref(), Some("max"));
        assert!(fast.experimental);
        assert_eq!(fast.badges, vec!["Experimental"]);

        assert_eq!(
            catalog.data[1].variant_of.as_deref(),
            Some("deepseek-v4-1-flash-1214")
        );
        assert_eq!(catalog.data[1].variant_kind.as_deref(), Some("fast"));

        assert!(catalog.data[2].fast_variant.is_none());
        assert!(catalog.data[2].variant_of.is_none());
        assert!(catalog.data[2].variant_kind.is_none());

        let serialized = serde_json::to_value(&catalog).unwrap();
        assert_eq!(
            serialized["data"][0]["fast_variant"]["model_id"],
            "deepseek-v4-1-flash-1214-fast"
        );
        assert_eq!(serialized["data"][1]["variant_kind"], "fast");
        assert!(serialized["data"][2].get("fast_variant").is_none());
        assert!(serialized["data"][2].get("variant_of").is_none());
    }

    use super::*;
    use serde_json::json;

    fn reset_proof() -> PasswordResetProof {
        PasswordResetProof {
            email: "user@example.test".to_string(),
            alphanumeric_code: "ABCD1234".to_string(),
            plaintext_secret: "client-reset-secret".to_string(),
            client_id: Uuid::nil(),
        }
    }

    #[test]
    fn password_reset_completion_matches_the_server_wire_shape() {
        let proof = json!({
            "email": "user@example.test",
            "alphanumeric_code": "ABCD1234",
            "plaintext_secret": "client-reset-secret",
            "client_id": Uuid::nil(),
        });
        let preserve = CompletePasswordResetRequest {
            proof: reset_proof(),
            new_password: "new-password".to_string(),
            mode: PasswordResetCompletion::Preserve {
                recovery_code: "MPLRC1-CODE".to_string(),
            },
            allow_tokenless_completion: false,
        };
        assert_eq!(
            serde_json::to_value(&preserve).unwrap(),
            json!({
                "proof": proof,
                "new_password": "new-password",
                "mode": {"preserve": {"recovery_code": "MPLRC1-CODE"}},
            })
        );

        let destructive = CompletePasswordResetRequest {
            mode: PasswordResetCompletion::Destructive {
                acknowledge_data_loss: true,
            },
            ..preserve
        };
        assert!(serde_json::to_value(&destructive)
            .unwrap()
            .get("allow_tokenless_completion")
            .is_none());
        assert_eq!(
            serde_json::to_value(&destructive).unwrap()["mode"],
            json!({"destructive": {"acknowledge_data_loss": true}})
        );

        // Older servers reject unknown fields, so the flag only appears when set.
        let tokenless = CompletePasswordResetRequest {
            allow_tokenless_completion: true,
            ..destructive
        };
        assert_eq!(
            serde_json::to_value(&tokenless).unwrap()["allow_tokenless_completion"],
            json!(true)
        );

        assert_eq!(
            serde_json::to_value(PasswordResetOptionsRequest {
                proof: reset_proof()
            })
            .unwrap(),
            json!({ "proof": proof })
        );
    }

    #[test]
    fn recovery_status_accepts_unenrolled_and_enrolled_responses() {
        let unenrolled: RecoveryCodeStatus = serde_json::from_value(json!({
            "enrolled": false,
            "issued_at": null,
            "last_used_at": null,
            "use_count": 0,
        }))
        .unwrap();
        assert!(!unenrolled.enrolled);
        assert!(unenrolled.issued_at.is_none());

        let enrolled: RecoveryCodeStatus = serde_json::from_value(json!({
            "enrolled": true,
            "issued_at": "2026-11-01T12:00:00Z",
            "last_used_at": "2026-11-02T08:30:00.123456Z",
            "use_count": 1,
        }))
        .unwrap();
        assert!(enrolled.enrolled);
        assert!(enrolled.last_used_at.is_some());
        assert_eq!(enrolled.use_count, 1);
    }

    #[test]
    fn recovery_secrets_are_redacted_from_debug_output() {
        let secrets = [
            "MPLRC1-SECRET",
            "ABCD1234",
            "client-reset-secret",
            "new-password",
            "current-password",
            "reset-access-token",
            "reset-refresh-token",
        ];
        let debug = format!(
            "{:?} {:?} {:?} {:?}",
            CompletePasswordResetRequest {
                proof: reset_proof(),
                new_password: "new-password".to_string(),
                mode: PasswordResetCompletion::Preserve {
                    recovery_code: "MPLRC1-SECRET".to_string(),
                },
                allow_tokenless_completion: false,
            },
            RecoveryCodePasswordRequest {
                current_password: "current-password".to_string(),
            },
            RecoveryCodeResponse {
                recovery_code: "MPLRC1-SECRET".to_string(),
            },
            CompletePasswordResetResponse {
                message: "Password reset successful.".to_string(),
                access_token: Some("reset-access-token".to_string()),
                refresh_token: Some("reset-refresh-token".to_string()),
                passkey_login_required: None,
                user_id: None,
            },
        );
        for secret in secrets {
            assert!(!debug.contains(secret), "Debug output leaked {secret}");
        }
    }

    #[test]
    fn auth_and_passkey_responses_redact_secrets_and_labels_in_debug() {
        let login_access = "login-access-token-marker";
        let login_refresh = "login-refresh-token-marker";
        let v2_challenge_id = "login-v2-challenge-id-marker";
        let v2_webauthn_challenge = "login-v2-webauthn-challenge-marker";
        let ceremony_challenge_id = "ceremony-challenge-id-marker";
        let ceremony_webauthn_challenge = "ceremony-webauthn-challenge-marker";
        let update_access = "credential-update-access-marker";
        let update_refresh = "credential-update-refresh-marker";
        let passkey_label = "my-personal-yubikey-label-marker";
        let reg_access = "passkey-register-access-marker";
        let reg_refresh = "passkey-register-refresh-marker";

        let user_id = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let timestamp = DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let login = LoginResponse {
            id: user_id,
            email: Some("alice@example.com".to_string()),
            access_token: login_access.to_string(),
            refresh_token: login_refresh.to_string(),
        };
        let login_v2_auth = LoginV2Response::Authenticated(login.clone());
        let login_v2_passkey = LoginV2Response::PasskeyRequired {
            challenge_id: v2_challenge_id.to_string(),
            public_key_options: json!({
                "challenge": v2_webauthn_challenge,
                "rpId": "maple.ai",
            }),
        };
        let challenge = PasskeyChallenge {
            challenge_id: ceremony_challenge_id.to_string(),
            public_key_options: json!({
                "challenge": ceremony_webauthn_challenge,
                "rpId": "maple.ai",
            }),
        };
        let credential_update = CredentialUpdateResponse {
            message: "Password updated.".to_string(),
            access_token: Some(update_access.to_string()),
            refresh_token: Some(update_refresh.to_string()),
        };
        let passkey_metadata = PasskeyMetadata {
            id: user_id,
            label: passkey_label.to_string(),
            cose_alg: "es256".to_string(),
            created_at: timestamp,
            last_used_at: Some(timestamp),
            backup_eligible: true,
            backup_state: false,
            transports: vec!["internal".to_string()],
        };
        let registration_result = PasskeyRegistrationResult {
            passkey: passkey_metadata.clone(),
            user_verified: true,
            access_token: Some(reg_access.to_string()),
            refresh_token: Some(reg_refresh.to_string()),
        };

        let markers = [
            login_access,
            login_refresh,
            v2_challenge_id,
            v2_webauthn_challenge,
            ceremony_challenge_id,
            ceremony_webauthn_challenge,
            update_access,
            update_refresh,
            passkey_label,
            reg_access,
            reg_refresh,
        ];

        for formatted in [
            format!("{login:?}"),
            format!("{login:#?}"),
            format!("{login_v2_auth:?}"),
            format!("{login_v2_auth:#?}"),
            format!("{login_v2_passkey:?}"),
            format!("{login_v2_passkey:#?}"),
            format!("{challenge:?}"),
            format!("{challenge:#?}"),
            format!("{credential_update:?}"),
            format!("{credential_update:#?}"),
            format!("{passkey_metadata:?}"),
            format!("{passkey_metadata:#?}"),
            format!("{registration_result:?}"),
            format!("{registration_result:#?}"),
        ] {
            for marker in markers {
                assert!(
                    !formatted.contains(marker),
                    "Debug output leaked {marker}: {formatted}"
                );
            }
            assert!(
                formatted.contains("[REDACTED]"),
                "expected [REDACTED] marker in Debug output: {formatted}"
            );
        }
    }

    #[test]
    fn auth_and_passkey_types_preserve_json_wire_serialization() {
        let user_id = Uuid::parse_str("11111111-2222-3333-4444-555555555555").unwrap();
        let timestamp = DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);

        let login = LoginResponse {
            id: user_id,
            email: Some("alice@example.com".to_string()),
            access_token: "wire-access".to_string(),
            refresh_token: "wire-refresh".to_string(),
        };
        let login_json = serde_json::to_value(&login).unwrap();
        assert_eq!(
            login_json,
            json!({
                "id": "11111111-2222-3333-4444-555555555555",
                "email": "alice@example.com",
                "access_token": "wire-access",
                "refresh_token": "wire-refresh",
            })
        );
        let decoded_login: LoginResponse = serde_json::from_value(login_json).unwrap();
        assert_eq!(decoded_login.access_token, "wire-access");
        assert_eq!(decoded_login.refresh_token, "wire-refresh");

        let v2_auth_json =
            serde_json::to_value(LoginV2Response::Authenticated(login.clone())).unwrap();
        assert_eq!(v2_auth_json["status"], "authenticated");
        assert_eq!(v2_auth_json["access_token"], "wire-access");
        assert_eq!(v2_auth_json["refresh_token"], "wire-refresh");

        let v2_passkey = LoginV2Response::PasskeyRequired {
            challenge_id: "wire-challenge-id".to_string(),
            public_key_options: json!({ "challenge": "wire-webauthn-challenge" }),
        };
        let v2_passkey_json = serde_json::to_value(&v2_passkey).unwrap();
        assert_eq!(
            v2_passkey_json,
            json!({
                "status": "passkey_required",
                "challenge_id": "wire-challenge-id",
                "public_key_options": { "challenge": "wire-webauthn-challenge" },
            })
        );
        let decoded_v2: LoginV2Response = serde_json::from_value(v2_passkey_json).unwrap();
        match decoded_v2 {
            LoginV2Response::PasskeyRequired {
                challenge_id,
                public_key_options,
            } => {
                assert_eq!(challenge_id, "wire-challenge-id");
                assert_eq!(public_key_options["challenge"], "wire-webauthn-challenge");
            }
            LoginV2Response::Authenticated(_) => panic!("expected PasskeyRequired variant"),
        }

        let challenge = PasskeyChallenge {
            challenge_id: "wire-ceremony-id".to_string(),
            public_key_options: json!({ "challenge": "wire-ceremony-challenge" }),
        };
        let challenge_json = serde_json::to_value(&challenge).unwrap();
        assert_eq!(
            challenge_json,
            json!({
                "challenge_id": "wire-ceremony-id",
                "public_key_options": { "challenge": "wire-ceremony-challenge" },
            })
        );
        let decoded_challenge: PasskeyChallenge = serde_json::from_value(challenge_json).unwrap();
        assert_eq!(decoded_challenge.challenge_id, "wire-ceremony-id");

        let update = CredentialUpdateResponse {
            message: "Password updated.".to_string(),
            access_token: Some("wire-update-access".to_string()),
            refresh_token: Some("wire-update-refresh".to_string()),
        };
        let update_json = serde_json::to_value(&update).unwrap();
        assert_eq!(
            update_json,
            json!({
                "message": "Password updated.",
                "access_token": "wire-update-access",
                "refresh_token": "wire-update-refresh",
            })
        );
        let decoded_update: CredentialUpdateResponse = serde_json::from_value(update_json).unwrap();
        assert_eq!(
            decoded_update.access_token.as_deref(),
            Some("wire-update-access")
        );
        assert_eq!(
            decoded_update.refresh_token.as_deref(),
            Some("wire-update-refresh")
        );

        let metadata = PasskeyMetadata {
            id: user_id,
            label: "Work YubiKey 5".to_string(),
            cose_alg: "es256".to_string(),
            created_at: timestamp,
            last_used_at: Some(timestamp),
            backup_eligible: true,
            backup_state: false,
            transports: vec!["internal".to_string()],
        };
        let metadata_json = serde_json::to_value(&metadata).unwrap();
        assert_eq!(metadata_json["label"], "Work YubiKey 5");
        let decoded_metadata: PasskeyMetadata = serde_json::from_value(metadata_json).unwrap();
        assert_eq!(decoded_metadata.label, "Work YubiKey 5");
    }

    #[test]
    fn nullable_field_request_serialization_distinguishes_missing_and_null() {
        let conversation_update = ConversationUpdateRequest::default();
        assert!(conversation_update.is_empty());
        assert_eq!(
            serde_json::to_value(&conversation_update).unwrap(),
            json!({})
        );

        let conversation_update = ConversationUpdateRequest {
            project_id: NullableField::null(),
            ..Default::default()
        };
        assert!(!conversation_update.is_empty());
        assert_eq!(
            serde_json::to_value(&conversation_update).unwrap(),
            json!({ "project_id": null })
        );

        let project_update = ConversationProjectUpdateRequest {
            instructions: NullableField::null(),
            ..Default::default()
        };
        assert!(!project_update.is_empty());
        assert_eq!(
            serde_json::to_value(&project_update).unwrap(),
            json!({ "instructions": null })
        );
    }

    #[test]
    fn batch_update_project_request_serializes_none_as_explicit_null() {
        let request = BatchUpdateConversationProjectRequest {
            ids: vec![Uuid::parse_str("550e8400-e29b-41d4-a716-446655440000").unwrap()],
            project_id: None,
        };

        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            json!({
                "ids": ["550e8400-e29b-41d4-a716-446655440000"],
                "project_id": null
            })
        );
    }

    #[test]
    fn credential_update_response_tolerates_missing_message() {
        let response: CredentialUpdateResponse =
            serde_json::from_value(json!({ "access_token": "new-access" })).unwrap();

        assert_eq!(response.message, "");
        assert_eq!(response.access_token.as_deref(), Some("new-access"));
        assert_eq!(response.refresh_token, None);
    }

    #[test]
    fn web_requests_omit_unspecified_options() {
        let search = WebSearchRequest::new("maple privacy");
        assert_eq!(
            serde_json::to_value(search).unwrap(),
            json!({ "query": "maple privacy" })
        );

        let extract = WebExtractRequest::new(["https://example.com/article"]);
        assert_eq!(
            serde_json::to_value(extract).unwrap(),
            json!({ "urls": ["https://example.com/article"] })
        );
    }

    #[test]
    fn web_responses_tolerate_absent_optional_fields() {
        let search: WebSearchResponse = serde_json::from_value(json!({
            "results": [{
                "category": "search",
                "url": "https://example.com",
                "title": "Example"
            }]
        }))
        .unwrap();
        assert_eq!(search.trace_id, None);
        assert_eq!(search.results[0].snippet, None);
        assert_eq!(search.results[0].published_at, None);

        let extract: WebExtractResponse = serde_json::from_value(json!({
            "pages": [{ "url": "https://example.com" }]
        }))
        .unwrap();
        assert_eq!(extract.trace_id, None);
        assert_eq!(extract.pages[0].markdown, None);
        assert_eq!(extract.pages[0].error, None);
    }

    #[test]
    fn web_v2_requests_omit_unspecified_options_and_serialize_enums() {
        let search = WebSearchV2Request::new("maple privacy");
        assert_eq!(
            serde_json::to_value(search).unwrap(),
            json!({ "query": "maple privacy" })
        );

        let full_search = WebSearchV2Request {
            query: "rust release notes".to_string(),
            objective: Some("Prefer the latest official Rust release notes".to_string()),
            search_type: Some(WebSearchV2Type::Auto),
            num_results: Some(5),
            category: Some(WebSearchV2Category::Publication),
            include_domains: Some(vec!["rust-lang.org".to_string()]),
            exclude_domains: Some(vec!["spam.example".to_string()]),
            published_after: Some("2026-01-01".to_string()),
            published_before: Some("2026-12-31".to_string()),
            freshness_hours: Some(24),
        };
        assert_eq!(
            serde_json::to_value(full_search).unwrap(),
            json!({
                "query": "rust release notes",
                "objective": "Prefer the latest official Rust release notes",
                "search_type": "auto",
                "num_results": 5,
                "category": "publication",
                "include_domains": ["rust-lang.org"],
                "exclude_domains": ["spam.example"],
                "published_after": "2026-01-01",
                "published_before": "2026-12-31",
                "freshness_hours": 24
            })
        );

        let contents =
            WebContentsV2Request::new(["https://example.com/a", "https://example.com/b"]);
        assert_eq!(
            serde_json::to_value(contents).unwrap(),
            json!({ "urls": ["https://example.com/a", "https://example.com/b"] })
        );
    }

    #[test]
    fn web_v2_responses_tolerate_absent_optional_fields() {
        let search: WebSearchV2Response = serde_json::from_value(json!({
            "results": [{
                "url": "https://example.com",
                "title": "Example"
            }]
        }))
        .unwrap();
        assert_eq!(search.trace_id, None);
        assert_eq!(search.results[0].published_at, None);
        assert_eq!(search.results[0].author, None);
        assert!(search.results[0].highlights.is_empty());

        let contents: WebContentsV2Response = serde_json::from_value(json!({
            "pages": [{
                "url": "https://example.com",
                "source": "cached",
                "text": "Hello world"
            }]
        }))
        .unwrap();
        assert_eq!(contents.trace_id, None);
        assert_eq!(contents.pages[0].source, Some(WebContentSource::Cached));
        assert_eq!(contents.pages[0].text.as_deref(), Some("Hello world"));
        assert_eq!(contents.pages[0].error, None);
    }

    #[test]
    fn embedding_response_deserializes_float_vectors() {
        let response: EmbeddingResponse = serde_json::from_value(json!({
            "object": "list",
            "data": [{
                "object": "embedding",
                "index": 0,
                "embedding": [0.1, 0.2, 0.3]
            }],
            "model": "nomic-embed-text",
            "usage": { "prompt_tokens": 4, "total_tokens": 4 }
        }))
        .unwrap();

        assert_eq!(
            response.data[0].embedding,
            EmbeddingVector::Float(vec![0.1, 0.2, 0.3])
        );
        assert_eq!(
            response.data[0].embedding.as_floats(),
            Some([0.1, 0.2, 0.3].as_slice())
        );
        assert_eq!(response.data[0].embedding.as_base64(), None);
        assert_eq!(
            serde_json::to_value(&response).unwrap()["data"][0]["embedding"],
            json!([0.1, 0.2, 0.3])
        );
    }

    #[test]
    fn embedding_response_deserializes_base64_vectors() {
        let response: EmbeddingResponse = serde_json::from_value(json!({
            "object": "list",
            "data": [{
                "object": "embedding",
                "index": 0,
                "embedding": "AQIDBA=="
            }],
            "model": "nomic-embed-text",
            "usage": { "prompt_tokens": 4, "total_tokens": 4 }
        }))
        .unwrap();

        assert_eq!(
            response.data[0].embedding,
            EmbeddingVector::Base64("AQIDBA==".to_string())
        );
        assert_eq!(response.data[0].embedding.as_floats(), None);
        assert_eq!(response.data[0].embedding.as_base64(), Some("AQIDBA=="));
        assert_eq!(
            serde_json::to_value(&response).unwrap()["data"][0]["embedding"],
            json!("AQIDBA==")
        );
    }

    #[test]
    fn embedding_response_rejects_unknown_vector_representations() {
        let response = serde_json::from_value::<EmbeddingResponse>(json!({
            "object": "list",
            "data": [{
                "object": "embedding",
                "index": 0,
                "embedding": { "values": [0.1, 0.2, 0.3] }
            }],
            "model": "nomic-embed-text",
            "usage": { "prompt_tokens": 4, "total_tokens": 4 }
        }));

        assert!(response.is_err());
    }
}
