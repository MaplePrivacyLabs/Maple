use crate::auth_sessions::{DurableUserSession, PasskeySessionAttribution};
use crate::client_app::ClientApp;
use crate::db::PasskeyStepUpProof;
use crate::email::{notify_recovery_code_changed, RecoveryCodeEvent};
use crate::encrypt;
use crate::jwt::{
    issue_durable_user_tokens, prepare_durable_user_session, sign_durable_user_tokens,
    validate_jwt, AuthContext, AuthMethod, NewToken, TokenType,
};
use crate::message_signing::SigningAlgorithm;
use crate::models::auth_sessions::UserSessionIssuanceGuard;
use crate::models::user_passkeys::passkey_matches_identity;
use crate::passkeys::{StepUpAction, StepUpGrant};
use crate::private_key::{
    derive_bip85_mnemonic_from_root, plaintext_user_seed_to_mnemonic, VALID_BIP39_WORD_COUNTS,
};
use crate::recovery_code::RecoveryCode;
use crate::seed_wrapping::{compute_password_passkey_auth_binding, new_recovery_seed_wrapping};
use crate::web::email_verification_gate::require_verified_user;
use crate::web::encryption_middleware::{
    decrypt_request, encrypt_response, Decrypted, TransportSession,
};
use crate::web::password_policy::validate_password;
use crate::Error;
use crate::{
    db::DBError, email::send_verification_email, models::email_verification::NewEmailVerification,
    models::users::User, ApiError, AppState,
};

// BIP-85 constants
const BIP85_PURPOSE: u32 = 83696968; // BIP-85 purpose value
const BIP85_APPLICATION_BIP39: u32 = 39; // Application number for BIP-39 mnemonics
use axum::middleware::from_fn_with_state;
use axum::Extension;
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
    routing::{delete, get, post},
    Router,
};
use base64::{engine::general_purpose, Engine as _};
use bitcoin::bip32::DerivationPath;
use chrono::{DateTime, Utc};
use secp256k1::Secp256k1;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::str::FromStr;
use std::sync::Arc;
use tracing::{debug, error, info, warn};
use uuid::Uuid;
use validator::Validate;
use zeroize::Zeroizing;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LoginMethod {
    Email,
    Github,
    Google,
    Apple,
    Guest,
}

// Update AppUser struct to include login_method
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

impl From<&User> for AppUser {
    fn from(user: &User) -> Self {
        AppUser {
            id: user.uuid,
            name: user.name.clone(),
            email: user.email.clone(),
            // This will be set separately
            email_verified: false,
            // This will be updated for oauth
            login_method: if user.is_guest() {
                LoginMethod::Guest
            } else {
                LoginMethod::Email
            },
            created_at: user.created_at,
            updated_at: user.updated_at,
        }
    }
}

#[derive(Serialize)]
pub struct ProtectedUserData {
    pub user: AppUser,
}

#[derive(Clone, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: Option<String>,
    pub step_up_token: Option<String>,
    pub new_password: String,
}

impl std::fmt::Debug for ChangePasswordRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangePasswordRequest")
            .field("current_password", &"[redacted]")
            .field("new_password", &"[redacted]")
            .field("step_up_token", &"[redacted]")
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct InitiateAccountDeletionRequest {
    pub hashed_secret: String,
}

#[derive(Clone, Deserialize)]
pub struct ConfirmAccountDeletionRequest {
    pub confirmation_code: String,
    pub plaintext_secret: String,
}

impl std::fmt::Debug for ConfirmAccountDeletionRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfirmAccountDeletionRequest")
            .field("confirmation_code", &"[redacted]")
            .field("plaintext_secret", &"[redacted]")
            .finish()
    }
}

#[derive(Clone, Deserialize)]
pub struct EnrollRecoveryRequest {
    pub current_password: Option<String>,
    pub step_up_token: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct RotateRecoveryRequest {
    pub current_password: Option<String>,
    pub step_up_token: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct DisableRecoveryRequest {
    pub current_password: Option<String>,
    pub step_up_token: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RecoveryStatusResponse {
    pub enrolled: bool,
    pub issued_at: Option<DateTime<Utc>>,
    /// Last successful preserving reset that used the enrolled code. Lets the
    /// owner notice silent use of a long-lived recovery credential.
    pub last_used_at: Option<DateTime<Utc>>,
    pub use_count: i32,
}

#[derive(Serialize)]
pub struct RecoveryCodeResponse {
    /// Zeroized on drop so the one-time code does not linger in freed heap once
    /// `encrypt_response` has sealed the response. `Serialize` comes from
    /// `Zeroizing`'s own impl, so no plaintext copy is made.
    pub recovery_code: zeroize::Zeroizing<String>,
}

/// Redacts the code. The deny-list invariant only catches a *derived* `Debug`,
/// so this manual impl keeps the redaction explicit and lets handlers log a
/// response without leaking the one-time code.
impl std::fmt::Debug for RecoveryCodeResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecoveryCodeResponse")
            .field("recovery_code", &"[redacted]")
            .finish()
    }
}

#[derive(Serialize)]
pub struct PrivateKeyResponse {
    /// Root mnemonic or derived mnemonic if BIP-85 path is specified
    mnemonic: String,
}

impl std::fmt::Debug for PrivateKeyResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivateKeyResponse")
            .field("mnemonic", &"[redacted]")
            .finish()
    }
}

/// Response struct for the private key bytes endpoint.
/// Contains the private key encoded as a hexadecimal string.
#[derive(Serialize)]
pub struct PrivateKeyBytesResponse {
    /// The private key as a 64-character hexadecimal string (32 bytes).
    /// This is the standard secp256k1 private key format.
    private_key: String,
}

impl std::fmt::Debug for PrivateKeyBytesResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivateKeyBytesResponse")
            .field("private_key", &"[redacted]")
            .finish()
    }
}

/// Structure for key derivation options.
/// Supports both BIP-32 and BIP-85 derivation paths.
#[derive(Debug, Clone, Deserialize, Default)]
pub struct KeyOptions {
    /// BIP-85 derivation path to derive a child seed phrase
    /// Format: "m/83696968'/39'/0'/12'/0'" where:
    ///   - 83696968' is the BIP-85 purpose
    ///   - 39' is for BIP-39 mnemonics
    ///   - 0' is the language code; only English (0') is currently supported
    ///   - 12', 18', or 24' is the word count (only these word counts are supported)
    ///   - 0' is the index
    pub seed_phrase_derivation_path: Option<String>,

    /// BIP-32 derivation path for deriving a private key
    /// Format: "m/44'/0'/0'/0/0"
    pub private_key_derivation_path: Option<String>,
}

impl KeyOptions {
    /// Validates both derivation paths if present.
    pub fn validate(&self) -> Result<(), ApiError> {
        // Validate private_key_derivation_path if present
        if let Some(ref path) = self.private_key_derivation_path {
            validate_path(path)?;
        }

        // Validate seed_phrase_derivation_path if present
        if let Some(ref path) = self.seed_phrase_derivation_path {
            validate_path(path)?;
            validate_bip85_path(path)?;
        }

        Ok(())
    }
}

/// Validates a BIP-85 path to ensure it follows the correct format and contains valid values.
/// Format: m/PURPOSE'/APP'/LANGUAGE'/WORDS'/INDEX' where:
/// - PURPOSE' is the BIP-85 purpose value (BIP85_PURPOSE = 83696968', must be hardened)
/// - APP' is for BIP-39 mnemonics (BIP85_APPLICATION_BIP39 = 39', must be hardened)
/// - LANGUAGE' is typically 0' for English (must be hardened)
/// - WORDS' must be one of VALID_BIP39_WORD_COUNTS (12', 18', 24', must be hardened)
/// - INDEX' is the derivation index (must be hardened)
pub fn validate_bip85_path(path: &str) -> Result<(), ApiError> {
    if path.len() > 256 {
        return Err(ApiError::BadRequest);
    }
    let parts: Vec<_> = path.split('/').collect();
    let ["m", purpose, app, language, words, index] = parts.as_slice() else {
        return Err(ApiError::BadRequest);
    };
    if hardened_segment(purpose)? != BIP85_PURPOSE
        || hardened_segment(app)? != BIP85_APPLICATION_BIP39
        || hardened_segment(language)? != 0
        || !VALID_BIP39_WORD_COUNTS.contains(&hardened_segment(words)?)
    {
        return Err(ApiError::BadRequest);
    }
    if hardened_segment(index)? >= 1 << 31 {
        return Err(ApiError::BadRequest);
    }
    Ok(())
}

fn hardened_segment(segment: &str) -> Result<u32, ApiError> {
    segment
        .strip_suffix(['\'', 'h'])
        .ok_or(ApiError::BadRequest)?
        .parse::<u32>()
        .map_err(|_| ApiError::BadRequest)
}

/// Query parameters for endpoints that accept a derivation path.
/// The derivation path should follow BIP32 format (e.g., "m/44'/0'/0'/0/0").
#[derive(Debug, Clone, Deserialize)]
pub struct DerivationPathQuery {
    #[serde(default, flatten)]
    pub key_options: KeyOptions,
}

impl DerivationPathQuery {
    /// Validates that the derivation paths follow BIP32 and BIP-85 format if present.
    pub fn validate(&self) -> Result<(), ApiError> {
        // Use the KeyOptions validation
        self.key_options.validate()
    }
}

/// Helper function to validate a derivation path
fn validate_path(path: &str) -> Result<(), ApiError> {
    crate::private_key::check_path_bounds(path).map_err(|_| ApiError::BadRequest)?;
    // Allow empty path or "m" alone
    if path.is_empty() || path == "m" {
        return Ok(());
    }

    // For non-empty paths, validate using bitcoin library's DerivationPath
    DerivationPath::from_str(path).map_err(|_| ApiError::BadRequest)?;

    Ok(())
}

#[derive(Debug, Clone, Deserialize)]
pub struct SignMessageRequest {
    pub message_base64: String,
    pub algorithm: SigningAlgorithm,
    #[serde(default)]
    pub key_options: KeyOptions,
}

#[derive(Debug, Serialize)]
pub struct SignMessageResponseJson {
    pub signature: String,
    pub message_hash: String,
}

#[derive(Debug, Serialize)]
pub struct PublicKeyResponseJson {
    pub public_key: String,
    pub algorithm: SigningAlgorithm,
}

#[derive(Debug, Deserialize)]
pub struct PublicKeyQuery {
    algorithm: SigningAlgorithm,
    #[serde(default, flatten)]
    key_options: KeyOptions,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ThirdPartyTokenRequest {
    pub audience: Option<String>,
}

#[derive(Serialize)]
pub struct ThirdPartyTokenResponse {
    pub token: String,
}

impl std::fmt::Debug for ThirdPartyTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThirdPartyTokenResponse")
            .field("token", &"[redacted]")
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct EncryptDataRequest {
    pub data: String,
    #[serde(default)]
    pub key_options: KeyOptions,
}

#[derive(Debug, Serialize)]
pub struct EncryptDataResponse {
    pub encrypted_data: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DecryptDataRequest {
    pub encrypted_data: String,
    #[serde(default)]
    pub key_options: KeyOptions,
}

// API Key Management Types

// Validation function for API key names
// More restrictive than project names since they're used in URL paths
fn validate_api_key_name(name: &str) -> Result<(), validator::ValidationError> {
    use validator::ValidationError;

    // First check for leading/trailing whitespace
    if name != name.trim() {
        return Err(
            ValidationError::new("whitespace").with_message(std::borrow::Cow::Borrowed(
                "Name cannot have leading or trailing whitespace",
            )),
        );
    }

    // After confirming no leading/trailing space, check length
    if name.is_empty() || name.len() > 50 {
        return Err(ValidationError::new("length")
            .with_message(std::borrow::Cow::Borrowed("Name must be 1-50 characters")));
    }

    // Check for valid characters (ASCII only for URL safety)
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == ' ' || c == '-' || c == '_')
    {
        return Err(ValidationError::new("invalid_characters").with_message(
            std::borrow::Cow::Borrowed(
                "Only ASCII alphanumeric characters, spaces, hyphens, and underscores are allowed",
            ),
        ));
    }

    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, Validate)]
pub struct CreateApiKeyRequest {
    #[validate(length(min = 1, max = 50))]
    #[validate(custom(function = "validate_api_key_name"))]
    pub name: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CreateApiKeyResponse {
    pub public_id: Uuid,
    pub key: String, // UUID format with dashes - only returned on creation
    pub name: String,
    pub created_at: DateTime<Utc>,
}

impl std::fmt::Debug for CreateApiKeyResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreateApiKeyResponse")
            .field("public_id", &self.public_id)
            .field("key", &"[redacted]")
            .field("name", &self.name)
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct ListApiKeysQuery {
    #[serde(default)]
    pub include_revoked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyInfo {
    pub public_id: Uuid,
    pub name: String,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListApiKeysResponse {
    pub keys: Vec<ApiKeyInfo>,
}

fn local_key_routes(app_state: &Arc<AppState>) -> Router<Arc<AppState>> {
    if app_state.app_mode != crate::AppMode::Local {
        return Router::new();
    }
    Router::new()
        .route(
            "/protected/private_key",
            get(get_private_key)
                .layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/protected/private_key_bytes",
            get(get_private_key_bytes)
                .layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/protected/sign_message",
            post(sign_message).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<SignMessageRequest>,
            )),
        )
        .route(
            "/protected/public_key",
            get(get_public_key).layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/protected/encrypt",
            post(encrypt_data).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<EncryptDataRequest>,
            )),
        )
        .route(
            "/protected/decrypt",
            post(decrypt_data).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<DecryptDataRequest>,
            )),
        )
}

/// Host-safe protected read routes (accessible to both ordinary users and
/// `managed_work_host` sessions without `require_internal` or `AuthContext`).
pub fn host_safe_router(app_state: Arc<AppState>) -> Router<()> {
    Router::new()
        .route(
            "/protected/user",
            get(user_protected).layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .with_state(app_state)
}

pub fn router(app_state: Arc<AppState>) -> Router<()> {
    Router::new()
        .merge(local_key_routes(&app_state))
        .route(
            "/protected/request_verification",
            post(request_new_verification_code)
                .layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/protected/change_password",
            post(change_password).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<ChangePasswordRequest>,
            )),
        )
        .route(
            "/protected/delete-account/request",
            post(initiate_account_deletion).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<InitiateAccountDeletionRequest>,
            )),
        )
        .route(
            "/protected/delete-account/confirm",
            post(confirm_account_deletion).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<ConfirmAccountDeletionRequest>,
            )),
        )
        .route(
            "/protected/third_party_token",
            post(generate_third_party_token).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<ThirdPartyTokenRequest>,
            )),
        )
        // API Key management endpoints
        .route(
            "/protected/api-keys",
            post(create_api_key).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<CreateApiKeyRequest>,
            )),
        )
        .route(
            "/protected/api-keys",
            get(list_api_keys).layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/protected/api-keys/:name",
            delete(delete_api_key)
                .layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .with_state(app_state.clone())
}

pub async fn user_protected(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let mut app_user: AppUser = AppUser::from(&user);

    // Set email verification status - only if not a guest user
    app_user.email_verified = if user.is_guest() {
        false
    } else {
        match data.db.get_email_verification_by_user_id(user.uuid) {
            Ok(verification) => verification.is_verified,
            Err(DBError::EmailVerificationNotFound) => false,
            Err(e) => {
                tracing::error!("Error checking email verification: {:?}", e);
                return Err(ApiError::InternalServerError);
            }
        }
    };

    // Determine login method
    if user.password_enc.is_none() {
        // This is an OAuth user - find out which provider
        match data.db.get_all_user_oauth_connections_for_user(user.uuid) {
            Ok(connections) => {
                if let Some(connection) = connections.first() {
                    // Get the provider details
                    match data.db.get_oauth_provider_by_id(connection.provider_id) {
                        Ok(Some(provider)) => {
                            // Set the login method based on the provider name
                            app_user.login_method = match provider.name.as_str() {
                                "github" => LoginMethod::Github,
                                "google" => LoginMethod::Google,
                                "apple" => LoginMethod::Apple,
                                // Add other providers here as they're supported
                                _ => {
                                    tracing::error!("Unknown OAuth provider: {}", provider.name);
                                    return Err(ApiError::InternalServerError);
                                }
                            };
                        }
                        Ok(None) => {
                            tracing::error!(
                                "OAuth provider not found for id: {}",
                                connection.provider_id
                            );
                            return Err(ApiError::InternalServerError);
                        }
                        Err(e) => {
                            tracing::error!("Error fetching OAuth provider: {:?}", e);
                            return Err(ApiError::InternalServerError);
                        }
                    }
                }
            }
            Err(e) => {
                tracing::error!("Error fetching OAuth connections: {:?}", e);
                return Err(ApiError::InternalServerError);
            }
        }
    }

    let response = ProtectedUserData { user: app_user };
    encrypt_response(&data, &session_id, &response).await
}

pub async fn request_new_verification_code(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    // First check if user has an email
    let email = match user.get_email() {
        Some(email) => email.to_string(),
        None => {
            let response = json!({ "error": "No email associated with account" });
            return encrypt_response(&data, &session_id, &response).await;
        }
    };

    // Check if the user is already verified
    match data.db.get_email_verification_by_user_id(user.uuid) {
        Ok(verification) => {
            if verification.is_verified {
                let response = json!({ "error": "User is already verified" });
                return encrypt_response(&data, &session_id, &response).await;
            }
            data.rate_limits.verification_email.check(user.uuid)?;
            // Delete the old verification
            if let Err(e) = data.db.delete_email_verification(&verification) {
                tracing::error!("Error deleting old verification: {:?}", e);
                return Err(ApiError::InternalServerError);
            }
        }
        Err(DBError::EmailVerificationNotFound) => {
            data.rate_limits.verification_email.check(user.uuid)?;
            // This is fine, we'll create a new verification
        }
        Err(e) => {
            tracing::error!("Error checking email verification: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    }

    // Create a new verification entry
    let new_verification = NewEmailVerification::new(user.uuid, 24, false); // 24 hours expiration
    let verification = match data.db.create_email_verification(new_verification) {
        Ok(v) => v,
        Err(e) => {
            tracing::error!("Error creating email verification: {:?}", e);
            return Err(ApiError::InternalServerError);
        }
    };

    // Send the new verification email
    if let Err(e) = send_verification_email(
        &data,
        user.project_id,
        email,
        verification.verification_code,
    )
    .await
    {
        tracing::error!("Error sending verification email: {:?}", e);
        return Err(ApiError::InternalServerError);
    }

    let response = json!({ "message": "New verification code sent successfully" });
    encrypt_response(&data, &session_id, &response).await
}

pub async fn change_password(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    durable_session: Option<Extension<DurableUserSession>>,
    headers: HeaderMap,
    Decrypted(change_request): Decrypted<ChangePasswordRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    // Reject a policy-violating new password before authenticating the
    // current password or any credential rewrite effect.
    validate_password(&change_request.new_password)?;

    // Check if user is an OAuth-only user
    if user.password_enc.is_none() {
        error!("OAuth-only user attempted to change password");
        return Err(ApiError::InvalidUsernameOrPassword);
    }

    let step_up = passkey_step_up_for_credential_change(
        &data,
        &user,
        &auth_context,
        durable_session.map(|Extension(session)| session),
        &session_id,
        change_request.step_up_token.as_deref(),
        StepUpAction::ChangePassword,
    )?;
    let client_app = ClientApp::from_headers(&headers).map(|app| app.as_str().to_owned());
    let (access_token, refresh_token) = if let Some(grant) = step_up {
        change_passkey_password(
            &data,
            &user,
            &auth_context,
            &grant,
            change_request.new_password,
            client_app,
        )
        .await?
    } else {
        let current_password = change_request
            .current_password
            .ok_or(ApiError::BadRequest)?;
        require_current_password(&data, &user, current_password).await?;
        let new_auth_context = data
            .update_user_password_and_seed_wrap(&user, &auth_context, change_request.new_password)
            .await
            .map_err(|err| match err {
                Error::AuthenticationError => ApiError::InvalidUsernameOrPassword,
                Error::PasswordHashBusy => ApiError::ServiceUnavailable,
                // Another credential change (such as a first passkey
                // enrollment) committed after the current password was
                // checked. The password was right, so this is a conflict.
                Error::DatabaseError(err)
                    if err.is_retryable_conflict()
                        || matches!(err, DBError::StaleCredentialState) =>
                {
                    ApiError::Conflict
                }
                _ => {
                    error!("Error changing password: {:?}", err);
                    ApiError::InternalServerError
                }
            })?;
        let (_, access_token, refresh_token) = issue_durable_user_tokens(
            &user,
            &new_auth_context,
            &data,
            client_app,
            UserSessionIssuanceGuard::None,
        )?;
        (access_token, refresh_token)
    };

    let response = json!({
        "message": "Password changed successfully",
        "access_token": access_token.token,
        "refresh_token": refresh_token.token
    });
    encrypt_response(&data, &session_id, &response).await
}

fn passkey_step_up_for_credential_change(
    data: &AppState,
    user: &User,
    auth_context: &AuthContext,
    durable_session: Option<DurableUserSession>,
    session: &TransportSession,
    step_up_token: Option<&str>,
    action: StepUpAction,
) -> Result<Option<StepUpGrant>, ApiError> {
    if auth_context.method != AuthMethod::PasswordPasskey {
        if data
            .user_has_any_passkey_state(user.uuid)
            .map_err(|_| ApiError::InternalServerError)?
        {
            return Err(ApiError::Passkey2faRequired);
        }
        return Ok(None);
    }

    let caller_session_id = durable_session.ok_or(ApiError::InvalidJwt)?.session_id;
    let token = step_up_token.ok_or(ApiError::Unauthorized)?;
    let grant = data
        .passkey_step_up_grants()
        .consume(
            token,
            session.session_id(),
            user.uuid,
            caller_session_id,
            action,
        )
        .ok_or(ApiError::Unauthorized)?;
    Ok(Some(grant))
}

/// Bundles the consumed grant and the opened seed for the credential
/// transaction; absent for password-only accounts.
fn passkey_step_up_proof<'a>(
    grant: Option<&'a StepUpGrant>,
    enclave_key: &'a [u8],
    seed: &'a [u8],
    deployment: &'a str,
) -> Option<PasskeyStepUpProof<'a>> {
    grant.map(|grant| PasskeyStepUpProof {
        grant,
        enclave_key,
        seed,
        deployment,
    })
}

async fn change_passkey_password(
    data: &AppState,
    user: &User,
    auth_context: &AuthContext,
    grant: &StepUpGrant,
    new_password: String,
    client_app: Option<String>,
) -> Result<(NewToken, NewToken), ApiError> {
    let seed = data
        .decrypt_seed_for_auth_context(user, auth_context)
        .map_err(|_| ApiError::Unauthorized)?;
    let passkey = data
        .db
        .get_user_passkey_by_id(user.uuid, grant.passkey_id)
        .map_err(|_| ApiError::InternalServerError)?
        .ok_or(ApiError::Conflict)?;
    let matches_grant = passkey_matches_identity(
        &passkey,
        user.uuid,
        user.project_id,
        &data.enclave_key,
        grant.passkey_id,
        &grant.credential_lookup_hash,
    )
    .map_err(|_| ApiError::InternalServerError)?;
    if !matches_grant {
        return Err(ApiError::Conflict);
    }
    let (new_verifier, new_password_enc) = data
        .encrypt_user_password_verifier(new_password)
        .await
        .map_err(|err| match err {
            Error::PasswordHashBusy => ApiError::ServiceUnavailable,
            _ => ApiError::InternalServerError,
        })?;
    let (identifier_kind, identifier) = AppState::password_login_identifier_for_user(user);
    let facts = passkey.password_facts(identifier_kind, &identifier, &new_verifier);
    let binding = compute_password_passkey_auth_binding(
        &data.enclave_key,
        user.project_id,
        user.uuid,
        &facts,
    )
    .map_err(|_| ApiError::InternalServerError)?;
    let new_auth_context = AuthContext::new(
        AuthMethod::PasswordPasskey,
        user.project_id,
        *binding.as_bytes(),
    );
    let session = prepare_durable_user_session(
        user,
        &new_auth_context,
        data,
        client_app,
        Some(PasskeySessionAttribution::new(
            grant.passkey_id,
            grant.credential_lookup_hash,
        )),
    )?;
    let deployment = data.app_mode.to_string();
    let proof = PasskeyStepUpProof {
        grant,
        enclave_key: &data.enclave_key,
        seed: &seed,
        deployment: &deployment,
    };
    data.db
        .change_passkey_password(
            user,
            proof,
            new_password_enc,
            &new_verifier,
            &binding,
            &session.row,
            &deployment,
        )
        .map_err(map_credential_change_db_error)?;
    let (_, access_token, refresh_token) =
        sign_durable_user_tokens(user, &new_auth_context, data, &session)?;
    Ok((access_token, refresh_token))
}

/// Maps a credential-change transaction failure. A caller session revoked
/// before the commit is an auth failure; stale credential state and
/// PostgreSQL deadlocks or serialization failures are retryable conflicts.
fn map_credential_change_db_error(err: DBError) -> ApiError {
    if err.is_retryable_conflict() {
        return ApiError::Conflict;
    }
    match err {
        DBError::InvalidSessionState | DBError::UserNotFound => ApiError::InvalidJwt,
        DBError::StaleCredentialState => ApiError::Conflict,
        DBError::AuthSessionCapacity => ApiError::TooManyRequests,
        other => {
            error!("Credential change commit failed: {:?}", other);
            ApiError::InternalServerError
        }
    }
}

pub async fn get_private_key(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Extension(session_id): Extension<TransportSession>,
    Query(query): Query<DerivationPathQuery>,
) -> Result<Response, ApiError> {
    // Validate paths if present
    query.validate()?;

    let plaintext_seed = data
        .decrypt_seed_for_auth_context(&user, &auth_context)
        .map_err(|e| {
            error!("Failed to decrypt authenticated seed wrap: {:?}", e);
            ApiError::Unauthorized
        })?;
    let root_mnemonic = plaintext_user_seed_to_mnemonic(&plaintext_seed).map_err(|e| {
        error!("Failed to parse user seed mnemonic: {:?}", e);
        ApiError::InternalServerError
    })?;

    // Check if BIP-85 derivation is requested
    if let Some(bip85_path) = &query.key_options.seed_phrase_derivation_path {
        // Derive a child mnemonic
        let path = bip85_path.clone();
        let child_mnemonic = tokio::task::spawn_blocking(move || {
            derive_bip85_mnemonic_from_root(root_mnemonic, &path)
        })
        .await
        .map_err(|_| ApiError::InternalServerError)?
        .map_err(|_| ApiError::BadRequest)?;

        let response = PrivateKeyResponse {
            mnemonic: child_mnemonic.to_string(),
        };

        encrypt_response(&data, &session_id, &response).await
    } else {
        // Return root mnemonic
        let response = PrivateKeyResponse {
            mnemonic: root_mnemonic.to_string(),
        };

        encrypt_response(&data, &session_id, &response).await
    }
}

pub async fn get_private_key_bytes(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Extension(session_id): Extension<TransportSession>,
    Query(query): Query<DerivationPathQuery>,
) -> Result<Response, ApiError> {
    // Validate derivation path if present
    query.validate()?;

    // Use the method that supports both BIP-85 and BIP-32 derivation
    let secret_key = data
        .get_user_key(
            &user,
            &auth_context,
            query.key_options.private_key_derivation_path.as_deref(),
            query.key_options.seed_phrase_derivation_path.as_deref(),
        )
        .await
        .map_err(|e| match e {
            Error::InvalidDerivationPath(msg) => {
                error!("Invalid derivation path: {}", msg);
                ApiError::BadRequest
            }
            Error::KeyDerivationError(msg) => {
                error!("Failed to derive key: {}", msg);
                ApiError::BadRequest
            }
            _ => {
                error!("Failed to get user key: {:?}", e);
                ApiError::InternalServerError
            }
        })?;

    // Convert key to string
    let response = PrivateKeyBytesResponse {
        private_key: secret_key.display_secret().to_string(),
    };

    encrypt_response(&data, &session_id, &response).await
}

pub async fn sign_message(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Decrypted(sign_request): Decrypted<SignMessageRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    // Validate key_options
    let validation_query = DerivationPathQuery {
        key_options: sign_request.key_options.clone(),
    };
    validation_query.validate()?;

    // Extract derivation paths from key_options
    let derivation_path = sign_request
        .key_options
        .private_key_derivation_path
        .as_deref();
    let seed_phrase_derivation_path = sign_request
        .key_options
        .seed_phrase_derivation_path
        .as_deref();

    let message_bytes = general_purpose::STANDARD
        .decode(&sign_request.message_base64)
        .map_err(|e| {
            error!("Failed to decode base64 message: {:?}", e);
            ApiError::BadRequest
        })?;

    let response = data
        .sign_message(
            &user,
            &auth_context,
            &message_bytes,
            sign_request.algorithm,
            derivation_path,
            seed_phrase_derivation_path,
        )
        .await
        .map_err(|e| {
            error!("Error signing message: {:?}", e);
            ApiError::InternalServerError
        })?;

    let json_response = SignMessageResponseJson {
        signature: response.signature.to_string(),
        message_hash: hex::encode(response.message_hash),
    };

    encrypt_response(&data, &session_id, &json_response).await
}

pub async fn get_public_key(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Extension(session_id): Extension<TransportSession>,
    Query(query): Query<PublicKeyQuery>,
) -> Result<Response, ApiError> {
    // Validate the key_options
    let validation_query = DerivationPathQuery {
        key_options: query.key_options.clone(),
    };
    validation_query.validate()?;

    // Extract derivation paths from key_options
    let derivation_path = query.key_options.private_key_derivation_path.as_deref();
    let seed_phrase_derivation_path = query.key_options.seed_phrase_derivation_path.as_deref();

    let user_secret_key = data
        .get_user_key(
            &user,
            &auth_context,
            derivation_path,
            seed_phrase_derivation_path,
        )
        .await
        .map_err(|e| {
            error!("Error getting user key: {:?}", e);
            ApiError::InternalServerError
        })?;

    let secp = Secp256k1::new();
    let public_key = user_secret_key.public_key(&secp);

    // Format public key according to algorithm
    let public_key_str = match query.algorithm {
        SigningAlgorithm::Schnorr => {
            let (xonly_pubkey, _parity) = public_key.x_only_public_key();
            xonly_pubkey.to_string()
        }
        SigningAlgorithm::Ecdsa => {
            // For ECDSA, use the compressed format
            public_key.to_string()
        }
    };

    let response = PublicKeyResponseJson {
        public_key: public_key_str,
        algorithm: query.algorithm,
    };
    encrypt_response(&data, &session_id, &response).await
}

pub async fn generate_third_party_token(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Decrypted(request): Decrypted<ThirdPartyTokenRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let project = data.db.get_org_project_by_id(user.project_id)?;
    if data
        .hosted
        .is_some_and(|expected| !expected.matches(&project))
    {
        return Err(ApiError::BadRequest);
    }

    let token = match NewToken::new(
        &user,
        TokenType::ThirdParty {
            aud: request.audience,
            azp: project.client_id.to_string(),
        },
        &data,
    ) {
        Ok(token) => token,
        Err(e) => {
            error!("Failed to generate third party token: {:?}", e);
            return Err(e);
        }
    };

    let response = ThirdPartyTokenResponse { token: token.token };
    encrypt_response(&data, &session_id, &response).await
}

pub async fn encrypt_data(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Decrypted(request): Decrypted<EncryptDataRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    // Validate key_options
    let validation_query = DerivationPathQuery {
        key_options: request.key_options.clone(),
    };
    validation_query.validate()?;

    // Extract derivation paths from key_options
    let derivation_path = request.key_options.private_key_derivation_path.as_deref();
    let seed_phrase_derivation_path = request.key_options.seed_phrase_derivation_path.as_deref();

    // Get the user's key
    let user_key = data
        .get_user_key(
            &user,
            &auth_context,
            derivation_path,
            seed_phrase_derivation_path,
        )
        .await
        .map_err(|e| match e {
            Error::InvalidDerivationPath(msg) => {
                error!("Invalid derivation path: {}", msg);
                ApiError::BadRequest
            }
            Error::KeyDerivationError(msg) => {
                error!("Failed to derive key: {}", msg);
                ApiError::BadRequest
            }
            _ => {
                error!("Failed to get user key: {:?}", e);
                ApiError::InternalServerError
            }
        })?;

    // Encrypt the data
    let data_bytes = request.data.as_bytes();
    let encrypted_data = encrypt::encrypt_with_key(&user_key, data_bytes).await;

    // Convert to base64 for easy transport
    let encrypted_data_base64 = general_purpose::STANDARD.encode(&encrypted_data);

    let response = EncryptDataResponse {
        encrypted_data: encrypted_data_base64,
    };
    encrypt_response(&data, &session_id, &response).await
}

pub async fn decrypt_data(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    Decrypted(request): Decrypted<DecryptDataRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    // Validate key_options
    let validation_query = DerivationPathQuery {
        key_options: request.key_options.clone(),
    };
    validation_query.validate()?;

    // Extract derivation paths from key_options
    let derivation_path = request.key_options.private_key_derivation_path.as_deref();
    let seed_phrase_derivation_path = request.key_options.seed_phrase_derivation_path.as_deref();

    // Get the user's key
    let user_key = data
        .get_user_key(
            &user,
            &auth_context,
            derivation_path,
            seed_phrase_derivation_path,
        )
        .await
        .map_err(|e| match e {
            Error::InvalidDerivationPath(msg) => {
                error!("Invalid derivation path: {}", msg);
                ApiError::BadRequest
            }
            Error::KeyDerivationError(msg) => {
                error!("Failed to derive key: {}", msg);
                ApiError::BadRequest
            }
            _ => {
                error!("Failed to get user key: {e}");
                ApiError::InternalServerError
            }
        })?;

    // Decode the base64 encrypted data
    let encrypted_data = match general_purpose::STANDARD.decode(&request.encrypted_data) {
        Ok(data) => data,
        Err(e) => {
            error!("Failed to decode base64 data: {e}");
            return Err(ApiError::BadRequest);
        }
    };

    // Decrypt the data
    let decrypted_data = match encrypt::decrypt_with_key(&user_key, &encrypted_data) {
        Ok(data) => data,
        Err(e) => {
            error!("Decryption failed: {e}");
            return Err(ApiError::BadRequest);
        }
    };

    // Convert decrypted bytes to string
    let decrypted_string = match String::from_utf8(decrypted_data) {
        Ok(s) => s,
        Err(e) => {
            error!("Failed to convert decrypted data to string: {e}");
            return Err(ApiError::BadRequest);
        }
    };
    encrypt_response(&data, &session_id, &decrypted_string).await
}

pub async fn initiate_account_deletion(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Decrypted(delete_request): Decrypted<InitiateAccountDeletionRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    info!("Account deletion requested");
    data.rate_limits.account_deletion_request.check(user.uuid)?;

    // Create the account deletion request
    match data
        .create_account_deletion_request(
            user.uuid,
            delete_request.hashed_secret.clone(),
            user.project_id,
        )
        .await
    {
        Ok(_) => {
            // Success - we return a generic message regardless of whether the
            // request was actually created and email sent
            let response = json!({
                "message": "We have sent a confirmation code to your email."
            });

            let result = encrypt_response(&data, &session_id, &response).await;
            result
        }
        Err(e) => {
            error!("Error in initiating account deletion: {:?}", e);
            Err(ApiError::InternalServerError)
        }
    }
}

pub async fn confirm_account_deletion(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Decrypted(confirm_request): Decrypted<ConfirmAccountDeletionRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    info!("Account deletion confirmation requested");
    if user.is_guest() {
        return Err(ApiError::BadRequest);
    }
    data.rate_limits.account_deletion_confirm.check(user.uuid)?;

    // Confirm the account deletion
    match data
        .confirm_account_deletion(
            user.uuid,
            confirm_request.confirmation_code.clone(),
            confirm_request.plaintext_secret.clone(),
        )
        .await
    {
        Ok(_) => {
            let response = json!({
                "message": "Your account has been successfully deleted."
            });

            let result = encrypt_response(&data, &session_id, &response).await;
            result
        }
        Err(e) => match e {
            Error::BillingCleanupUnavailable => Err(ApiError::BillingCleanupUnavailable),
            Error::AccountDeletionExpired => {
                warn!("Account deletion confirmation has expired: {:?}", e);
                Err(ApiError::BadRequest)
            }
            Error::InvalidAccountDeletionSecret => {
                warn!("Invalid account deletion secret: {:?}", e);
                Err(ApiError::BadRequest)
            }
            Error::InvalidAccountDeletionRequest => {
                warn!("Invalid account deletion request: {:?}", e);
                Err(ApiError::BadRequest)
            }
            _ => {
                error!("Error in confirming account deletion: {:?}", e);
                Err(ApiError::InternalServerError)
            }
        },
    }
}

// API Key Management Handlers

async fn require_api_key_paid_plan(data: &AppState, user_id: Uuid) -> Result<(), ApiError> {
    let billing = data
        .billing_client
        .as_ref()
        .ok_or(ApiError::BillingPlanCheckUnavailable)?;
    // Plan identity only — never pass `api=true` so prepaid balances do not qualify.
    match tokio::time::timeout(
        std::time::Duration::from_secs(5),
        billing.is_user_paid(user_id),
    )
    .await
    {
        Ok(Ok(true)) => Ok(()),
        Ok(Ok(false)) => Err(ApiError::ApiKeyPaidPlanRequired),
        Ok(Err(_)) | Err(_) => Err(ApiError::BillingPlanCheckUnavailable),
    }
}

pub async fn create_api_key(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Decrypted(request): Decrypted<CreateApiKeyRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    debug!("Creating API key");

    require_verified_user(&data, &user)?;

    // Validate the request
    if request.validate().is_err() {
        error!("API key request validation failed");
        return Err(ApiError::BadRequest);
    }

    data.rate_limits.api_key_create.check(user.uuid)?;
    require_api_key_paid_plan(&data, user.uuid).await?;

    // Use the name directly (validation ensures no leading/trailing whitespace)
    let name = request.name.clone();

    // Generate a random UUID for the API key
    let random_bytes: [u8; 16] =
        crate::encrypt::generate_random_enclave::<16>(data.aws_credential_manager.clone())
            .await
            .map_err(|e| {
                error!("Failed to generate API key entropy: {}", e);
                ApiError::ServiceUnavailable
            })?;
    let api_key_uuid = Uuid::from_bytes(random_bytes);

    // Hash the UUID string (with dashes) using SHA-256
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(api_key_uuid.to_string().as_bytes());
    let key_hash = format!("{:x}", hasher.finalize());

    // Create the database record
    let new_key =
        crate::models::user_api_keys::NewUserApiKey::new(user.uuid, key_hash, name.clone());

    let api_key_record = data.db.create_user_api_key(new_key).map_err(|e| {
        match e {
            DBError::UserApiKeyError(
                crate::models::user_api_keys::UserApiKeyError::DuplicateName,
            ) => {
                error!("API key with name '{}' already exists for user", name);
                ApiError::Conflict // 409 - name already in use
            }
            DBError::UserApiKeyError(
                crate::models::user_api_keys::UserApiKeyError::LimitExceeded,
            ) => {
                warn!("API key limit reached for user");
                ApiError::TooManyRequests
            }
            _ => {
                error!("Failed to create API key: {:?}", e);
                ApiError::InternalServerError
            }
        }
    })?;

    let response = CreateApiKeyResponse {
        public_id: api_key_record.public_id,
        key: api_key_uuid.to_string(), // Return the actual UUID to the user (only time it's shown)
        name: api_key_record.name,
        created_at: api_key_record.created_at,
    };

    info!("Created API key");
    encrypt_response(&data, &session_id, &response).await
}

pub async fn list_api_keys(
    State(data): State<Arc<AppState>>,
    axum::extract::Query(query): axum::extract::Query<ListApiKeysQuery>,
    Extension(user): Extension<User>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    debug!("Listing API keys");

    let api_keys = if query.include_revoked {
        data.db
            .get_all_user_api_keys_for_user_including_revoked(user.uuid)
    } else {
        data.db.get_all_user_api_keys_for_user(user.uuid)
    }
    .map_err(|e| {
        error!("Failed to list API keys: {:?}", e);
        ApiError::InternalServerError
    })?;

    let keys: Vec<ApiKeyInfo> = api_keys
        .into_iter()
        .map(|key| ApiKeyInfo {
            public_id: key.public_id,
            name: key.name,
            created_at: key.created_at,
            revoked_at: key.revoked_at,
        })
        .collect();

    let response = ListApiKeysResponse { keys };

    encrypt_response(&data, &session_id, &response).await
}

pub async fn delete_api_key(
    State(data): State<Arc<AppState>>,
    Path(name): Path<String>,
    Extension(user): Extension<User>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    debug!("Deleting API key");

    data.db
        .delete_user_api_key_by_name(&name, user.uuid)
        .map_err(|e| {
            error!("Failed to delete API key: {:?}", e);
            match e {
                DBError::UserApiKeyError(
                    crate::models::user_api_keys::UserApiKeyError::NotFound,
                ) => ApiError::NotFound,
                _ => ApiError::InternalServerError,
            }
        })?;

    info!("Deleted API key");

    let response = json!({ "success": true });
    encrypt_response(&data, &session_id, &response).await
}

/// Recovery-code management branch.
///
/// Carries its own `validate_jwt` layer so it can be merged outside the
/// shared `protected_routes` JWT scope (which would otherwise validate the
/// same JWT twice).
pub fn recovery_router(app_state: Arc<AppState>) -> Router<()> {
    Router::new()
        .route(
            "/protected/recovery-code",
            get(recovery_status)
                .layer(from_fn_with_state(app_state.clone(), decrypt_request::<()>)),
        )
        .route(
            "/protected/recovery-code/enroll",
            post(enroll_recovery).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<EnrollRecoveryRequest>,
            )),
        )
        .route(
            "/protected/recovery-code/rotate",
            post(rotate_recovery).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<RotateRecoveryRequest>,
            )),
        )
        .route(
            "/protected/recovery-code",
            delete(disable_recovery).layer(from_fn_with_state(
                app_state.clone(),
                decrypt_request::<DisableRecoveryRequest>,
            )),
        )
        .route_layer(from_fn_with_state(app_state.clone(), validate_jwt))
        .with_state(app_state)
}

/// Recovery management is limited to email-backed password users in V1.
/// Guest and OAuth-only accounts cannot enroll, rotate, or disable recovery.
fn require_email_password_user(user: &User) -> Result<(), ApiError> {
    if user.is_guest() || user.password_enc.is_none() {
        return Err(ApiError::BadRequest);
    }
    Ok(())
}

/// Password step-up: verifies the submitted current password against the
/// stored verifier and confirms the password credential still opens an
/// active seed wrap before returning.
async fn require_current_password(
    data: &AppState,
    user: &User,
    current_password: String,
) -> Result<(), ApiError> {
    let reservation = data.rate_limits.password_stepup.reserve(user.uuid)?;

    let email = user.get_email().map(|e| e.to_string());
    match data
        .authenticate_user(email, Some(user.uuid), current_password, user.project_id)
        .await
    {
        Ok(Some(reauthenticated)) if reauthenticated.user.uuid == user.uuid => {
            reservation.release();
            Ok(())
        }
        Err(Error::Passkey2faRequired) => {
            reservation.release();
            Err(ApiError::Passkey2faRequired)
        }
        Ok(_) | Err(Error::AuthenticationError) => {
            // Wrong password or stale credential while check was in flight;
            // retain the reserved step-up attempt.
            Err(ApiError::InvalidUsernameOrPassword)
        }
        Err(Error::PasswordHashBusy) => {
            reservation.release();
            Err(ApiError::ServiceUnavailable)
        }
        Err(other) => {
            reservation.release();
            error!("Password step-up failed: {:?}", other);
            Err(ApiError::InternalServerError)
        }
    }
}

/// Opens the currently enrolled seed through the JWT's signed auth context.
/// Recovery must be bound to the exact seed the user's other credentials
/// still unwrap, not to a fresh or substituted seed.
async fn seed_for_recovery_management(
    data: &AppState,
    user: &User,
    auth_context: &AuthContext,
) -> Result<Zeroizing<Vec<u8>>, ApiError> {
    data.decrypt_seed_for_auth_context(user, auth_context)
        .map_err(|e| {
            error!(
                "Recovery management could not open the authenticated seed: {:?}",
                e
            );
            ApiError::Unauthorized
        })
}

pub async fn recovery_status(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(transport_session): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let status = data.db.get_recovery_wrap(user.uuid).map_err(|e| {
        error!("Failed to load recovery status: {:?}", e);
        ApiError::InternalServerError
    })?;
    let response = RecoveryStatusResponse {
        enrolled: status.is_some(),
        issued_at: status.as_ref().map(|wrap| wrap.created_at),
        last_used_at: status.as_ref().and_then(|wrap| wrap.recovery_last_used_at),
        use_count: status.as_ref().map_or(0, |wrap| wrap.recovery_use_count),
    };
    encrypt_response(&data, &transport_session, &response).await
}

pub async fn enroll_recovery(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    durable_session: Option<Extension<DurableUserSession>>,
    Extension(transport_session): Extension<TransportSession>,
    Decrypted(request): Decrypted<EnrollRecoveryRequest>,
) -> Result<Response, ApiError> {
    require_email_password_user(&user)?;
    data.rate_limits
        .recovery_management
        .check_available(user.uuid)?;
    let grant = passkey_step_up_for_credential_change(
        &data,
        &user,
        &auth_context,
        durable_session.map(|Extension(session)| session),
        &transport_session,
        request.step_up_token.as_deref(),
        StepUpAction::RecoveryEnroll,
    )?;
    if grant.is_none() {
        let current_password = request.current_password.ok_or(ApiError::BadRequest)?;
        require_current_password(&data, &user, current_password).await?;
    }
    data.rate_limits.recovery_management.check(user.uuid)?;

    let plaintext_seed = seed_for_recovery_management(&data, &user, &auth_context).await?;
    let deployment = data.app_mode.to_string();
    let proof = passkey_step_up_proof(
        grant.as_ref(),
        &data.enclave_key,
        &plaintext_seed,
        &deployment,
    );

    if data
        .db
        .get_recovery_wrap(user.uuid)
        .map(|existing| existing.is_some())
        .map_err(|e| {
            error!("Failed to check recovery enrollment: {:?}", e);
            ApiError::InternalServerError
        })?
    {
        return Err(ApiError::Conflict);
    }

    let code = RecoveryCode::generate(Some(data.aws_credential_manager.clone()))
        .await
        .map_err(|e| {
            error!("Failed to generate recovery code entropy: {}", e);
            ApiError::ServiceUnavailable
        })?;

    // Seals the wrap over the enrolled seed and verifies it byte-for-byte
    // before any database work. A sealing failure is an enclave-internal
    // fault, not a client-visible 400.
    let wrapping = new_recovery_seed_wrapping(&data.enclave_key, &user, &code, &plaintext_seed)
        .map_err(|e| {
            error!("Failed to create recovery seed wrapping: {:?}", e);
            ApiError::InternalServerError
        })?;

    data.db
        .insert_recovery_wrap_if_absent(&user, proof, wrapping)
        .map_err(|e| {
            debug!(
                stale_credential = matches!(e, DBError::StaleCredentialState),
                "Recovery enrollment insert rejected"
            );
            map_credential_change_db_error(e)
        })?;

    notify_recovery_code_changed(&data, &user, RecoveryCodeEvent::Enrolled);
    info!("Recovery code enrolled");
    let response = RecoveryCodeResponse {
        // Shown to the user exactly once in the encrypted response; never
        // logged, stored in a path, or included in any other channel. The
        // serialized copy is zeroized with the response.
        recovery_code: code.display(),
    };
    encrypt_response(&data, &transport_session, &response).await
}

pub async fn rotate_recovery(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    durable_session: Option<Extension<DurableUserSession>>,
    Extension(transport_session): Extension<TransportSession>,
    Decrypted(request): Decrypted<RotateRecoveryRequest>,
) -> Result<Response, ApiError> {
    require_email_password_user(&user)?;
    data.rate_limits
        .recovery_management
        .check_available(user.uuid)?;
    let grant = passkey_step_up_for_credential_change(
        &data,
        &user,
        &auth_context,
        durable_session.map(|Extension(session)| session),
        &transport_session,
        request.step_up_token.as_deref(),
        StepUpAction::RecoveryRotate,
    )?;
    if grant.is_none() {
        let current_password = request.current_password.ok_or(ApiError::BadRequest)?;
        require_current_password(&data, &user, current_password).await?;
    }
    data.rate_limits.recovery_management.check(user.uuid)?;

    let plaintext_seed = seed_for_recovery_management(&data, &user, &auth_context).await?;
    let deployment = data.app_mode.to_string();
    let proof = passkey_step_up_proof(
        grant.as_ref(),
        &data.enclave_key,
        &plaintext_seed,
        &deployment,
    );

    let old_wrap = data
        .db
        .get_recovery_wrap(user.uuid)
        .map_err(|e| {
            error!("Failed to load recovery wrap before rotation: {:?}", e);
            ApiError::InternalServerError
        })?
        .ok_or(ApiError::BadRequest)?;

    let code = RecoveryCode::generate(Some(data.aws_credential_manager.clone()))
        .await
        .map_err(|e| {
            error!("Failed to generate recovery code entropy: {}", e);
            ApiError::ServiceUnavailable
        })?;

    // Seals and verifies the replacement wrap byte-for-byte before any
    // database work.
    let replacement = new_recovery_seed_wrapping(&data.enclave_key, &user, &code, &plaintext_seed)
        .map_err(|e| {
            error!(
                "Failed to create replacement recovery seed wrapping: {:?}",
                e
            );
            ApiError::EncryptionError
        })?;

    data.db
        .replace_recovery_wrap_if_unchanged(&user, proof, &old_wrap, replacement)
        .map_err(|e| {
            debug!(
                stale_credential = matches!(e, DBError::StaleCredentialState),
                "Recovery rotation CAS rejected"
            );
            map_credential_change_db_error(e)
        })?;

    notify_recovery_code_changed(&data, &user, RecoveryCodeEvent::Rotated);
    info!("Recovery code rotated");
    let response = RecoveryCodeResponse {
        recovery_code: code.display(),
    };
    encrypt_response(&data, &transport_session, &response).await
}

pub async fn disable_recovery(
    State(data): State<Arc<AppState>>,
    Extension(user): Extension<User>,
    Extension(auth_context): Extension<AuthContext>,
    durable_session: Option<Extension<DurableUserSession>>,
    Extension(transport_session): Extension<TransportSession>,
    Decrypted(request): Decrypted<DisableRecoveryRequest>,
) -> Result<Response, ApiError> {
    require_email_password_user(&user)?;
    data.rate_limits
        .recovery_management
        .check_available(user.uuid)?;
    let grant = passkey_step_up_for_credential_change(
        &data,
        &user,
        &auth_context,
        durable_session.map(|Extension(session)| session),
        &transport_session,
        request.step_up_token.as_deref(),
        StepUpAction::RecoveryDisable,
    )?;
    if grant.is_none() {
        let current_password = request.current_password.ok_or(ApiError::BadRequest)?;
        require_current_password(&data, &user, current_password).await?;
    }
    data.rate_limits.recovery_management.check(user.uuid)?;

    // Disablement still requires an active seed credential.
    let plaintext_seed = seed_for_recovery_management(&data, &user, &auth_context).await?;
    let deployment = data.app_mode.to_string();
    let proof = passkey_step_up_proof(
        grant.as_ref(),
        &data.enclave_key,
        &plaintext_seed,
        &deployment,
    );

    // Idempotent at the API boundary: deleting an absent wrap is a no-op, so
    // a concurrent rotation or disabling race cannot make this fail.
    let deleted = data
        .db
        .delete_recovery_wrap_for_user(&user, proof)
        .map_err(map_credential_change_db_error)?;

    if deleted > 0 {
        notify_recovery_code_changed(&data, &user, RecoveryCodeEvent::Disabled);
    }
    info!("Recovery disabled");
    let response = json!({ "message": "Recovery disabled successfully" });
    encrypt_response(&data, &transport_session, &response).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encrypt::{decrypt_with_key, encrypt_with_key};
    use secp256k1::SecretKey;

    #[test]
    fn credential_request_debug_output_redacts_secrets() {
        let change_password = ChangePasswordRequest {
            current_password: Some("current-password-value".to_string()),
            step_up_token: Some("step-up-token-value".to_string()),
            new_password: "new-password-value".to_string(),
        };
        let debug = format!("{change_password:?}");
        assert!(debug.starts_with("ChangePasswordRequest"));
        assert!(debug.contains("[redacted]"));
        assert!(!debug.contains("current-password-value"));
        assert!(!debug.contains("new-password-value"));
        assert!(!debug.contains("step-up-token-value"));

        let confirm_deletion = ConfirmAccountDeletionRequest {
            confirmation_code: "confirmation-code-value".to_string(),
            plaintext_secret: "plaintext-secret-value".to_string(),
        };
        let debug = format!("{confirm_deletion:#?}");
        assert!(!debug.contains("confirmation-code-value"));
        assert!(!debug.contains("plaintext-secret-value"));
    }

    #[test]
    fn test_derivation_path_validation() {
        // Test valid paths
        let valid_paths = vec![
            "m/44'/0'/0'/0/0", // Standard BIP44 absolute
            "44'/0'/0'/0/0",   // Standard BIP44 relative
            "m/84'/0'/0'/0/0", // Standard BIP84 absolute
            "84'/0'/0'/0/0",   // Standard BIP84 relative
            "m/49'/0'/0'/0/0", // Standard BIP49 absolute
            "0/0",             // Simple relative path
            "m/0/0",           // Simple absolute path
            "0",               // Single level relative
            "m/0",             // Single level absolute
            "m",               // Master key
            "",                // Empty path
            "0'",              // Hardened child
            "m/0'",            // Hardened child absolute
            "0h",              // Hardened child (alternate notation)
            "m/0h",            // Hardened child absolute (alternate notation)
        ];

        for path in valid_paths {
            let query = DerivationPathQuery {
                key_options: KeyOptions {
                    private_key_derivation_path: Some(path.to_string()),
                    seed_phrase_derivation_path: None,
                },
            };
            assert!(query.validate().is_ok(), "Path should be valid: {}", path);
        }

        // Test invalid paths
        let invalid_paths = vec![
            "invalid",      // Random string
            "m//0",         // Double slash
            "m/x/0",        // Invalid character
            "m/0'/x/0",     // Invalid character after hardened
            "M/0/0",        // Wrong case for master key
            "m/2147483648", // Exceeds u32::MAX
            "n/0/0",        // Wrong master key letter
            "/0/0",         // Slash without master key
        ];

        for path in invalid_paths {
            let query = DerivationPathQuery {
                key_options: KeyOptions {
                    private_key_derivation_path: Some(path.to_string()),
                    seed_phrase_derivation_path: None,
                },
            };
            assert!(
                query.validate().is_err(),
                "Path should be invalid: {}",
                path
            );
        }

        // Test None path
        let query = DerivationPathQuery {
            key_options: KeyOptions {
                private_key_derivation_path: None,
                seed_phrase_derivation_path: None,
            },
        };
        assert!(query.validate().is_ok(), "None path should be valid");

        // Test valid BIP-85 paths - only 12, 18, and 24 word phrases are supported
        let valid_bip85_paths = vec![
            "m/83696968'/39'/0'/12'/0'",   // Standard BIP-85 for 12-word mnemonic
            "m/83696968'/39'/0'/18'/0'",   // Standard BIP-85 for 18-word mnemonic
            "m/83696968'/39'/0'/24'/0'",   // Standard BIP-85 for 24-word mnemonic
            "m/83696968'/39'/0'/12'/5'",   // BIP-85 with non-zero index
            "m/83696968'/39'/0'/12'/255'", // BIP-85 with large index
            // Test alternate hardened notation
            "m/83696968h/39h/0h/12h/0h", // Using 'h' notation instead of '
        ];

        for path in valid_bip85_paths {
            let query = DerivationPathQuery {
                key_options: KeyOptions {
                    private_key_derivation_path: None,
                    seed_phrase_derivation_path: Some(path.to_string()),
                },
            };
            assert!(
                query.validate().is_ok(),
                "BIP-85 path should be valid: {}",
                path
            );
        }

        // Test invalid BIP-85 paths
        let invalid_bip85_paths = vec![
            "m/44'/0'/0'/0/0",                    // Not a BIP-85 path (wrong purpose)
            "m/83696968/39'/0'/12'/0'",           // Purpose not hardened
            "m/83696968'/39/0'/12'/0'",           // Application not hardened
            "m/83696968'/39'/0/12'/0'",           // Language not hardened
            "m/83696968'/39'/0'/12/0'",           // Word count not hardened
            "m/83696968'/39'/0'/12'/0",           // Index not hardened
            "m/83696968'/39'/0'/13'/0'",          // Invalid word count (not 12,18,24)
            "m/83696968'/39'/0'/15'/0'",          // Invalid word count (not 12,18,24)
            "m/83696968'/39'/0'/21'/0'",          // Invalid word count (not 12,18,24)
            "m/83696968'/39'/0'/256'/0'",         // Word count too large
            "m/836969681'/39'/0'/12'/0'",         // Wrong purpose with valid prefix
            "m/83696968'/390'/0'/12'/0'",         // Wrong application with valid prefix
            "m/83696968'/39'/1'/12'/0'",          // Unsupported non-English language
            "m/83696968'",                        // Incomplete path (too few segments)
            "m/83696968'/39'",                    // Incomplete path (too few segments)
            "m/83696968'/39'/0'",                 // Incomplete path (too few segments)
            "m/83696968'/39'/0'/12'",             // Incomplete path (too few segments)
            "83696968'/39'/0'/12'/0'",            // Missing 'm' prefix
            "m/83696968'/38'/0'/12'/0'",          // Wrong application (not 39)
            "m/83696968'/39'/0'/12'/0'/0",        // Extra segment
            "m/83696968'/39'/ABC'/12'/0'",        // Non-numeric language
            "m/83696968'/39'/0'/ABC'/0'",         // Non-numeric word count
            "m/83696968'/39'/0'/12'/2147483648'", // outside BIP32 child number range
            "m/83696968'/39'/0'/12'/ABC'",        // Non-numeric index
        ];

        for path in invalid_bip85_paths {
            let query = DerivationPathQuery {
                key_options: KeyOptions {
                    private_key_derivation_path: None,
                    seed_phrase_derivation_path: Some(path.to_string()),
                },
            };
            assert!(
                query.validate().is_err(),
                "BIP-85 path should be invalid: {}",
                path
            );
        }
    }

    #[tokio::test]
    async fn test_encrypt_decrypt_empty_array() {
        // Mock a private key for testing
        let test_key = SecretKey::from_slice(&[0x42; 32]).unwrap();

        // Test with empty array as JSON string "[]"
        let empty_array = "[]".as_bytes();

        // First encryption
        let encrypted1 = encrypt_with_key(&test_key, empty_array).await;
        // Second encryption of the same data
        let encrypted2 = encrypt_with_key(&test_key, empty_array).await;

        // Since we use a random nonce, the two encryptions should be different
        assert_ne!(encrypted1, encrypted2);

        // Decrypt the first encrypted value
        let decrypted1 = decrypt_with_key(&test_key, &encrypted1).unwrap();
        assert_eq!(decrypted1, empty_array);

        // Decrypt the second encrypted value - this should also work
        let decrypted2 = decrypt_with_key(&test_key, &encrypted2).unwrap();
        assert_eq!(decrypted2, empty_array);

        // Test with multiple consecutive decryption attempts on the same encrypted values
        let decrypted1_again = decrypt_with_key(&test_key, &encrypted1).unwrap();
        assert_eq!(decrypted1_again, empty_array);

        let decrypted2_again = decrypt_with_key(&test_key, &encrypted2).unwrap();
        assert_eq!(decrypted2_again, empty_array);
    }

    #[tokio::test]
    async fn test_encrypt_decrypt_base64_payload() {
        // Test with the specific base64 payloads from the user report
        let test_key = SecretKey::from_slice(&[0x42; 32]).unwrap();

        // Recreate the two payloads mentioned in the report
        let payload1 = general_purpose::STANDARD
            .decode("eoW3a/gBol+uMLr6DmMwMjYHxiS31/cSet3sAnTi")
            .unwrap();
        let payload2 = general_purpose::STANDARD
            .decode("YWF2+/2fKK1UBTaFqpAzGh/7y/QrxzfE5/FkqLfe")
            .unwrap();

        // Attempt to decrypt both payloads
        match decrypt_with_key(&test_key, &payload1) {
            Ok(decrypted) => {
                // If decryption succeeds, check if it's an empty array
                let as_str = String::from_utf8_lossy(&decrypted);
                println!("Payload 1 decrypted: {}", as_str);
            }
            Err(e) => {
                // Expected - our test key won't match the real key, but we're testing the process
                println!("Payload 1 decryption failed as expected: {:?}", e);
            }
        }

        match decrypt_with_key(&test_key, &payload2) {
            Ok(decrypted) => {
                // If decryption succeeds, check if it's an empty array
                let as_str = String::from_utf8_lossy(&decrypted);
                println!("Payload 2 decrypted: {}", as_str);
            }
            Err(e) => {
                // Expected - our test key won't match the real key, but we're testing the process
                println!("Payload 2 decryption failed as expected: {:?}", e);
            }
        }
    }

    #[tokio::test]
    async fn test_multiple_empty_array_encryptions() {
        // Simulate the exact user scenario: multiple different private keys,
        // each encrypting "[]" twice, then decrypting both versions
        let empty_array = "[]".as_bytes();

        // Run 10 iterations with different keys
        for i in 0..10 {
            // Generate a valid key for each iteration
            // Use a pattern that ensures a valid secp256k1 key (non-zero, less than curve order)
            let base_key = [
                0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x10, 0x11, 0x12, 0x13, 0x14,
                0x15, 0x16, 0x17, 0x18, 0x19, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28,
                0x29, 0x30, 0x31, 0x32,
            ];
            let mut key_bytes = base_key;
            key_bytes[0] = (i + 1) as u8; // Change first byte based on iteration

            let private_key = SecretKey::from_slice(&key_bytes)
                .unwrap_or_else(|e| panic!("Failed to create key in iteration {}: {:?}", i, e));

            // Encrypt the empty array twice with the same key
            let encrypted1 = encrypt_with_key(&private_key, empty_array).await;
            let encrypted2 = encrypt_with_key(&private_key, empty_array).await;

            // The encryptions should be different due to random nonce
            assert_ne!(
                encrypted1, encrypted2,
                "Iteration {}: Encryptions should differ",
                i
            );

            // Decrypt both and verify they both correctly decrypt to "[]"
            let decrypted1 = decrypt_with_key(&private_key, &encrypted1)
                .unwrap_or_else(|e| panic!("Iteration {}: First decryption failed: {:?}", i, e));

            let decrypted2 = decrypt_with_key(&private_key, &encrypted2)
                .unwrap_or_else(|e| panic!("Iteration {}: Second decryption failed: {:?}", i, e));

            // Both decryptions should match the original empty array
            assert_eq!(
                decrypted1, empty_array,
                "Iteration {}: First decryption didn't match original data",
                i
            );
            assert_eq!(
                decrypted2, empty_array,
                "Iteration {}: Second decryption didn't match original data",
                i
            );

            // Print debug info
            println!("Iteration {}: Both decryptions successful", i);
        }
    }
}

#[cfg(test)]
mod api_key_validation_tests {
    use super::*;

    #[test]
    fn test_valid_api_key_names() {
        let max_length_name = "a".repeat(50);
        let valid_names = vec![
            "my-api-key",
            "test_key_123",
            "Production Key",
            "key-with_spaces and-dashes",
            "UPPERCASE",
            "lowercase",
            "MixedCase",
            "123numeric",
            "a",                      // single character
            max_length_name.as_str(), // max length
        ];

        for name in valid_names {
            assert!(
                validate_api_key_name(name).is_ok(),
                "Expected '{}' to be valid",
                name
            );
        }
    }

    #[test]
    fn test_invalid_api_key_names_whitespace() {
        let invalid_names = vec![
            "   ",            // only spaces
            "\t",             // tab
            "\n",             // newline
            "  leading",      // leading space
            "trailing  ",     // trailing space
            " both ",         // both leading and trailing
            "\tleading_tab",  // leading tab
            "trailing_tab\t", // trailing tab
        ];

        for name in invalid_names {
            let result = validate_api_key_name(name);
            assert!(
                result.is_err(),
                "Expected '{}' to be invalid",
                name.escape_debug()
            );
            if let Err(e) = result {
                assert_eq!(
                    e.code,
                    "whitespace",
                    "Expected whitespace error for '{}'",
                    name.escape_debug()
                );
            }
        }
    }

    #[test]
    fn test_invalid_api_key_names_length() {
        let too_long = "a".repeat(51);
        let way_too_long = "x".repeat(100);
        let invalid_names = vec![
            "",                    // empty
            too_long.as_str(),     // too long (51 chars)
            way_too_long.as_str(), // way too long
        ];

        for name in invalid_names {
            let result = validate_api_key_name(name);
            assert!(
                result.is_err(),
                "Expected '{}' (len={}) to be invalid",
                if name.len() > 20 { "[truncated]" } else { name },
                name.len()
            );
            if let Err(e) = result {
                assert_eq!(
                    e.code,
                    "length",
                    "Expected length error for name of length {}",
                    name.len()
                );
            }
        }
    }

    #[test]
    fn test_invalid_api_key_names_characters() {
        let invalid_names = vec![
            "café",             // accented character
            "测试",             // Chinese characters
            "тест",             // Cyrillic
            "key!",             // exclamation mark
            "key@host",         // at symbol
            "key#hash",         // hash
            "key$money",        // dollar sign
            "key%percent",      // percent
            "key^caret",        // caret
            "key&and",          // ampersand
            "key*star",         // asterisk
            "key(paren",        // parenthesis
            "key[bracket",      // bracket
            "key{brace",        // brace
            "key|pipe",         // pipe
            "key\\backslash",   // backslash
            "key/slash",        // forward slash
            "key:colon",        // colon
            "key;semicolon",    // semicolon
            "key'quote",        // single quote
            "key\"doublequote", // double quote
            "key<less",         // less than
            "key>greater",      // greater than
            "key?question",     // question mark
            "key,comma",        // comma
            "key.period",       // period
            "😀emoji",          // emoji
            "key\0null",        // null character
            "hello\nworld",     // newline in middle
            "hello\tworld",     // tab in middle
        ];

        for name in invalid_names {
            let result = validate_api_key_name(name);
            assert!(
                result.is_err(),
                "Expected '{}' to be invalid due to invalid characters",
                name.escape_debug()
            );
            if let Err(e) = result {
                assert_eq!(
                    e.code,
                    "invalid_characters",
                    "Expected invalid_characters error for '{}'",
                    name.escape_debug()
                );
            }
        }
    }

    #[test]
    fn test_edge_cases() {
        // Test that internal spaces are allowed
        assert!(validate_api_key_name("valid name").is_ok());
        assert!(validate_api_key_name("multiple  spaces  inside").is_ok());

        // Test all allowed characters together
        assert!(validate_api_key_name("aZ_0-9 mix").is_ok());

        // Test exact boundary lengths
        let exactly_50 = "x".repeat(50);
        let exactly_51 = "x".repeat(51);
        assert!(validate_api_key_name(&exactly_50).is_ok()); // exactly 50
        assert!(validate_api_key_name(&exactly_51).is_err()); // exactly 51
    }

    #[test]
    fn test_security_concerns() {
        // Path traversal attempts
        assert!(validate_api_key_name("../etc/passwd").is_err());
        assert!(validate_api_key_name("..\\windows\\system32").is_err());

        // SQL injection attempts
        assert!(validate_api_key_name("'; DROP TABLE users--").is_err());
        assert!(validate_api_key_name("1' OR '1'='1").is_err());

        // XSS attempts
        assert!(validate_api_key_name("<script>alert(1)</script>").is_err());
        assert!(validate_api_key_name("javascript:alert(1)</script>").is_err());
        assert!(validate_api_key_name("javascript:alert(1)").is_err());

        // Command injection attempts
        assert!(validate_api_key_name("key; rm -rf /").is_err());
        assert!(validate_api_key_name("key`whoami`").is_err());
        assert!(validate_api_key_name("key$(whoami)").is_err());
        assert!(validate_api_key_name("key&&whoami").is_err());
        assert!(validate_api_key_name("key||whoami").is_err());
    }
}

#[cfg(test)]
mod recovery_guard_tests {
    use super::*;
    use serde_json::json;

    fn user_fixture(email: Option<&str>, password_enc: Option<Vec<u8>>) -> User {
        serde_json::from_value(json!({
            "id": 1,
            "uuid": Uuid::new_v4(),
            "name": None::<String>,
            "email": email,
            "password_enc": password_enc,
            "created_at": "2024-01-01T00:00:00Z",
            "updated_at": "2024-01-01T00:00:00Z",
            "project_id": 1,
        }))
        .expect("user fixture should deserialize")
    }

    #[test]
    fn guests_cannot_manage_recovery() {
        let guest = user_fixture(None, None);
        assert!(require_email_password_user(&guest).is_err());
    }

    #[test]
    fn oauth_only_users_cannot_manage_recovery() {
        let oauth_only = user_fixture(Some("oauth@example.com"), None);
        assert!(require_email_password_user(&oauth_only).is_err());
    }

    #[test]
    fn email_password_users_can_manage_recovery() {
        let password_user = user_fixture(Some("user@example.com"), Some(vec![1, 2, 3]));
        assert!(require_email_password_user(&password_user).is_ok());
    }
}

#[cfg(test)]
mod credential_change_error_tests {
    use super::*;
    use diesel::result::{DatabaseErrorKind, Error as DieselError};

    fn pg_error(kind: DatabaseErrorKind, message: &str) -> DBError {
        DBError::QueryError(DieselError::DatabaseError(
            kind,
            Box::new(message.to_owned()),
        ))
    }

    #[test]
    fn contention_and_stale_state_are_conflicts_and_revoked_callers_are_unauthorized() {
        let cases = [
            (
                pg_error(
                    DatabaseErrorKind::SerializationFailure,
                    "could not serialize access due to concurrent update",
                ),
                ApiError::Conflict,
            ),
            (
                pg_error(DatabaseErrorKind::Unknown, "deadlock detected"),
                ApiError::Conflict,
            ),
            (DBError::StaleCredentialState, ApiError::Conflict),
            (DBError::InvalidSessionState, ApiError::InvalidJwt),
            (DBError::AuthSessionCapacity, ApiError::TooManyRequests),
            (
                pg_error(DatabaseErrorKind::UniqueViolation, "duplicate key"),
                ApiError::InternalServerError,
            ),
        ];
        for (err, expected) in cases {
            let label = format!("{err:?}");
            assert_eq!(
                format!("{:?}", map_credential_change_db_error(err)),
                format!("{expected:?}"),
                "mapping for {label}"
            );
        }
    }
}
