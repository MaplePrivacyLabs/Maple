use crate::email::{
    send_account_deletion_confirmation_email, send_account_deletion_email,
    send_password_reset_confirmation_email, send_password_reset_email,
    send_platform_password_reset_confirmation_email, send_platform_password_reset_email,
    PasswordResetRecovery,
};
use crate::encrypt::encrypt_key_deterministic;
use crate::encrypt::generate_random;
use crate::encrypt::{
    decrypt_with_key, decrypt_with_kms, encrypt_with_key, validate_aes_256_key_length, GenKeyResult,
};
use crate::jwt::validate_platform_jwt;
use crate::login_routes::RegisterCredentials;
use crate::models::account_deletion::{AccountDeletionError, NewAccountDeletionRequest};
use crate::models::email_verification::{EmailVerificationError, NewEmailVerification};
use crate::models::oauth::{NewUserOAuthConnection, OAuthError};
use crate::models::password_reset::{NewPasswordResetRequest, PasswordResetRequest};
use crate::models::platform_password_reset::NewPlatformPasswordResetRequest;
use crate::models::platform_users::PlatformUser;
use crate::sqs::SqsEventPublisher;
use crate::web::dev_spend_gate::require_internal;
use crate::web::openai_auth::{
    reject_managed_work_host, validate_openai_auth, validate_optional_openai_auth,
};
use crate::web::platform_login_routes;
use crate::web::platform_routes;
use crate::web::{
    conversation_projects_routes, conversations_routes, health_routes, instructions_routes,
    login_routes, managed_host_routes, native_handoff_routes, oauth_routes, openai_models_routes,
    openai_routes, passkey_routes, protected_host_safe_routes, protected_routes, recovery_router,
    responses_routes, system_one_routes, web_routes,
};

use crate::jwt::{AuthContext, AuthMethod};
use crate::models::user_seed_wrappings::{NewUserSeedWrapping, UserSeedWrappingError};
use crate::seed_wrapping::{
    compute_oauth_auth_binding, compute_password_auth_binding, compute_recovery_auth_binding,
    decrypt_seed_v1, encrypt_seed_v1, normalize_email_login_identifier,
    normalize_guest_login_identifier, oauth_credential_lookup_hash,
    password_credential_lookup_hash, password_reset_code_mac, AuthBinding, CredentialKind,
    PasswordLoginIdentifierKind, SEED_WRAP_VERSION_V1,
};
use crate::{
    aws_credentials::AwsCredentialError,
    models::enclave_secrets::NewEnclaveSecret,
    private_key::{
        generate_twelve_word_seed, plaintext_user_seed_to_key, plaintext_user_seed_to_mnemonic,
    },
    recovery_code::RecoveryCode,
};
use crate::{
    billing::{BillingClient, ChatBillingAccess},
    web::platform::common::PROJECT_RESEND_API_KEY,
};
use crate::{
    db::{setup_db, DBConnection, DBError, RecoveryResetWrapping},
    models::users::{NewUser, User, UserError},
};
use crate::{
    encrypt::create_new_encryption_key,
    jwt::{validate_jwt, validate_user_or_managed_host_jwt},
};
use aws_credentials::{AwsCredentialManager, AwsCredentials};
use axum::{
    http::{header, HeaderName, HeaderValue, StatusCode},
    middleware::{from_fn, from_fn_with_state, Next},
    response::{IntoResponse, Response},
    Json, Router,
};
use base64::engine::general_purpose;
use base64::Engine as _;
use diesel::Connection;
use password_auth::{generate_hash, verify_password, VerifyError};
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::env;
use std::fmt;
use std::io::Write;
use std::str::FromStr;
use std::sync::{Arc, LazyLock, Mutex as StdMutex};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::spawn;
use tokio::sync::RwLock;
use tokio::task::{self};
use tower_http::cors::{Any, CorsLayer};
use tracing::{debug, error, info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};
use uuid::Uuid;
use vsock::{VsockAddr, VsockStream};
use web::attestation_routes;

mod apple_signin;
mod auth_sessions;
mod aws_credentials;
mod billing;
mod bounded_ttl_cache;
mod client_app;
#[cfg(test)]
mod crypto_property_tests;
mod db;
mod email;
#[cfg(test)]
mod email_verification_route_tests;
mod encrypt;
mod exa;
mod hosted;
mod http_client;
mod inference;
mod inference_planning;
mod jwt;
mod kagi;
mod log_redaction;
mod maple_inference;
mod message_signing;
mod migrations;
mod model_config;
mod models;
mod oauth;
mod os_flags;
mod passkeys;
#[cfg(test)]
mod password_policy_route_tests;
mod private_key;
#[allow(dead_code)] // Used by the dormant Transport V2 core in this stack layer.
mod provider_cache;
mod provider_client;
mod provider_registry;
mod provider_routing;
mod proxy_config;
mod recovery_code;
mod remote_enrollment;
#[cfg(test)]
mod security_invariants;
mod seed_wrapping;
mod sqs;
mod tokens;
#[allow(dead_code)] // Includes client-side vector helpers shared with the SDK implementation.
mod transport_v2;
mod unreadable_sessions;
mod web;

#[cfg(test)]
mod aead_db_tamper_tests;
#[cfg(test)]
mod recovery_db_tests;
#[cfg(test)]
mod recovery_route_tests;
#[cfg(test)]
mod recovery_smoke;

use apple_signin::AppleJwtVerifier;
use oauth::{AppleProvider, GithubProvider, GoogleProvider, OAuthManager};
use provider_client::{ProviderClient, ProviderRequestError};
use provider_routing::ProviderRouter;
use proxy_config::ProxyRouter;

const ENCLAVE_KEY_NAME: &str = "enclave_key";
const OPENAI_API_KEY_NAME: &str = "openai_api_key";
const JWT_SECRET_KEY_NAME: &str = "jwt_secret";

// General secret key names
const RESEND_API_KEY_NAME: &str = "resend_api_key";

const BILLING_API_KEY_NAME: &str = "billing_api_key";
const BILLING_SERVER_URL_NAME: &str = "billing_server_url";
const KAGI_API_KEY_NAME: &str = "kagi_api_key";
const EXA_API_KEY_NAME: &str = "exa_api_key";
const OS_FLAGS_API_KEY_NAME: &str = "os_flags_api_key";
const OS_FLAGS_BASE_URL_NAME: &str = "os_flags_base_url";
const BILLING_ACCESS_TIMEOUT_SECS: u64 = 5;

pub(crate) const ERROR_CONTRACT_HEADER: &str = "x-opensecret-error-contract";
pub(crate) const ERROR_CODE_HEADER: &str = "x-opensecret-error-code";
pub(crate) const CLIENT_REPLAY_HEADER: &str = "x-opensecret-client-replay";
pub(crate) const ERROR_CONTRACT_VERSION: &str = "1";
const SESSION_NOT_FOUND_ERROR_CODE: &str = "session_not_found";
const ACCESS_TOKEN_EXPIRED_ERROR_CODE: &str = "access_token_expired";
const IMAGE_DESCRIPTION_UNAVAILABLE_ERROR_CODE: &str = "image_description_unavailable";
pub(crate) const INFERENCE_CAPACITY_ERROR_CODE: &str = "inference_capacity";
const PASSKEY_2FA_REQUIRED_ERROR_CODE: &str = "passkey_2fa_required";
pub(crate) const PASSKEY_FIRST_ENROLLMENT_DISABLED_ERROR_CODE: &str =
    "passkey_first_enrollment_disabled";
const PASSKEY_RESET_UPGRADE_REQUIRED_ERROR_CODE: &str = "passkey_reset_upgrade_required";
const CLIENT_REPLAY_SAFE: &str = "safe";

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct EnclaveRequest {
    pub request_type: String,
    pub key_name: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ParentResponse {
    pub response_type: String,
    pub response_value: serde_json::Value,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    TaskJoin(#[from] task::JoinError),

    #[error(transparent)]
    StdIo(#[from] std::io::Error),

    #[error(transparent)]
    TryInit(#[from] tracing_subscriber::util::TryInitError),

    #[error("failed to install the required Rustls aws-lc-rs crypto provider")]
    CryptoProvider,

    #[error("Database error: {0}")]
    DatabaseError(#[from] DBError),

    #[error("Private key not found")]
    PrivateKeyNotFound,

    #[error("Private key could not be generated")]
    PrivateKeyGenerationFailure,

    #[error("User not found")]
    UserNotFound,

    #[error("JSON error: {0}")]
    JsonError(#[from] serde_json::Error),

    #[error("Encryption error: {0}")]
    EncryptionError(String),

    #[error("Billing account cleanup unavailable")]
    BillingCleanupUnavailable,

    #[error("Authentication error")]
    AuthenticationError,

    #[error("Invalid email format")]
    InvalidEmail,

    #[error("Failed to parse secret")]
    SecretParsingError,

    #[error("AWS Credential error: {0}")]
    AwsCredentialError(#[from] aws_credentials::AwsCredentialError),

    #[error("User is already verified")]
    UserAlreadyVerified,

    #[error("Builder error: {0}")]
    BuilderError(String),

    #[error("Password reset request expired")]
    PasswordResetExpired,

    #[error("Invalid password reset secret")]
    InvalidPasswordResetSecret,

    #[error("Invalid password reset request")]
    InvalidPasswordResetRequest,

    #[error("Rate limited")]
    RateLimited(ApiError),

    #[error("Invalid recovery code")]
    InvalidRecoveryCode,

    #[error("Recovery is not enrolled")]
    RecoveryNotEnrolled,

    #[error("Account deletion request expired")]
    AccountDeletionExpired,

    #[error("Invalid account deletion secret")]
    InvalidAccountDeletionSecret,

    #[error("Invalid account deletion request")]
    InvalidAccountDeletionRequest,

    #[error("Password verification error: {0}")]
    PasswordVerificationError(#[from] VerifyError),

    #[error("Password hashing capacity temporarily exhausted")]
    PasswordHashBusy,

    #[error("Password is required for registration")]
    PasswordRequired,

    #[error("OAuth error: {0}")]
    OAuthError(String),

    #[error("User with this email already exists")]
    UserAlreadyExists,

    #[error("Signing error: {0}")]
    SigningError(String),

    #[error("Invalid derivation path: {0}")]
    InvalidDerivationPath(String),

    #[error("Key derivation failed: {0}")]
    KeyDerivationError(String),

    #[error("Passkey two-factor authentication is required")]
    Passkey2faRequired,

    #[error("Passkey storage integrity check failed")]
    PasskeyStorageIntegrity,

    #[error("This password reset needs a client that supports passkey sign-in")]
    PasskeyResetUpgradeRequired,
}

#[derive(Debug, thiserror::Error)]
enum CreateUserSeedWrapTransactionError {
    #[error("Diesel error: {0}")]
    Diesel(#[from] diesel::result::Error),
    #[error("User error: {0}")]
    User(#[from] UserError),
    #[error("User seed wrapping error: {0}")]
    UserSeedWrapping(#[from] UserSeedWrappingError),
    #[error("OAuth error: {0}")]
    OAuth(#[from] OAuthError),
    #[error("Email verification error: {0}")]
    EmailVerification(#[from] EmailVerificationError),
    #[error("Application error: {0}")]
    App(#[from] Error),
}

impl From<CreateUserSeedWrapTransactionError> for Error {
    fn from(error: CreateUserSeedWrapTransactionError) -> Self {
        match error {
            CreateUserSeedWrapTransactionError::Diesel(e) => {
                Error::DatabaseError(DBError::QueryError(e))
            }
            CreateUserSeedWrapTransactionError::User(e) => {
                Error::DatabaseError(DBError::UserError(e))
            }
            CreateUserSeedWrapTransactionError::UserSeedWrapping(e) => {
                Error::DatabaseError(DBError::UserSeedWrappingError(e))
            }
            CreateUserSeedWrapTransactionError::OAuth(e) => {
                Error::DatabaseError(DBError::OAuthError(e))
            }
            CreateUserSeedWrapTransactionError::EmailVerification(e) => {
                Error::DatabaseError(DBError::EmailVerificationError(e))
            }
            CreateUserSeedWrapTransactionError::App(e) => e,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("Invalid email, password, or login method")]
    InvalidUsernameOrPassword,

    #[error("Invalid JWT")]
    InvalidJwt,

    #[error("Invalid JWT")]
    AccessTokenExpired,

    #[error("Internal server error")]
    InternalServerError,

    #[error("Billing cleanup is unavailable. Cancel your subscription manually, then try deleting your account again. Your account has not been deleted.")]
    BillingCleanupUnavailable,

    #[error("Unable to confirm your plan right now. Please try again.")]
    BillingPlanCheckUnavailable,

    #[error("Upstream provider temporarily unavailable")]
    ServiceUnavailable,

    #[error("Upstream provider temporarily unavailable")]
    ImageDescriptionUnavailable,
    #[error("Inference capacity is temporarily unavailable")]
    InferenceCapacity {
        status: StatusCode,
        retry_after: Option<Duration>,
        client_replay_safe: bool,
    },

    #[error("Account inference rate limit exceeded. Retry after the cooldown.")]
    InferenceRateLimited { retry_after: Duration },

    #[error("{0}")]
    InferenceProvider(web::provider_error::PublicProviderError),
    #[error("{0}")]
    SystemOneRequest(web::system_one::SystemOneRequestError),

    /// A `reasoning_effort` the resolved model does not accept; OpenAI's
    /// `unsupported_value` rejection.
    #[error("{0}")]
    UnsupportedReasoningEffort(web::model_request_policy::UnsupportedReasoningEffort),

    /// A `/v1/chat/completions` payload rejected by the gateway request policy.
    #[error("{0}")]
    InvalidCompletionRequest(web::openai::ChatRequestPolicyError),

    #[error("{0}")]
    Transcription(web::transcription::TranscriptionError),

    #[error("Bad Request")]
    BadRequest,

    #[error("Conflict")]
    Conflict,

    #[error("Encryption error")]
    EncryptionError,

    #[error("Unauthorized")]
    Unauthorized,

    #[error("Forbidden")]
    Forbidden,

    #[error("Invalid invite code")]
    InvalidInviteCode,

    #[error("Token refresh failed")]
    RefreshFailed,

    #[error("User is already verified")]
    UserAlreadyVerified,

    #[error("No valid email found for the Oauth account")]
    NoEmailFound,

    #[error("User exists but Oauth not linked")]
    UserExistsNotLinked,

    #[error("User not found")]
    UserNotFound,

    #[error("Email already registered")]
    EmailAlreadyExists,

    #[error("Usage limit reached")]
    UsageLimitReached,

    #[error("{message}")]
    ApiKeyBudgetExceeded { message: &'static str },

    #[error("Free tier token limit exceeded")]
    FreeTokenLimitExceeded,

    #[error("Model not available on current plan")]
    ModelNotAvailableOnPlan,

    #[error("Model not found or not available to this account")]
    ModelNotAvailable,

    #[error("Message exceeds context limit")]
    MessageExceedsContextLimit,

    #[error("Resource not found")]
    NotFound,

    #[error("Unprocessable entity")]
    UnprocessableEntity,

    #[error("Payload too large")]
    PayloadTooLarge,

    #[error("Too many requests")]
    TooManyRequests,

    /// A request limit from `web::rate_limit`, with the time left on it.
    #[error("Too many requests. Try again later.")]
    RateLimited { retry_after: Duration },

    #[error("This environment is limited to internal accounts")]
    InternalAccountRequired,

    #[error("A paid plan is required for remote access")]
    RemotePlanRequired,

    #[error("Upgrade to a paid plan to create API keys")]
    ApiKeyPaidPlanRequired,

    #[error("Verify your email before using this feature")]
    EmailVerificationRequired,

    #[error(
        "Password must be at least {} characters",
        web::password_policy::MIN_PASSWORD_CHARS
    )]
    PasswordTooShort,

    #[error(
        "Password must not exceed {} characters",
        web::password_policy::MAX_PASSWORD_CHARS
    )]
    PasswordTooLong,

    #[error(
        "Passkey two-factor authentication is required for this account. Please update your app or sign in on the web."
    )]
    Passkey2faRequired,

    #[error("First passkey enrollment is currently disabled")]
    PasskeyFirstEnrollmentDisabled,

    #[error("This account uses passkey sign-in. Please update your app to reset your password.")]
    PasskeyResetUpgradeRequired,
}

impl ApiError {
    pub(crate) fn with_client_replay_safe(mut self) -> Self {
        if let Self::InferenceCapacity {
            client_replay_safe, ..
        } = &mut self
        {
            *client_replay_safe = true;
        }
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> axum::response::Response {
        let status = match &self {
            ApiError::InvalidUsernameOrPassword => StatusCode::UNAUTHORIZED,
            ApiError::InvalidJwt => StatusCode::UNAUTHORIZED,
            ApiError::AccessTokenExpired => StatusCode::UNAUTHORIZED,
            ApiError::Unauthorized => StatusCode::UNAUTHORIZED,
            ApiError::Forbidden => StatusCode::FORBIDDEN,
            ApiError::InternalServerError => StatusCode::INTERNAL_SERVER_ERROR,
            ApiError::ServiceUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            ApiError::BillingCleanupUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            ApiError::BillingPlanCheckUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            ApiError::ImageDescriptionUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            ApiError::InferenceCapacity { status, .. } => *status,
            ApiError::InferenceRateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            ApiError::InferenceProvider(error) => error.status(),
            ApiError::Transcription(error) => error.status(),
            ApiError::SystemOneRequest(error) => error.status(),
            ApiError::UnsupportedReasoningEffort(_) => StatusCode::BAD_REQUEST,
            ApiError::InvalidCompletionRequest(_) => StatusCode::BAD_REQUEST,
            ApiError::BadRequest => StatusCode::BAD_REQUEST,
            ApiError::PasswordTooShort => StatusCode::BAD_REQUEST,
            ApiError::PasswordTooLong => StatusCode::BAD_REQUEST,
            ApiError::Conflict => StatusCode::CONFLICT,
            ApiError::InvalidInviteCode => StatusCode::UNAUTHORIZED,
            ApiError::RefreshFailed => StatusCode::UNAUTHORIZED,
            ApiError::UserAlreadyVerified => StatusCode::BAD_REQUEST,
            ApiError::EncryptionError => StatusCode::BAD_REQUEST,
            ApiError::NoEmailFound => StatusCode::BAD_REQUEST,
            ApiError::UserExistsNotLinked => StatusCode::CONFLICT,
            ApiError::UserNotFound => StatusCode::NOT_FOUND,
            ApiError::EmailAlreadyExists => StatusCode::CONFLICT,
            ApiError::UsageLimitReached => StatusCode::FORBIDDEN,
            ApiError::ApiKeyBudgetExceeded { .. } => StatusCode::FORBIDDEN,
            ApiError::FreeTokenLimitExceeded => StatusCode::FORBIDDEN,
            ApiError::ModelNotAvailableOnPlan => StatusCode::FORBIDDEN,
            ApiError::ModelNotAvailable => StatusCode::NOT_FOUND,
            ApiError::MessageExceedsContextLimit => StatusCode::PAYLOAD_TOO_LARGE,
            ApiError::NotFound => StatusCode::NOT_FOUND,
            ApiError::UnprocessableEntity => StatusCode::UNPROCESSABLE_ENTITY,
            ApiError::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            ApiError::TooManyRequests => StatusCode::TOO_MANY_REQUESTS,
            ApiError::RateLimited { .. } => StatusCode::TOO_MANY_REQUESTS,
            ApiError::RemotePlanRequired
            | ApiError::ApiKeyPaidPlanRequired
            | ApiError::InternalAccountRequired => StatusCode::FORBIDDEN,
            ApiError::EmailVerificationRequired => StatusCode::FORBIDDEN,
            ApiError::Passkey2faRequired => StatusCode::FORBIDDEN,
            ApiError::PasskeyFirstEnrollmentDisabled => StatusCode::SERVICE_UNAVAILABLE,
            ApiError::PasskeyResetUpgradeRequired => StatusCode::UPGRADE_REQUIRED,
        };
        // Preserve the legacy flat fields while making these application
        // rejections readable by independently versioned OpenAI clients.
        let openai_error_code = match &self {
            ApiError::InferenceRateLimited { .. } => Some("rate_limit_exceeded"),
            ApiError::UsageLimitReached => Some("usage_limit_reached"),
            ApiError::ApiKeyBudgetExceeded { .. } => Some("api_key_budget_exceeded"),
            ApiError::FreeTokenLimitExceeded => Some("free_tier_token_limit_exceeded"),
            ApiError::ModelNotAvailableOnPlan => Some("model_not_available_on_plan"),
            ApiError::ModelNotAvailable => Some("model_not_found"),
            ApiError::MessageExceedsContextLimit => Some("message_exceeds_context_limit"),
            ApiError::SystemOneRequest(error) => Some(error.code()),
            ApiError::Transcription(error) => Some(error.code()),
            ApiError::UnsupportedReasoningEffort(_) => Some("unsupported_value"),
            ApiError::InvalidCompletionRequest(_) => Some("invalid_request"),
            ApiError::InferenceProvider(error) => Some(error.code()),
            _ => None,
        };
        // OpenAI's `type` and `param` are published only where the rejection
        // is one OpenAI itself defines, and for provider errors, whose stream
        // payload already carries a type; other bodies stay byte-identical.
        let (error_type, error_param) = match &self {
            ApiError::InferenceRateLimited { .. } => (Some("rate_limit_error"), None),
            ApiError::InferenceProvider(error) => (Some(error.error_type()), None),
            ApiError::UnsupportedReasoningEffort(error) => {
                (Some("invalid_request_error"), Some(error.param()))
            }
            ApiError::InvalidCompletionRequest(error) => {
                (Some("invalid_request_error"), error.param())
            }
            _ => (None, None),
        };
        let error_code = match &self {
            ApiError::BillingCleanupUnavailable => Some("billing_account_deletion_failed"),
            ApiError::BillingPlanCheckUnavailable => Some("billing_plan_check_unavailable"),
            ApiError::ApiKeyPaidPlanRequired => Some("paid_plan_required"),
            ApiError::AccessTokenExpired => Some(ACCESS_TOKEN_EXPIRED_ERROR_CODE),
            ApiError::ImageDescriptionUnavailable => Some(IMAGE_DESCRIPTION_UNAVAILABLE_ERROR_CODE),
            ApiError::InferenceCapacity { .. } => Some(INFERENCE_CAPACITY_ERROR_CODE),
            ApiError::RateLimited { .. } => Some("rate_limit_exceeded"),
            ApiError::EmailVerificationRequired => Some("email_verification_required"),
            ApiError::Passkey2faRequired => Some(PASSKEY_2FA_REQUIRED_ERROR_CODE),
            ApiError::PasskeyFirstEnrollmentDisabled => {
                Some(PASSKEY_FIRST_ENROLLMENT_DISABLED_ERROR_CODE)
            }
            ApiError::PasskeyResetUpgradeRequired => {
                Some(PASSKEY_RESET_UPGRADE_REQUIRED_ERROR_CODE)
            }
            ApiError::InferenceProvider(error) => Some(error.code()),
            ApiError::SystemOneRequest(error) => Some(error.code()),
            ApiError::Transcription(error) => Some(error.code()),
            _ => openai_error_code,
        };
        let message = self.to_string();
        // Passkey rejections that older clients must recognize keep the flat
        // `{error, message}` body legacy /login clients match on; every other
        // error uses the nested OpenAI-style envelope below.
        let flat_error_code = match &self {
            ApiError::Passkey2faRequired => Some(PASSKEY_2FA_REQUIRED_ERROR_CODE),
            ApiError::PasskeyResetUpgradeRequired => {
                Some(PASSKEY_RESET_UPGRADE_REQUIRED_ERROR_CODE)
            }
            _ => None,
        };
        let mut response = if let Some(error) = flat_error_code {
            (
                status,
                Json(FlatErrorResponse {
                    status: status.as_u16(),
                    error,
                    message,
                }),
            )
                .into_response()
        } else {
            let error = openai_error_code.map(|code| OpenAIErrorResponse {
                message: message.clone(),
                code,
                error_type,
                param: error_param,
            });
            (
                status,
                Json(ErrorResponse {
                    status: status.as_u16(),
                    message,
                    error,
                }),
            )
                .into_response()
        };
        response.headers_mut().insert(
            ERROR_CONTRACT_HEADER,
            HeaderValue::from_static(ERROR_CONTRACT_VERSION),
        );
        if let Some(error_code) = error_code {
            response
                .headers_mut()
                .insert(ERROR_CODE_HEADER, HeaderValue::from_static(error_code));
        }
        if let ApiError::InferenceRateLimited { retry_after }
        | ApiError::RateLimited { retry_after } = &self
        {
            if let Ok(value) = HeaderValue::from_str(&retry_after.as_secs().to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
        }
        if let ApiError::InferenceCapacity {
            retry_after,
            client_replay_safe,
            ..
        } = self
        {
            if client_replay_safe {
                response.headers_mut().insert(
                    CLIENT_REPLAY_HEADER,
                    HeaderValue::from_static(CLIENT_REPLAY_SAFE),
                );
            }
            if let Some(retry_after) = retry_after {
                if let Ok(value) = HeaderValue::from_str(&retry_after.as_secs().to_string()) {
                    response.headers_mut().insert(header::RETRY_AFTER, value);
                }
            }
        }
        response
    }
}

async fn add_error_contract_header(request: axum::extract::Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(
        ERROR_CONTRACT_HEADER,
        HeaderValue::from_static(ERROR_CONTRACT_VERSION),
    );
    response
}

impl From<ProviderRequestError> for ApiError {
    fn from(error: ProviderRequestError) -> Self {
        match error {
            ProviderRequestError::TinfoilUnavailable | ProviderRequestError::MapleUnavailable => {
                Self::ServiceUnavailable
            }
            ProviderRequestError::Timeout(_)
            | ProviderRequestError::Build(_)
            | ProviderRequestError::Connect(_)
            | ProviderRequestError::Send(_)
            | ProviderRequestError::Upstream(_) => Self::InternalServerError,
        }
    }
}

impl From<DBError> for ApiError {
    fn from(err: DBError) -> Self {
        error!("Database error: {:?}", err);
        match err {
            DBError::PlatformUserNotFound => ApiError::UserNotFound,
            DBError::PlatformUserError(_) => ApiError::InternalServerError,
            DBError::OrgMembershipNotFound => ApiError::NotFound,
            DBError::OrgMembershipError(_) => ApiError::InternalServerError,
            _ => ApiError::InternalServerError,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct ErrorResponse {
    status: u16,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<OpenAIErrorResponse>,
}

#[derive(Debug, Serialize)]
struct FlatErrorResponse {
    status: u16,
    error: &'static str,
    message: String,
}

#[derive(Debug, Serialize)]
struct OpenAIErrorResponse {
    message: String,
    code: &'static str,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    error_type: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    param: Option<&'static str>,
}

#[cfg(test)]
mod api_error_contract_tests {
    use super::*;

    async fn assert_error_response(
        error: ApiError,
        expected_status: StatusCode,
        expected_body: &[u8],
        expected_code: Option<&str>,
    ) {
        let response = error.into_response();

        assert_eq!(response.status(), expected_status);
        assert_eq!(
            response.headers().get(ERROR_CONTRACT_HEADER).unwrap(),
            ERROR_CONTRACT_VERSION
        );
        assert_eq!(
            response
                .headers()
                .get(ERROR_CODE_HEADER)
                .map(|value| value.to_str().unwrap()),
            expected_code
        );
        assert!(response.headers().get(CLIENT_REPLAY_HEADER).is_none());
        assert!(response.headers().get(header::RETRY_AFTER).is_none());

        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(body.as_ref(), expected_body);
    }

    #[tokio::test]
    async fn unsupported_reasoning_effort_is_an_openai_invalid_request_error() {
        let error = ApiError::UnsupportedReasoningEffort(
            web::model_request_policy::UnsupportedReasoningEffort::for_test(
                "reasoning_effort",
                "glm-5-3",
                "medium",
                vec!["low", "high", "max"],
            ),
        );
        assert_error_response(
            error,
            StatusCode::BAD_REQUEST,
            br#"{"status":400,"message":"Unsupported value: 'medium' is not supported with the 'glm-5-3' model. Supported values are: 'low', 'high', 'max'.","error":{"message":"Unsupported value: 'medium' is not supported with the 'glm-5-3' model. Supported values are: 'low', 'high', 'max'.","code":"unsupported_value","type":"invalid_request_error","param":"reasoning_effort"}}"#,
            Some("unsupported_value"),
        )
        .await;
    }

    #[tokio::test]
    async fn actionable_inference_errors_add_openai_details_and_preserve_legacy_fields() {
        let cases: [(ApiError, StatusCode, &[u8], &str); 6] = [
            (
                ApiError::UsageLimitReached,
                StatusCode::FORBIDDEN,
                br#"{"status":403,"message":"Usage limit reached","error":{"message":"Usage limit reached","code":"usage_limit_reached"}}"#,
                "usage_limit_reached",
            ),
            (
                ApiError::ApiKeyBudgetExceeded {
                    message: "API key monthly spend cap reached",
                },
                StatusCode::FORBIDDEN,
                br#"{"status":403,"message":"API key monthly spend cap reached","error":{"message":"API key monthly spend cap reached","code":"api_key_budget_exceeded"}}"#,
                "api_key_budget_exceeded",
            ),
            (
                ApiError::FreeTokenLimitExceeded,
                StatusCode::FORBIDDEN,
                br#"{"status":403,"message":"Free tier token limit exceeded","error":{"message":"Free tier token limit exceeded","code":"free_tier_token_limit_exceeded"}}"#,
                "free_tier_token_limit_exceeded",
            ),
            (
                ApiError::ModelNotAvailableOnPlan,
                StatusCode::FORBIDDEN,
                br#"{"status":403,"message":"Model not available on current plan","error":{"message":"Model not available on current plan","code":"model_not_available_on_plan"}}"#,
                "model_not_available_on_plan",
            ),
            (
                ApiError::ModelNotAvailable,
                StatusCode::NOT_FOUND,
                br#"{"status":404,"message":"Model not found or not available to this account","error":{"message":"Model not found or not available to this account","code":"model_not_found"}}"#,
                "model_not_found",
            ),
            (
                ApiError::MessageExceedsContextLimit,
                StatusCode::PAYLOAD_TOO_LARGE,
                br#"{"status":413,"message":"Message exceeds context limit","error":{"message":"Message exceeds context limit","code":"message_exceeds_context_limit"}}"#,
                "message_exceeds_context_limit",
            ),
        ];
        for (error, status, body, code) in cases {
            assert_error_response(error, status, body, Some(code)).await;
        }
    }

    #[tokio::test]
    async fn provider_context_limit_is_an_openai_context_length_error() {
        assert_error_response(
            ApiError::InferenceProvider(
                web::provider_error::PublicProviderError::context_limit_for_test(),
            ),
            StatusCode::BAD_REQUEST,
            br#"{"status":400,"message":"Upstream provider rejected the request because it exceeds the context window. Reduce the input or requested output tokens.","error":{"message":"Upstream provider rejected the request because it exceeds the context window. Reduce the input or requested output tokens.","code":"context_length_exceeded","type":"invalid_request_error"}}"#,
            Some("context_length_exceeded"),
        )
        .await;
    }

    #[tokio::test]
    async fn system_one_rejections_carry_their_code_in_body_and_header() {
        let error = web::system_one::SystemOneRequestError::TooManyQuestions;
        let message = error.to_string();
        let body = format!(
            r#"{{"status":422,"message":"{message}","error":{{"message":"{message}","code":"system_one_too_many_questions"}}}}"#
        );
        assert_error_response(
            ApiError::SystemOneRequest(error),
            StatusCode::UNPROCESSABLE_ENTITY,
            body.as_bytes(),
            Some("system_one_too_many_questions"),
        )
        .await;
    }

    #[tokio::test]
    async fn access_token_expired_adds_code_without_changing_legacy_response() {
        assert_error_response(
            ApiError::AccessTokenExpired,
            StatusCode::UNAUTHORIZED,
            br#"{"status":401,"message":"Invalid JWT"}"#,
            Some(ACCESS_TOKEN_EXPIRED_ERROR_CODE),
        )
        .await;
    }

    #[tokio::test]
    async fn passkey_2fa_required_returns_403_with_structured_error_and_header() {
        assert_error_response(
            ApiError::Passkey2faRequired,
            StatusCode::FORBIDDEN,
            br#"{"status":403,"error":"passkey_2fa_required","message":"Passkey two-factor authentication is required for this account. Please update your app or sign in on the web."}"#,
            Some("passkey_2fa_required"),
        )
        .await;
    }

    #[tokio::test]
    async fn passkey_reset_upgrade_required_returns_426_with_structured_error_and_header() {
        assert_error_response(
            ApiError::PasskeyResetUpgradeRequired,
            StatusCode::UPGRADE_REQUIRED,
            br#"{"status":426,"error":"passkey_reset_upgrade_required","message":"This account uses passkey sign-in. Please update your app to reset your password."}"#,
            Some("passkey_reset_upgrade_required"),
        )
        .await;
    }

    #[tokio::test]
    async fn image_description_unavailable_adds_code_without_changing_legacy_response() {
        assert_error_response(
            ApiError::ImageDescriptionUnavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            br#"{"status":503,"message":"Upstream provider temporarily unavailable"}"#,
            Some(IMAGE_DESCRIPTION_UNAVAILABLE_ERROR_CODE),
        )
        .await;
    }

    #[tokio::test]
    async fn billing_account_deletion_failure_is_actionable_without_automatic_replay() {
        let response = ApiError::BillingCleanupUnavailable.into_response();
        assert!(response.headers().get(CLIENT_REPLAY_HEADER).is_none());
        assert_error_response(
            ApiError::BillingCleanupUnavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            br#"{"status":503,"message":"Billing cleanup is unavailable. Cancel your subscription manually, then try deleting your account again. Your account has not been deleted."}"#,
            Some("billing_account_deletion_failed"),
        ).await;
    }

    #[tokio::test]
    async fn generic_service_unavailable_remains_uncoded() {
        assert_error_response(
            ApiError::ServiceUnavailable,
            StatusCode::SERVICE_UNAVAILABLE,
            br#"{"status":503,"message":"Upstream provider temporarily unavailable"}"#,
            None,
        )
        .await;
    }

    #[tokio::test]
    async fn generic_bad_request_and_invalid_jwt_are_not_recoverable() {
        assert_error_response(
            ApiError::BadRequest,
            StatusCode::BAD_REQUEST,
            br#"{"status":400,"message":"Bad Request"}"#,
            None,
        )
        .await;
        assert_error_response(
            ApiError::InvalidJwt,
            StatusCode::UNAUTHORIZED,
            br#"{"status":401,"message":"Invalid JWT"}"#,
            None,
        )
        .await;
    }

    #[tokio::test]
    async fn inference_capacity_contract_is_sanitized_and_replay_is_explicit() {
        let response = ApiError::InferenceCapacity {
            status: StatusCode::TOO_MANY_REQUESTS,
            retry_after: Some(Duration::from_secs(9)),
            client_replay_safe: true,
        }
        .into_response();

        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(response.headers()[ERROR_CONTRACT_HEADER], "1");
        assert_eq!(
            response.headers()[ERROR_CODE_HEADER],
            INFERENCE_CAPACITY_ERROR_CODE
        );
        assert_eq!(response.headers()[CLIENT_REPLAY_HEADER], "safe");
        assert_eq!(response.headers()[header::RETRY_AFTER], "9");
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        assert_eq!(
            body.as_ref(),
            br#"{"status":429,"message":"Inference capacity is temporarily unavailable"}"#
        );

        let response = ApiError::InferenceCapacity {
            status: StatusCode::SERVICE_UNAVAILABLE,
            retry_after: None,
            client_replay_safe: false,
        }
        .into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(response.headers().get(CLIENT_REPLAY_HEADER).is_none());
        assert!(response.headers().get(header::RETRY_AFTER).is_none());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenClaims {
    // Subject (whom token refers to)
    pub sub: String, // This will now be the UUID
    // Expiration time (as UTC timestamp)
    pub exp: i64,
    // Issued at (as UTC timestamp)
    pub iat: i64,
    // Audience
    pub aud: String,
}

#[derive(Debug, Clone)]
pub struct Config {
    jwt_keys: jwt::JwtKeys,
    access_token_maxage: i64,
    refresh_token_maxage: i64,
    allow_legacy_stateless_user_tokens: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AppMode {
    Local,
    Dev,
    Preview,
    Prod,
    Custom(String),
}

impl fmt::Display for AppMode {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            AppMode::Local => write!(f, "local"),
            AppMode::Dev => write!(f, "dev"),
            AppMode::Preview => write!(f, "preview"),
            AppMode::Prod => write!(f, "prod"),
            AppMode::Custom(_) => write!(f, "custom"),
        }
    }
}

impl FromStr for AppMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "local" => Ok(AppMode::Local),
            "dev" => Ok(AppMode::Dev),
            "preview" => Ok(AppMode::Preview),
            "prod" => Ok(AppMode::Prod),
            "custom" => {
                // For custom mode, get the ENV_NAME
                match std::env::var("ENV_NAME") {
                    Ok(env_name) => Ok(AppMode::Custom(env_name)),
                    Err(_) => Err("ENV_NAME must be set when using custom mode".to_string()),
                }
            }
            _ => Err(format!("Invalid app mode: {}", s)),
        }
    }
}

fn normalize_optional_env(value: Result<String, env::VarError>) -> Option<String> {
    value
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn optional_env(name: &str) -> Option<String> {
    normalize_optional_env(env::var(name))
}

/// Default `RUST_LOG` when unset. The binary crate is `opensecret`; the old
/// `sg_backend` default matched no events, so local `cargo run` was silent.
const DEFAULT_RUST_LOG_FILTER: &str = "opensecret=debug";

fn default_log_filter(app_mode: &AppMode) -> &'static str {
    match app_mode {
        AppMode::Prod => "info,opensecret=debug",
        _ => DEFAULT_RUST_LOG_FILTER,
    }
}

fn init_tracing(app_mode: &AppMode) -> Result<(), Error> {
    let filter = EnvFilter::new(
        std::env::var("RUST_LOG").unwrap_or_else(|_| default_log_filter(app_mode).to_owned()),
    );
    let fmt = tracing_subscriber::fmt::layer().with_ansi(false);
    if matches!(app_mode, AppMode::Local) {
        // File-redirected stdout is block-buffered; local debug needs lines
        // to appear in workspace / `cargo run` logs immediately.
        tracing_subscriber::registry()
            .with(filter)
            .with(fmt.with_writer(|| std::io::LineWriter::new(std::io::stdout())))
            .try_init()?;
    } else {
        tracing_subscriber::registry()
            .with(filter)
            .with(fmt)
            .try_init()?;
    }
    Ok(())
}

#[cfg(test)]
mod optional_env_tests {
    use super::*;

    #[test]
    fn absent_or_blank_values_are_not_configured() {
        assert_eq!(normalize_optional_env(Err(env::VarError::NotPresent)), None);
        assert_eq!(normalize_optional_env(Ok(String::new())), None);
        assert_eq!(normalize_optional_env(Ok(" \t\n ".to_string())), None);
    }

    #[test]
    fn configured_values_are_trimmed() {
        assert_eq!(
            normalize_optional_env(Ok("  configured value  ".to_string())),
            Some("configured value".to_string())
        );
    }
}

#[cfg(test)]
mod default_log_filter_tests {
    use super::*;

    #[test]
    fn production_binary_defaults_to_opensecret_debug() {
        assert_eq!(default_log_filter(&AppMode::Prod), "info,opensecret=debug");
    }

    #[test]
    fn default_filter_targets_the_opensecret_crate() {
        assert!(
            DEFAULT_RUST_LOG_FILTER
                .split(',')
                .any(|directive| directive == "opensecret=debug"),
            "local default must enable opensecret=debug: {DEFAULT_RUST_LOG_FILTER}"
        );
        for stale in [
            "sg_backend",
            "axum_login",
            "tower_sessions",
            "sqlx",
            "tower_http",
        ] {
            assert!(
                !DEFAULT_RUST_LOG_FILTER.contains(stale),
                "default names {stale}, which emits no events here: {DEFAULT_RUST_LOG_FILTER}"
            );
        }
    }
}

pub(crate) const PASSKEY_FIRST_ENROLLMENT_IN_FLIGHT_METRIC: &str =
    "passkey_first_enrollment_in_flight";

/// Drop guard tracking an in-flight first-passkey enrollment from before the
/// uncached `os-flags` lookup through PostgreSQL commit or rollback.
pub(crate) struct FirstEnrollmentDrainGuard {
    app_counter: Arc<std::sync::atomic::AtomicU64>,
}

impl FirstEnrollmentDrainGuard {
    fn enter(app_counter: Arc<std::sync::atomic::AtomicU64>) -> Self {
        app_counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let node_in_flight = web::increment_in_flight_first_enrollments();
        tracing::info!(
            metric = PASSKEY_FIRST_ENROLLMENT_IN_FLIGHT_METRIC,
            in_flight_first_enrollments = node_in_flight,
            "entered first passkey enrollment admission window"
        );
        Self { app_counter }
    }
}

impl Drop for FirstEnrollmentDrainGuard {
    fn drop(&mut self) {
        self.app_counter
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        let node_in_flight = web::decrement_in_flight_first_enrollments();
        tracing::info!(
            metric = PASSKEY_FIRST_ENROLLMENT_IN_FLIGHT_METRIC,
            in_flight_first_enrollments = node_in_flight,
            "exited first passkey enrollment admission window"
        );
    }
}

/// Resolves the optional local-development override for first passkey
/// enrollment. Strictly returns `false` outside `AppMode::Local`.
pub(crate) fn resolve_local_passkey_first_enrollment_override(
    app_mode: &AppMode,
    raw_env: Option<&str>,
) -> bool {
    if *app_mode != AppMode::Local {
        return false;
    }
    matches!(
        raw_env.map(str::trim),
        Some(value) if value.eq_ignore_ascii_case("true") || value == "1"
    )
}

#[cfg(test)]
mod first_enrollment_gate_unit_tests {
    use super::*;

    #[test]
    fn local_first_enrollment_override_defaults_closed_and_is_ignored_outside_local() {
        assert!(!resolve_local_passkey_first_enrollment_override(
            &AppMode::Local,
            None
        ));
        assert!(!resolve_local_passkey_first_enrollment_override(
            &AppMode::Local,
            Some("false")
        ));
        assert!(!resolve_local_passkey_first_enrollment_override(
            &AppMode::Local,
            Some("0")
        ));
        assert!(resolve_local_passkey_first_enrollment_override(
            &AppMode::Local,
            Some("true")
        ));
        assert!(resolve_local_passkey_first_enrollment_override(
            &AppMode::Local,
            Some(" 1 ")
        ));

        for non_local in [
            AppMode::Prod,
            AppMode::Dev,
            AppMode::Preview,
            AppMode::Custom("staging".to_owned()),
        ] {
            for raw in [Some("true"), Some("TRUE"), Some("1")] {
                assert!(
                    !resolve_local_passkey_first_enrollment_override(&non_local, raw),
                    "override must be ignored in {non_local:?} for raw={raw:?}"
                );
            }
        }
    }

    #[test]
    fn first_enrollment_disabled_error_is_503_with_distinct_error_code() {
        let disabled = ApiError::PasskeyFirstEnrollmentDisabled.into_response();
        assert_eq!(disabled.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            disabled
                .headers()
                .get(ERROR_CODE_HEADER)
                .and_then(|v| v.to_str().ok()),
            Some(PASSKEY_FIRST_ENROLLMENT_DISABLED_ERROR_CODE)
        );

        let webauthn_unavailable = ApiError::ServiceUnavailable.into_response();
        assert_eq!(
            webauthn_unavailable.status(),
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert!(
            webauthn_unavailable
                .headers()
                .get(ERROR_CODE_HEADER)
                .is_none(),
            "generic ServiceUnavailable must stay distinct from passkey_first_enrollment_disabled"
        );
    }
}

#[derive(Clone)]
pub struct AppState {
    hosted: Option<hosted::MapleProject>,
    hosted_oauth: Option<Arc<hosted::HostedOAuth>>,
    app_mode: AppMode,
    db: Arc<dyn DBConnection + Send + Sync>,
    config: Config,
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    enclave_key: Vec<u8>,
    maple_dp_rank_hmac_key: zeroize::Zeroizing<[u8; 32]>,
    provider_client: Arc<ProviderClient>,
    proxy_router: Arc<ProxyRouter>,
    provider_router: Arc<ProviderRouter>,
    rate_limits: web::rate_limit::RateLimits,
    #[cfg(test)]
    mock_resend: Option<recovery_route_tests::MockResend>,
    resend_api_key: Option<String>,
    oauth_manager: Arc<OAuthManager>,
    sqs_publisher: Option<Arc<SqsEventPublisher>>,
    billing_client: Option<BillingClient>,
    os_flags_client: Option<os_flags::OsFlagsClient>,
    /// Local-only development override for first passkey enrollment when no
    /// `os-flags` client is configured. Always `false` outside `AppMode::Local`.
    local_allow_passkey_first_enrollment: bool,
    /// Active first-passkey enrollment requests in the pre-fetch-to-commit
    /// drain window for this `AppState`.
    in_flight_first_enrollments: Arc<std::sync::atomic::AtomicU64>,
    /// Cumulative monotonic budget for first passkey enrollment admission and
    /// transaction execution.
    first_enrollment_budget: db::FirstEnrollmentBudgetConfig,
    responses_message_reservations: ResponseMessageReservations,
    apple_jwt_verifier: Arc<AppleJwtVerifier>,
    response_executions: web::responses::ResponseExecutionRegistry,
    kagi_client: Option<Arc<crate::kagi::KagiClient>>,
    exa_client: Option<Arc<crate::exa::ExaClient>>,
    remote_relay_token: Option<zeroize::Zeroizing<String>>,
    /// Pinned `webauthn-rs-core` verifier derived from `app_mode`. `None`
    /// fails closed: every passkey operation must be rejected.
    webauthn: Option<passkeys::WebAuthnConfig>,
    /// Bounded enclave-memory store for in-flight WebAuthn registration,
    /// login, and step-up challenges.
    passkey_challenges: passkeys::PasskeyChallengeStore,
    /// Bounded enclave-memory store for single-use action-scoped step-up
    /// grants issued by `/protected/passkeys/step-up/finish`.
    passkey_step_up_grants: passkeys::StepUpGrantStore,
}

pub(crate) struct VerifiedPasswordSnapshot {
    pub(crate) verifier: zeroize::Zeroizing<String>,
    pub(crate) password_enc: Vec<u8>,
}

impl fmt::Debug for VerifiedPasswordSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VerifiedPasswordSnapshot")
            .field("verifier", &"[redacted]")
            .field("password_enc", &"[redacted]")
            .finish()
    }
}

#[derive(Clone, Copy)]
enum RecoveryResetMode {
    Preserve,
    RecoverPasskeys,
}

enum PasswordResetV2Outcome {
    /// Tokens for a password-only account; the passkey outcomes sign in
    /// again instead of extending the reset session.
    Password(AuthContext),
    PasskeyLoginRequired,
    PasskeysRecovered,
}

pub(crate) enum AccountPasskeyState {
    Disabled,
    Enabled {
        passkeys: Vec<models::user_passkeys::UserPasskey>,
    },
}

#[derive(Clone, Default)]
pub(crate) struct ResponseMessageReservations {
    active: Arc<StdMutex<HashSet<Uuid>>>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ResponseMessageReservationError {
    AlreadyReserved,
    Unavailable,
}

pub(crate) struct ResponseMessageReservation {
    message_uuid: Uuid,
    active: Arc<StdMutex<HashSet<Uuid>>>,
}

impl ResponseMessageReservations {
    pub(crate) fn try_reserve(
        &self,
        message_uuid: Uuid,
    ) -> Result<ResponseMessageReservation, ResponseMessageReservationError> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| ResponseMessageReservationError::Unavailable)?;
        if !active.insert(message_uuid) {
            return Err(ResponseMessageReservationError::AlreadyReserved);
        }
        drop(active);

        Ok(ResponseMessageReservation {
            message_uuid,
            active: self.active.clone(),
        })
    }
}

impl Drop for ResponseMessageReservation {
    fn drop(&mut self) {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        active.remove(&self.message_uuid);
    }
}

#[cfg(test)]
mod response_message_reservations_tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;

    #[test]
    fn one_enclave_allows_only_one_active_request_per_message_uuid() {
        let reservations = ResponseMessageReservations::default();
        let message_uuid = Uuid::new_v4();
        let first = reservations
            .try_reserve(message_uuid)
            .expect("first request reserves the message UUID");

        assert!(matches!(
            reservations.try_reserve(message_uuid),
            Err(ResponseMessageReservationError::AlreadyReserved)
        ));

        drop(first);
        assert!(reservations.try_reserve(message_uuid).is_ok());
    }

    #[test]
    fn concurrent_duplicate_cannot_begin_while_the_owner_is_active() {
        let reservations = ResponseMessageReservations::default();
        let message_uuid = Uuid::new_v4();
        let owner_reservations = reservations.clone();
        let (owner_ready_tx, owner_ready_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let owner = thread::spawn(move || {
            let _reservation = owner_reservations
                .try_reserve(message_uuid)
                .expect("owner reserves the message UUID");
            owner_ready_tx.send(()).expect("signal owner readiness");
            release_rx.recv().expect("wait for release");
        });

        owner_ready_rx.recv().expect("owner becomes ready");
        assert!(matches!(
            reservations.try_reserve(message_uuid),
            Err(ResponseMessageReservationError::AlreadyReserved)
        ));

        release_tx.send(()).expect("release owner");
        owner.join().expect("owner thread exits");
        assert!(reservations.try_reserve(message_uuid).is_ok());
    }
}

#[derive(Debug, Clone)]
struct AuthenticatedUser {
    user: User,
    auth_context: AuthContext,
}

#[derive(Default)]
pub struct AppStateBuilder {
    rate_limits: web::rate_limit::RateLimits,
    app_mode: Option<AppMode>,
    db: Option<Arc<dyn DBConnection + Send + Sync>>,
    enclave_key: Option<Vec<u8>>,
    aws_credential_manager: Option<Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>>,
    openai_api_key: Option<String>,
    openai_api_base: Option<String>,
    tinfoil_api_key: Option<String>,
    maple_inference_api_key: Option<String>,
    #[cfg(test)]
    tinfoil_api_base: Option<String>,
    jwt_secret: Option<Vec<u8>>,
    resend_api_key: Option<String>,
    apple_client_secret: Option<String>,
    apple_client_id: Option<String>,
    sqs_queue_maple_events_url: Option<String>,
    sqs_publisher: Option<Arc<SqsEventPublisher>>,
    billing_api_key: Option<String>,
    billing_server_url: Option<String>,
    os_flags_base_url: Option<String>,
    os_flags_api_key: Option<String>,
    local_allow_passkey_first_enrollment: bool,
    #[cfg(test)]
    first_enrollment_budget: Option<db::FirstEnrollmentBudgetConfig>,
    kagi_api_key: Option<String>,
    exa_api_key: Option<String>,
    remote_relay_token: Option<zeroize::Zeroizing<String>>,
}

impl AppStateBuilder {
    fn rate_limits(mut self, rate_limits: web::rate_limit::RateLimits) -> Self {
        self.rate_limits = rate_limits;
        self
    }
    pub fn remote_relay_token(mut self, token: Option<zeroize::Zeroizing<String>>) -> Self {
        self.remote_relay_token = token;
        self
    }
    pub fn app_mode(mut self, app_mode: AppMode) -> Self {
        self.app_mode = Some(app_mode);
        self
    }

    pub fn db(mut self, db: Arc<dyn DBConnection + Send + Sync>) -> Self {
        self.db = Some(db);
        self
    }

    pub fn enclave_key(mut self, enclave_key: Vec<u8>) -> Self {
        self.enclave_key = Some(enclave_key);
        self
    }

    pub fn aws_credential_manager(
        mut self,
        aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    ) -> Self {
        self.aws_credential_manager = Some(aws_credential_manager);
        self
    }

    pub fn openai_api_key(mut self, openai_api_key: Option<String>) -> Self {
        self.openai_api_key = openai_api_key;
        self
    }

    pub fn openai_api_base(mut self, openai_api_base: String) -> Self {
        self.openai_api_base = Some(openai_api_base);
        self
    }

    pub fn tinfoil_api_key(mut self, tinfoil_api_key: String) -> Self {
        self.tinfoil_api_key = Some(tinfoil_api_key);
        self
    }

    pub fn maple_inference_api_key(mut self, api_key: Option<String>) -> Self {
        self.maple_inference_api_key = api_key.filter(|key| !key.trim().is_empty());
        self
    }

    #[cfg(test)]
    pub fn tinfoil_api_base(mut self, tinfoil_api_base: String) -> Self {
        self.tinfoil_api_base = Some(tinfoil_api_base);
        self
    }

    pub fn jwt_secret(mut self, jwt_secret: Vec<u8>) -> Self {
        self.jwt_secret = Some(jwt_secret);
        self
    }

    pub fn resend_api_key(mut self, resend_api_key: Option<String>) -> Self {
        self.resend_api_key = resend_api_key;
        self
    }

    pub fn apple_client_secret(mut self, apple_client_secret: Option<String>) -> Self {
        self.apple_client_secret = apple_client_secret;
        self
    }

    pub fn apple_client_id(mut self, apple_client_id: Option<String>) -> Self {
        self.apple_client_id = apple_client_id;
        self
    }

    pub fn sqs_queue_maple_events_url(
        mut self,
        sqs_queue_maple_events_url: Option<String>,
    ) -> Self {
        self.sqs_queue_maple_events_url = sqs_queue_maple_events_url;
        self
    }

    pub fn sqs_publisher(mut self, sqs_publisher: Option<Arc<SqsEventPublisher>>) -> Self {
        self.sqs_publisher = sqs_publisher;
        self
    }

    pub fn billing_api_key(mut self, billing_api_key: Option<String>) -> Self {
        self.billing_api_key = billing_api_key;
        self
    }

    pub fn billing_server_url(mut self, billing_server_url: Option<String>) -> Self {
        self.billing_server_url = billing_server_url;
        self
    }

    pub fn os_flags_base_url(mut self, os_flags_base_url: Option<String>) -> Self {
        self.os_flags_base_url = os_flags_base_url;
        self
    }

    pub fn os_flags_api_key(mut self, os_flags_api_key: Option<String>) -> Self {
        self.os_flags_api_key = os_flags_api_key;
        self
    }

    pub fn local_allow_passkey_first_enrollment(mut self, allow: bool) -> Self {
        self.local_allow_passkey_first_enrollment = allow;
        self
    }

    #[cfg(test)]
    pub(crate) fn first_enrollment_budget(
        mut self,
        budget: db::FirstEnrollmentBudgetConfig,
    ) -> Self {
        self.first_enrollment_budget = Some(budget);
        self
    }

    pub fn kagi_api_key(mut self, kagi_api_key: Option<String>) -> Self {
        self.kagi_api_key = kagi_api_key;
        self
    }

    pub fn exa_api_key(mut self, exa_api_key: Option<String>) -> Self {
        self.exa_api_key = exa_api_key;
        self
    }

    pub async fn build(self) -> Result<AppState, Error> {
        let app_mode = self
            .app_mode
            .ok_or(Error::BuilderError("app_mode is required".to_string()))?;
        let db = self
            .db
            .ok_or(Error::BuilderError("db is required".to_string()))?;
        let enclave_key = self
            .enclave_key
            .ok_or(Error::BuilderError("enclave_key is required".to_string()))?;
        let aws_credential_manager = self.aws_credential_manager.ok_or(Error::BuilderError(
            "aws_credential_manager is required".to_string(),
        ))?;
        let openai_api_base = self.openai_api_base.ok_or(Error::BuilderError(
            "openai_api_base is required".to_string(),
        ))?;
        let jwt_secret = self
            .jwt_secret
            .ok_or(Error::BuilderError("jwt_secret is required".to_string()))?;

        #[cfg(test)]
        let provider_client = if let Some(tinfoil_api_base) = self.tinfoil_api_base {
            ProviderClient::for_test(tinfoil_api_base)
        } else {
            let tinfoil_api_key = self.tinfoil_api_key.ok_or(Error::BuilderError(
                "tinfoil_api_key is required".to_string(),
            ))?;
            ProviderClient::new(tinfoil_api_key).await
        }
        .map_err(|error| {
            Error::BuilderError(format!("Failed to initialize provider client: {error}"))
        })?;

        #[cfg(not(test))]
        let provider_client = {
            let tinfoil_api_key = self.tinfoil_api_key.ok_or(Error::BuilderError(
                "tinfoil_api_key is required".to_string(),
            ))?;
            ProviderClient::new(tinfoil_api_key)
                .await
                .map_err(|error| {
                    Error::BuilderError(format!("Failed to initialize provider client: {error}"))
                })?
        };
        let provider_client = provider_client
            .with_maple_api_key(self.maple_inference_api_key.clone())
            .map_err(|error| {
                Error::BuilderError(format!("Failed to initialize dedicated provider: {error}"))
            })?;
        let provider_client = Arc::new(provider_client);

        let raw_legacy_policy = optional_env("ALLOW_LEGACY_STATELESS_USER_TOKENS");
        let allow_legacy_stateless_user_tokens = match raw_legacy_policy.as_deref() {
            None => true,
            Some(raw) => match raw.to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" | "on" => true,
                "0" | "false" | "no" | "off" => false,
                other => {
                    tracing::warn!(
                        value = other,
                        "Unrecognized ALLOW_LEGACY_STATELESS_USER_TOKENS value; defaulting to true"
                    );
                    true
                }
            },
        };
        tracing::info!(
            allow_legacy_stateless_user_tokens,
            "Resolved legacy stateless user token policy"
        );
        let config = Config {
            jwt_keys: jwt::JwtKeys::new(jwt_secret)?,
            access_token_maxage: 60,  // 60 minutes
            refresh_token_maxage: 30, // 30 days
            allow_legacy_stateless_user_tokens,
        };

        // Log the public key in hex format
        tracing::info!(
            "JWT ES256K public key (hex): {}",
            hex::encode(config.jwt_keys.public_key().serialize())
        );

        let mut oauth_manager = OAuthManager::new();

        // Initialize GitHub provider
        let github_provider = GithubProvider::new(db.clone()).await.map_err(|e| {
            error!("Failed to initialize GitHub OAuth provider: {:?}", e);
            Error::BuilderError("Failed to initialize GitHub OAuth provider".to_string())
        })?;
        oauth_manager.add_provider("github".to_string(), Box::new(github_provider));

        // Initialize Google provider
        let google_provider = GoogleProvider::new(db.clone()).await.map_err(|e| {
            error!("Failed to initialize Google OAuth provider: {:?}", e);
            Error::BuilderError("Failed to initialize Google OAuth provider".to_string())
        })?;
        oauth_manager.add_provider("google".to_string(), Box::new(google_provider));

        // Initialize Apple provider
        let apple_provider = AppleProvider::new(db.clone()).await.map_err(|e| {
            error!("Failed to initialize Apple OAuth provider: {:?}", e);
            Error::BuilderError("Failed to initialize Apple OAuth provider".to_string())
        })?;
        oauth_manager.add_provider("apple".to_string(), Box::new(apple_provider));

        let oauth_manager = Arc::new(oauth_manager);

        // Initialize SQS publisher if URL is provided
        let sqs_publisher = if let Some(ref queue_url) = self.sqs_queue_maple_events_url {
            // Use the same region as AWS credentials if available
            let region = if let Some(creds) = aws_credential_manager.read().await.as_ref() {
                creds.get_credentials().await.map(|c| c.region)
            } else {
                None
            };

            Some(Arc::new(
                SqsEventPublisher::new(queue_url.clone(), region, aws_credential_manager.clone())
                    .await,
            ))
        } else {
            None
        };

        let billing_client = if let (Some(api_key), Some(base_url)) =
            (self.billing_api_key, self.billing_server_url)
        {
            tracing::debug!("Billing client is configured.");
            Some(BillingClient::new(api_key, base_url))
        } else {
            tracing::debug!("Billing client not configured");
            None
        };

        let os_flags_client = if let Some(base_url) = self.os_flags_base_url {
            tracing::debug!("os-flags client is configured.");
            Some(
                os_flags::OsFlagsClient::new(base_url, self.os_flags_api_key).map_err(|e| {
                    Error::BuilderError(format!("Failed to initialize os-flags client: {e}"))
                })?,
            )
        } else {
            tracing::debug!("os-flags client not configured");
            None
        };

        // Initialize the AppleJwtVerifier
        let apple_jwt_verifier = Arc::new(AppleJwtVerifier::new());

        // Tinfoil routing is identified here, but the in-process SDK resolves
        // and attests its enclave independently in the background. Its control
        // plane therefore cannot gate AppState construction or non-Tinfoil routes.
        let proxy_router = Arc::new(
            ProxyRouter::new(
                openai_api_base.clone(),
                self.openai_api_key.clone(),
                provider_client.tinfoil_base_url(),
            )
            .with_maple_api_key(self.maple_inference_api_key.clone())
            .with_maple_readiness(provider_client.maple_readiness()),
        );
        let provider_router = Arc::new(ProviderRouter::default());
        if proxy_router.continuum_proxy().is_none() {
            tracing::warn!(
                "System One endpoint unavailable: the default inference proxy is not Continuum"
            );
        }

        let kagi_client = if let Some(ref api_key) = self.kagi_api_key {
            tracing::info!("Initializing Kagi client");
            match crate::kagi::KagiClient::new(api_key.clone()) {
                Ok(client) => {
                    tracing::debug!("Kagi client initialized successfully");
                    Some(Arc::new(client))
                }
                Err(e) => {
                    tracing::error!(
                        "Failed to initialize Kagi client: {:?}. Web search will be unavailable.",
                        e
                    );
                    None
                }
            }
        } else {
            tracing::debug!("Kagi API key not configured, web search will be unavailable");
            None
        };

        let exa_client = if let Some(ref api_key) = self.exa_api_key {
            tracing::info!("Initializing Exa client");
            match crate::exa::ExaClient::new(api_key.clone()) {
                Ok(client) => {
                    tracing::debug!("Exa client initialized successfully");
                    Some(Arc::new(client))
                }
                Err(e) => {
                    tracing::error!(
                        "Failed to initialize Exa client: {:?}. Web search V2 will be unavailable.",
                        e
                    );
                    None
                }
            }
        } else {
            tracing::debug!("Exa API key not configured, web search V2 will be unavailable");
            None
        };

        let maple_dp_rank_hmac_key = zeroize::Zeroizing::new(
            maple_inference::derive_dp_rank_hmac_key(&enclave_key).map_err(|_| {
                Error::EncryptionError("Failed to derive Maple DP rank HMAC key".to_string())
            })?,
        );

        let webauthn = match passkeys::WebAuthnConfig::from_app_mode(
            &app_mode,
            optional_env("WEBAUTHN_ALLOWED_ORIGINS").as_deref(),
        ) {
            Ok(config) => {
                tracing::info!(
                    rp_id = %config.rp_id(),
                    allowed_origins = config.allowed_origins().len(),
                    "WebAuthn passkey verification enabled"
                );
                Some(config)
            }
            Err(error) => {
                // No separate "disabled" info line here: this warn is the
                // single source, and it carries the actual reason (unsupported
                // app mode vs rejected WEBAUTHN_ALLOWED_ORIGINS).
                tracing::warn!(
                    error = %error,
                    app_mode = %app_mode,
                    "WebAuthn disabled; passkey operations will be rejected"
                );
                None
            }
        };

        let local_allow_passkey_first_enrollment =
            app_mode == AppMode::Local && self.local_allow_passkey_first_enrollment;
        #[cfg(test)]
        let first_enrollment_budget = self.first_enrollment_budget.unwrap_or_default();
        #[cfg(not(test))]
        let first_enrollment_budget = db::FirstEnrollmentBudgetConfig::default();

        Ok(AppState {
            hosted: hosted::MapleProject::resolve(&app_mode, db.as_ref())?,
            hosted_oauth: None,
            app_mode,
            db,
            config,
            aws_credential_manager,
            enclave_key,
            maple_dp_rank_hmac_key,
            provider_client,
            proxy_router,
            provider_router,
            rate_limits: self.rate_limits,
            #[cfg(test)]
            mock_resend: None,
            resend_api_key: self.resend_api_key,
            oauth_manager,
            sqs_publisher,
            billing_client,
            os_flags_client,
            local_allow_passkey_first_enrollment,
            in_flight_first_enrollments: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            first_enrollment_budget,
            responses_message_reservations: ResponseMessageReservations::default(),
            apple_jwt_verifier,
            response_executions: web::responses::ResponseExecutionRegistry::default(),
            kagi_client,
            exa_client,
            remote_relay_token: self.remote_relay_token,
            webauthn,
            passkey_challenges: passkeys::PasskeyChallengeStore::new(),
            passkey_step_up_grants: passkeys::StepUpGrantStore::new(),
        })
    }
}

const MAX_CONCURRENT_PASSWORD_HASHES: usize = 16;
const PASSWORD_HASH_ACQUIRE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

static PASSWORD_HASH_SEMAPHORE: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_PASSWORD_HASHES)));

static DUMMY_PASSWORD_HASH: LazyLock<String> =
    LazyLock::new(|| generate_hash("opensecret-dummy-timing-parity-verifier"));

async fn acquire_password_hash_permit_from(
    semaphore: &Arc<tokio::sync::Semaphore>,
    timeout: std::time::Duration,
) -> Result<tokio::sync::OwnedSemaphorePermit, Error> {
    tokio::time::timeout(timeout, semaphore.clone().acquire_owned())
        .await
        .map_err(|_| Error::PasswordHashBusy)?
        .map_err(|_| Error::PasswordHashBusy)
}

pub(crate) async fn acquire_password_hash_permit(
) -> Result<tokio::sync::OwnedSemaphorePermit, Error> {
    acquire_password_hash_permit_from(&PASSWORD_HASH_SEMAPHORE, PASSWORD_HASH_ACQUIRE_TIMEOUT).await
}

/// Runs a password verification against a fixed precomputed hash on the
/// blocking threadpool so missing-account and OAuth-only login attempts match
/// the latency profile of a real password check without starving Tokio workers.
pub(crate) async fn verify_dummy_password(password: String) -> Result<(), Error> {
    let permit = acquire_password_hash_permit().await?;
    task::spawn_blocking(move || {
        let _permit = permit;
        let _ = verify_password(password, &DUMMY_PASSWORD_HASH);
    })
    .await?;
    Ok(())
}

/// Normalizes and validates an email address for password registration.
/// Trims surrounding whitespace, lowercases ASCII, and rejects empty,
/// overly long, whitespace/control-bearing, or syntactically invalid addresses.
pub(crate) fn normalize_signup_email(raw: &str) -> Result<String, Error> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty()
        || normalized.len() > 254
        || normalized
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        || !validator::ValidateEmail::validate_email(&normalized)
    {
        return Err(Error::InvalidEmail);
    }
    Ok(normalized)
}

impl AppState {
    pub(crate) fn maple_dp_rank_hmac_key(&self) -> &[u8; 32] {
        &self.maple_dp_rank_hmac_key
    }

    /// WebAuthn verifier for the running app mode. `None` fails closed:
    /// callers must reject every passkey operation when it is absent.
    pub(crate) fn webauthn(&self) -> Option<&passkeys::WebAuthnConfig> {
        self.webauthn.as_ref()
    }

    pub(crate) fn passkey_challenges(&self) -> &passkeys::PasskeyChallengeStore {
        &self.passkey_challenges
    }

    pub(crate) fn passkey_step_up_grants(&self) -> &passkeys::StepUpGrantStore {
        &self.passkey_step_up_grants
    }

    pub fn os_flags(&self) -> Option<&os_flags::OsFlagsClient> {
        self.os_flags_client.as_ref()
    }

    pub(crate) fn enter_first_enrollment_in_flight(&self) -> FirstEnrollmentDrainGuard {
        FirstEnrollmentDrainGuard::enter(Arc::clone(&self.in_flight_first_enrollments))
    }

    #[cfg(test)]
    pub(crate) fn in_flight_first_enrollments(&self) -> u64 {
        self.in_flight_first_enrollments
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    pub(crate) fn new_first_enrollment_budget(&self) -> db::FirstEnrollmentBudget {
        db::FirstEnrollmentBudget::start(&self.first_enrollment_budget)
    }

    fn local_first_enrollment_override_active(&self) -> bool {
        self.app_mode == AppMode::Local
            && self.local_allow_passkey_first_enrollment
            && self.os_flags_client.is_none()
    }

    pub(crate) async fn is_passkey_first_enrollment_enabled_short_ttl(
        &self,
        user_uuid: Uuid,
    ) -> bool {
        if self.local_first_enrollment_override_active() {
            return true;
        }
        let Some(client) = &self.os_flags_client else {
            return false;
        };

        match client
            .get_bool_flag_short_ttl(user_uuid, os_flags::PASSKEY_FIRST_ENROLLMENT_FLAG_KEY)
            .await
        {
            Ok(Some(true)) => true,
            Ok(Some(false)) | Ok(None) => false,
            Err(_) => {
                warn!("os-flags short-TTL passkey first enrollment check failed; failing closed");
                false
            }
        }
    }

    pub(crate) async fn is_passkey_first_enrollment_enabled_uncached(
        &self,
        user_uuid: Uuid,
        max_timeout: Duration,
    ) -> bool {
        if self.local_first_enrollment_override_active() {
            return true;
        }
        let Some(client) = &self.os_flags_client else {
            return false;
        };

        match client
            .get_bool_flag_uncached_with_timeout(
                user_uuid,
                os_flags::PASSKEY_FIRST_ENROLLMENT_FLAG_KEY,
                max_timeout,
            )
            .await
        {
            Ok(Some(true)) => true,
            Ok(Some(false)) | Ok(None) => false,
            Err(_) => {
                warn!("os-flags uncached passkey first enrollment check failed; failing closed");
                false
            }
        }
    }

    pub async fn is_feature_enabled(&self, user_uuid: Uuid, flag_key: &str) -> bool {
        let Some(client) = &self.os_flags_client else {
            return false;
        };

        match client.is_enabled(user_uuid, flag_key).await {
            Ok(enabled) => enabled,
            Err(_) => {
                warn!("os-flags check failed");
                false
            }
        }
    }

    /// Load one billing snapshot for quota, guest, and model-plan decisions.
    /// Missing configuration, failures, and timeouts retain the existing
    /// fail-open quota behavior while granting free-model access only.
    pub(crate) async fn chat_billing_access(
        &self,
        user_uuid: Uuid,
        is_api: bool,
        api_key_id: Option<Uuid>,
    ) -> Option<ChatBillingAccess> {
        let Some(client) = &self.billing_client else {
            return None;
        };

        match tokio::time::timeout(
            Duration::from_secs(BILLING_ACCESS_TIMEOUT_SECS),
            client.chat_access(user_uuid, is_api, api_key_id),
        )
        .await
        {
            Ok(Ok(access)) => Some(access),
            Ok(Err(_)) => {
                warn!("Billing access check failed, using free model access");
                None
            }
            Err(_) => {
                warn!("Billing access check timed out, using free model access");
                None
            }
        }
    }

    fn password_login_identifier_for_user(user: &User) -> (PasswordLoginIdentifierKind, String) {
        match user.get_email() {
            Some(email) => (
                PasswordLoginIdentifierKind::Email,
                normalize_email_login_identifier(email),
            ),
            None => (
                PasswordLoginIdentifierKind::GuestUuid,
                normalize_guest_login_identifier(user.uuid),
            ),
        }
    }

    fn password_auth_binding_for_user(
        &self,
        user: &User,
        decrypted_password_verifier: &str,
    ) -> Result<AuthBinding, Error> {
        let (login_identifier_kind, normalized_login_identifier) =
            Self::password_login_identifier_for_user(user);

        compute_password_auth_binding(
            &self.enclave_key,
            user.project_id,
            user.uuid,
            login_identifier_kind,
            &normalized_login_identifier,
            decrypted_password_verifier,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))
    }

    fn password_auth_context_for_user(
        &self,
        user: &User,
        decrypted_password_verifier: &str,
    ) -> Result<AuthContext, Error> {
        let auth_binding =
            self.password_auth_binding_for_user(user, decrypted_password_verifier)?;
        Ok(AuthContext::new(
            AuthMethod::Password,
            user.project_id,
            *auth_binding.as_bytes(),
        ))
    }

    fn oauth_auth_binding_for_user(
        &self,
        user: &User,
        provider_name: &str,
        provider_user_id: &str,
    ) -> Result<AuthBinding, Error> {
        compute_oauth_auth_binding(
            &self.enclave_key,
            user.project_id,
            user.uuid,
            provider_name,
            provider_user_id,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))
    }

    fn oauth_auth_context_for_user(
        &self,
        user: &User,
        provider_name: &str,
        provider_user_id: &str,
    ) -> Result<AuthContext, Error> {
        let auth_binding =
            self.oauth_auth_binding_for_user(user, provider_name, provider_user_id)?;
        Ok(AuthContext::new(
            AuthMethod::OAuth,
            user.project_id,
            *auth_binding.as_bytes(),
        ))
    }

    fn decrypt_seed_for_auth_context(
        &self,
        user: &User,
        auth_context: &AuthContext,
    ) -> Result<zeroize::Zeroizing<Vec<u8>>, Error> {
        if user.project_id != auth_context.project_id {
            return Err(Error::AuthenticationError);
        }

        let credential_kind = match auth_context.method {
            AuthMethod::Password => CredentialKind::Password,
            AuthMethod::OAuth => CredentialKind::OAuth,
            AuthMethod::PasswordPasskey => CredentialKind::PasswordPasskey,
        };
        let auth_binding = AuthBinding::from_bytes(auth_context.auth_binding);
        let candidates = self
            .db
            .get_seed_wrap_candidates_for_user_and_kind(user.uuid, credential_kind.as_str())?;

        for candidate in candidates {
            if candidate.wrapping_version != SEED_WRAP_VERSION_V1 {
                continue;
            }

            match decrypt_seed_v1(
                &self.enclave_key,
                &candidate.seed_enc,
                user.uuid,
                user.project_id,
                credential_kind,
                &auth_binding,
            ) {
                Ok(seed) => return Ok(zeroize::Zeroizing::new(seed)),
                Err(_) => continue,
            }
        }

        Err(Error::AuthenticationError)
    }

    fn verify_seed_wrap_for_auth_context(
        &self,
        user: &User,
        auth_context: &AuthContext,
    ) -> Result<(), Error> {
        let _seed = self.decrypt_seed_for_auth_context(user, auth_context)?;
        Ok(())
    }

    pub(crate) fn new_password_seed_wrapping_for_user(
        &self,
        user: &User,
        decrypted_password_verifier: &str,
        plaintext_seed: &[u8],
    ) -> Result<NewUserSeedWrapping, Error> {
        let auth_binding =
            self.password_auth_binding_for_user(user, decrypted_password_verifier)?;

        let credential_lookup_hash =
            password_credential_lookup_hash(&self.enclave_key, user.project_id, user.uuid)
                .map_err(|e| Error::EncryptionError(e.to_string()))?;

        let seed_enc = encrypt_seed_v1(
            &self.enclave_key,
            plaintext_seed,
            user.uuid,
            user.project_id,
            CredentialKind::Password,
            &auth_binding,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        let new_wrapping = NewUserSeedWrapping::new(
            user.uuid,
            CredentialKind::Password.as_str(),
            credential_lookup_hash.as_bytes().to_vec(),
            SEED_WRAP_VERSION_V1,
            seed_enc,
        );

        self.verify_new_password_seed_wrapping_for_user(
            user,
            decrypted_password_verifier,
            plaintext_seed,
            &new_wrapping,
        )?;

        Ok(new_wrapping)
    }

    fn verify_new_password_seed_wrapping_for_user(
        &self,
        user: &User,
        decrypted_password_verifier: &str,
        plaintext_seed: &[u8],
        new_wrapping: &NewUserSeedWrapping,
    ) -> Result<(), Error> {
        let auth_binding =
            self.password_auth_binding_for_user(user, decrypted_password_verifier)?;
        let decrypted_seed = zeroize::Zeroizing::new(
            decrypt_seed_v1(
                &self.enclave_key,
                &new_wrapping.seed_enc,
                user.uuid,
                user.project_id,
                CredentialKind::Password,
                &auth_binding,
            )
            .map_err(|e| Error::EncryptionError(e.to_string()))?,
        );

        if decrypted_seed.as_slice() != plaintext_seed {
            return Err(Error::EncryptionError(
                "New password seed wrap verification failed".to_string(),
            ));
        }

        Ok(())
    }

    #[cfg(test)]
    fn create_password_seed_wrap_for_user(
        &self,
        user: &User,
        decrypted_password_verifier: &str,
        plaintext_seed: &[u8],
    ) -> Result<(), Error> {
        let new_wrapping = self.new_password_seed_wrapping_for_user(
            user,
            decrypted_password_verifier,
            plaintext_seed,
        )?;

        self.db.upsert_user_seed_wrapping(new_wrapping)?;
        Ok(())
    }

    fn create_user_with_password_seed_wrap(
        &self,
        new_user: NewUser,
        decrypted_password_verifier: &str,
        plaintext_seed: &[u8],
    ) -> Result<User, Error> {
        let conn = &mut self
            .db
            .get_pool()
            .get()
            .map_err(|_| Error::DatabaseError(DBError::ConnectionError))?;

        conn.transaction::<_, CreateUserSeedWrapTransactionError, _>(|conn| {
            let user = new_user.insert(conn)?;
            let new_wrapping = self.new_password_seed_wrapping_for_user(
                &user,
                decrypted_password_verifier,
                plaintext_seed,
            )?;
            new_wrapping.upsert_by_credential(conn)?;
            Ok(user)
        })
        .map_err(Error::from)
    }

    fn new_oauth_seed_wrapping_for_user(
        &self,
        user: &User,
        provider_name: &str,
        provider_user_id: &str,
        plaintext_seed: &[u8],
    ) -> Result<NewUserSeedWrapping, Error> {
        let auth_binding =
            self.oauth_auth_binding_for_user(user, provider_name, provider_user_id)?;
        let credential_lookup_hash = oauth_credential_lookup_hash(
            &self.enclave_key,
            user.project_id,
            user.uuid,
            provider_name,
            provider_user_id,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        let seed_enc = encrypt_seed_v1(
            &self.enclave_key,
            plaintext_seed,
            user.uuid,
            user.project_id,
            CredentialKind::OAuth,
            &auth_binding,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        let new_wrapping = NewUserSeedWrapping::new(
            user.uuid,
            CredentialKind::OAuth.as_str(),
            credential_lookup_hash.as_bytes().to_vec(),
            SEED_WRAP_VERSION_V1,
            seed_enc,
        );

        self.verify_new_oauth_seed_wrapping_for_user(
            user,
            provider_name,
            provider_user_id,
            plaintext_seed,
            &new_wrapping,
        )?;

        Ok(new_wrapping)
    }

    #[cfg(test)]
    fn create_oauth_seed_wrap_for_user(
        &self,
        user: &User,
        provider_name: &str,
        provider_user_id: &str,
        plaintext_seed: &[u8],
    ) -> Result<(), Error> {
        let new_wrapping = self.new_oauth_seed_wrapping_for_user(
            user,
            provider_name,
            provider_user_id,
            plaintext_seed,
        )?;

        self.db.upsert_user_seed_wrapping(new_wrapping)?;
        Ok(())
    }

    pub fn create_user_with_oauth_seed_wrap(
        &self,
        new_user: NewUser,
        provider_id: i32,
        provider_name: &str,
        provider_user_id: &str,
        access_token_enc: Vec<u8>,
        plaintext_seed: &[u8],
    ) -> Result<User, Error> {
        let conn = &mut self
            .db
            .get_pool()
            .get()
            .map_err(|_| Error::DatabaseError(DBError::ConnectionError))?;

        conn.transaction::<_, CreateUserSeedWrapTransactionError, _>(|conn| {
            let user = new_user.insert(conn)?;

            let new_connection = NewUserOAuthConnection {
                user_id: user.uuid,
                provider_id,
                provider_user_id: provider_user_id.to_string(),
                access_token_enc,
                refresh_token_enc: None,
                expires_at: None,
            };
            new_connection.insert(conn)?;

            let new_wrapping = self.new_oauth_seed_wrapping_for_user(
                &user,
                provider_name,
                provider_user_id,
                plaintext_seed,
            )?;
            new_wrapping.upsert_by_credential(conn)?;

            let new_verification = NewEmailVerification::new(user.uuid, 24, true);
            new_verification.insert(conn)?;

            Ok(user)
        })
        .map_err(Error::from)
    }

    fn verify_new_oauth_seed_wrapping_for_user(
        &self,
        user: &User,
        provider_name: &str,
        provider_user_id: &str,
        plaintext_seed: &[u8],
        new_wrapping: &NewUserSeedWrapping,
    ) -> Result<(), Error> {
        let auth_binding =
            self.oauth_auth_binding_for_user(user, provider_name, provider_user_id)?;
        let decrypted_seed = decrypt_seed_v1(
            &self.enclave_key,
            &new_wrapping.seed_enc,
            user.uuid,
            user.project_id,
            CredentialKind::OAuth,
            &auth_binding,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        if decrypted_seed != plaintext_seed {
            return Err(Error::EncryptionError(
                "New OAuth seed wrap verification failed".to_string(),
            ));
        }

        Ok(())
    }

    async fn register_user(&self, mut creds: RegisterCredentials) -> Result<User, Error> {
        let project = self.get_org_project_by_client_id(creds.client_id)?;

        // Normalize and validate email before existence checks and storage.
        if let Some(raw_email) = creds.email {
            let normalized = normalize_signup_email(&raw_email)?;
            creds.email = Some(normalized);
        }

        // First check if user exists - only if email is provided
        if let Some(email) = &creds.email {
            match self.db.get_user_by_email(email.clone(), project.id) {
                Ok(_) => {
                    // User already exists in this project
                    return Err(Error::UserAlreadyExists);
                }
                Err(DBError::UserNotFound) => {
                    // This is what we want - user doesn't exist
                }
                Err(e) => {
                    // Some other database error
                    return Err(Error::DatabaseError(e));
                }
            }
        }

        let password = creds.password;

        // hash off the async worker threads, then encrypt with enclave key
        let permit = acquire_password_hash_permit().await?;
        let password_hash = task::spawn_blocking(move || {
            let _permit = permit;
            generate_hash(password)
        })
        .await?;

        let secret_key = SecretKey::from_slice(&self.enclave_key.clone())
            .map_err(|e| Error::EncryptionError(e.to_string()))?;

        let encrypted_pw = encrypt_with_key(&secret_key, password_hash.as_bytes()).await;

        tracing::debug!("Registering new user");

        // Generate private key for new user
        let user_seed_words = generate_twelve_word_seed(self.aws_credential_manager.clone())
            .await?
            .to_string();

        let new_user =
            NewUser::new(creds.email, Some(encrypted_pw), project.id).with_name_option(creds.name);

        let user = self.create_user_with_password_seed_wrap(
            new_user,
            &password_hash,
            user_seed_words.as_bytes(),
        )?;

        tracing::info!("Registered new user");

        Ok(user)
    }

    async fn verify_user_password(
        &self,
        user: &User,
        user_password: String,
    ) -> Result<Option<VerifiedPasswordSnapshot>, Error> {
        let user_password = zeroize::Zeroizing::new(user_password);
        let Some(password_enc) = user.password_enc.as_ref() else {
            return Ok(None);
        };
        let secret_key = SecretKey::from_slice(&self.enclave_key)
            .map_err(|e| Error::EncryptionError(e.to_string()))?;
        let decrypted_password_bytes = decrypt_with_key(&secret_key, password_enc)
            .map_err(|e| Error::EncryptionError(e.to_string()))?;
        let decrypted_password_hash =
            zeroize::Zeroizing::new(String::from_utf8(decrypted_password_bytes).map_err(|e| {
                let utf8_err = e.utf8_error();
                drop(zeroize::Zeroizing::new(e.into_bytes()));
                Error::EncryptionError(format!("Failed to decode UTF-8: {utf8_err}"))
            })?);

        // Verifying the password is blocking and potentially slow, so run via
        // `spawn_blocking` under the shared password-hash concurrency cap.
        // Move the `Zeroizing` verifier in and back out so no plain `String`
        // copy of the password hash is allocated.
        let permit = acquire_password_hash_permit().await?;
        let (verified, decrypted_password_hash) = task::spawn_blocking(move || {
            let _permit = permit;
            let result = verify_password(user_password.as_str(), &decrypted_password_hash);
            (result, decrypted_password_hash)
        })
        .await?;

        match verified {
            Ok(()) => Ok(Some(VerifiedPasswordSnapshot {
                verifier: decrypted_password_hash,
                password_enc: password_enc.clone(),
            })),
            Err(_) => Ok(None),
        }
    }

    /// Whether the account holds any passkey state: `user_passkeys` rows or
    /// `password_passkey` wraps. Counts only, so it never reads `seed_enc`.
    pub(crate) fn user_has_any_passkey_state(&self, user_id: Uuid) -> Result<bool, Error> {
        let passkey_count = self.db.count_user_passkeys_for_user(user_id)?;
        if passkey_count > 0 {
            return Ok(true);
        }
        let passkey_wrap_count = self.db.count_user_seed_wrappings_for_user_and_kind(
            user_id,
            CredentialKind::PasswordPasskey.as_str(),
        )?;
        Ok(passkey_wrap_count > 0)
    }

    /// Whether the account holds any OAuth state: OAuth connections or
    /// `oauth` wraps. Counts only, so it never reads `seed_enc`.
    pub(crate) fn user_has_any_oauth_state(&self, user_id: Uuid) -> Result<bool, Error> {
        let connection_count = self.db.count_user_oauth_connections_for_user(user_id)?;
        if connection_count > 0 {
            return Ok(true);
        }
        let oauth_wrap_count = self
            .db
            .count_user_seed_wrappings_for_user_and_kind(user_id, CredentialKind::OAuth.as_str())?;
        Ok(oauth_wrap_count > 0)
    }

    /// Inspects an account's passkey 2FA state and enforces the strict 1:1
    /// bijection invariant through the same shared
    /// validator as the in-transaction credential mutations:
    /// - Zero `user_passkeys` and zero `password_passkey` wraps -> `Disabled`.
    /// - Any divergence between `user_passkeys` rows and `password_passkey`
    ///   wraps (standalone password wrap, count, project, lookup hash, or
    ///   version) -> fails closed.
    pub(crate) fn inspect_account_passkey_state(
        &self,
        user: &User,
    ) -> Result<AccountPasskeyState, Error> {
        let passkeys = self.db.get_user_passkeys_for_user(user.uuid)?;
        let passkey_wrap_references = self.db.get_seed_wrap_references_for_user_and_kind(
            user.uuid,
            CredentialKind::PasswordPasskey.as_str(),
        )?;

        if passkeys.is_empty() && passkey_wrap_references.is_empty() {
            return Ok(AccountPasskeyState::Disabled);
        }

        let password_wrap_count = self.db.count_user_seed_wrappings_for_user_and_kind(
            user.uuid,
            CredentialKind::Password.as_str(),
        )?;

        if let Err(divergence) = crate::db::verify_passkey_wrap_bijection(
            user.uuid,
            user.project_id,
            &self.enclave_key,
            &passkeys,
            &passkey_wrap_references,
            password_wrap_count > 0,
        ) {
            error!("Passkey 2FA storage integrity check failed: {divergence:?}");
            return Err(Error::PasskeyStorageIntegrity);
        }

        Ok(AccountPasskeyState::Enabled { passkeys })
    }

    async fn authenticate_user(
        &self,
        user_email: Option<String>,
        user_id: Option<Uuid>,
        user_password: String,
        user_project_id: i32,
    ) -> Result<Option<AuthenticatedUser>, Error> {
        // Ensure at least one identifier is provided
        if user_email.is_none() && user_id.is_none() {
            return Err(Error::AuthenticationError);
        }

        // Try email first if provided, fall back to UUID
        let user = if let Some(email) = user_email {
            self.db.get_user_by_email(email, user_project_id)?
        } else {
            // We can safely unwrap id here because we checked above that at least one exists
            let user = self.db.get_user_by_uuid(user_id.unwrap())?;
            // Verify user belongs to the specified project
            if user.project_id != user_project_id {
                return Err(Error::AuthenticationError);
            }
            user
        };

        // Check if the user is an OAuth-only user
        if user.password_enc.is_none() {
            error!("OAuth-only user attempted password login");
            return Ok(None);
        }

        let Some(snapshot) = self.verify_user_password(&user, user_password).await? else {
            return Ok(None);
        };

        match self.inspect_account_passkey_state(&user)? {
            AccountPasskeyState::Enabled { .. } => Err(Error::Passkey2faRequired),
            AccountPasskeyState::Disabled => {
                let auth_context =
                    self.password_auth_context_for_user(&user, &snapshot.verifier)?;
                self.verify_seed_wrap_for_auth_context(&user, &auth_context)?;
                Ok(Some(AuthenticatedUser { user, auth_context }))
            }
        }
    }

    /// Returns the user's private key, optionally derived using the provided derivation paths.
    ///
    /// # Arguments
    /// * `user` - The authenticated user
    /// * `auth_context` - The signed auth context from the validated user JWT
    /// * `derivation_path` - Optional BIP-32 derivation path
    /// * `seed_phrase_derivation_path` - Optional BIP-85 derivation path to derive a child seed
    ///
    /// # Returns
    /// * `Result<SecretKey, Error>` - The user's private key, potentially derived through
    ///   BIP-85 and/or BIP-32 derivation paths
    async fn get_user_key(
        &self,
        user: &User,
        auth_context: &AuthContext,
        derivation_path: Option<&str>,
        seed_phrase_derivation_path: Option<&str>,
    ) -> Result<SecretKey, Error> {
        let plaintext_seed = self.decrypt_seed_for_auth_context(user, auth_context)?;

        // Ordinary storage access keeps the identical root-only derivation.
        if derivation_path.is_none() && seed_phrase_derivation_path.is_none() {
            return plaintext_user_seed_to_key(&plaintext_seed, None, None);
        }
        let path = derivation_path.map(str::to_owned);
        let seed_path = seed_phrase_derivation_path.map(str::to_owned);
        task::spawn_blocking(move || {
            plaintext_user_seed_to_key(&plaintext_seed, path.as_deref(), seed_path.as_deref())
        })
        .await?
    }

    /// Sign a message with the user's private key, using the specified algorithm
    async fn sign_message(
        &self,
        user: &User,
        auth_context: &AuthContext,
        message_bytes: &[u8],
        algorithm: message_signing::SigningAlgorithm,
        derivation_path: Option<&str>,
        seed_phrase_derivation_path: Option<&str>,
    ) -> Result<message_signing::SignMessageResponse, Error> {
        let user_secret_key = self
            .get_user_key(
                user,
                auth_context,
                derivation_path,
                seed_phrase_derivation_path,
            )
            .await?;

        let result = message_signing::sign_message(&user_secret_key, message_bytes, algorithm);

        if result.is_err() {
            error!("Failed to sign message");
        }

        result
    }

    pub async fn get_aws_credentials(&self) -> Option<AwsCredentials> {
        if let Some(manager) = self.aws_credential_manager.read().await.as_ref() {
            manager.get_credentials().await
        } else {
            None
        }
    }

    pub async fn get_enclave_key(&self) -> Vec<u8> {
        self.enclave_key.clone()
    }

    async fn create_password_reset_request(
        &self,
        email: String,
        hashed_secret: String,
        project_id: i32,
    ) -> Result<String, Error> {
        let alphanumeric_code = generate_alphanumeric_code();

        // Check if the user exists
        match self.db.get_user_by_email(email.clone(), project_id) {
            Ok(user) => {
                // Only password-backed users can use the password reset flow. OAuth-only
                // users recover by signing in with their linked OAuth provider.
                if user.get_email().is_some() && user.password_enc.is_some() {
                    // User exists, proceed with the actual reset request
                    let reset_code_mac = password_reset_code_mac(
                        &self.enclave_key,
                        project_id,
                        user.uuid,
                        &alphanumeric_code,
                    )
                    .map_err(|e| Error::EncryptionError(e.to_string()))?;

                    let new_request = NewPasswordResetRequest::new(
                        user.uuid,
                        hashed_secret,
                        reset_code_mac.to_vec(),
                        24, // 24 hours expiration
                    );

                    self.db.create_password_reset_request(new_request)?;

                    // Send the actual email in the background to the stored
                    // account address rather than raw caller input.
                    let app_state = self.clone();
                    let user_email = user.email.clone().unwrap_or_else(|| email.clone());
                    let code = alphanumeric_code.clone();
                    tokio::spawn(async move {
                        if let Err(e) =
                            send_password_reset_email(&app_state, project_id, user_email, code)
                                .await
                        {
                            error!("Failed to send password reset email: {:?}", e);
                        }
                    });
                }
            }
            Err(DBError::UserNotFound) => {
                // User doesn't exist, but we don't want to reveal this information
                // So we'll just log it and return as if everything was successful
                debug!("Password reset requested for nonexistent user");
            }
            Err(e) => {
                // For other errors, we should still log them but not expose them to the user
                error!("Error during password reset request: {:?}", e);
            }
        }

        // Always return the generated code, even if we didn't actually create a request
        Ok(alphanumeric_code)
    }

    /// Admits one confirmation attempt against the reset request that
    /// `hashed_secret` belongs to.
    ///
    /// Only a request created with a secret can be completed with it, so a
    /// submission whose secret matches none of the account's requests is not a
    /// guess at anything and is refused uncounted. Each one that does match is
    /// charged to that request's budget before its code is examined. Whoever
    /// started a request holds its secret; nobody else can spend its attempts.
    fn admit_password_reset_attempt(
        attempts: &web::rate_limit::Limiter,
        account: Uuid,
        secret_matches_a_request: bool,
        hashed_secret: &str,
    ) -> Result<(), Error> {
        if !secret_matches_a_request {
            return Err(Error::InvalidPasswordResetRequest);
        }
        attempts
            .check(web::rate_limit::Key::scoped(
                account,
                &[hashed_secret.as_bytes()],
            ))
            .map_err(Error::RateLimited)
    }

    /// Verifies an existing password reset proof without consuming it.
    ///
    /// The same proof check shared by the legacy destructive confirm route and
    /// the v2 options route: the alphanumeric code must MAC to an active,
    /// unexpired reset request for the addressed user, and the client reset
    /// secret must match the stored hash. Valid proofs spend no guess budget
    /// and leave the request unchanged. Failed proofs charge only a budget
    /// belonging to the submitted account and client secret.
    fn verify_password_reset_proof(
        &self,
        email: String,
        alphanumeric_code: String,
        plaintext_secret: String,
        project_id: i32,
    ) -> Result<(User, PasswordResetRequest), Error> {
        let user = self.db.get_user_by_email(email, project_id)?;

        // Only password-backed email users enter the reset proof flow.
        if user.get_email().is_none() || user.password_enc.is_none() {
            return Err(Error::UserNotFound);
        }

        let hashed_plaintext = generate_reset_hash(plaintext_secret);
        if !self
            .db
            .password_reset_request_exists_for_secret(user.uuid, &hashed_plaintext)?
        {
            return Err(Error::InvalidPasswordResetRequest);
        }
        let attempt_key = web::rate_limit::Key::scoped(user.uuid, &[hashed_plaintext.as_bytes()]);
        let attempts = &self.rate_limits.password_reset_attempt;
        attempts
            .check_available(attempt_key)
            .map_err(Error::RateLimited)?;

        // MAC the provided alphanumeric code for lookup, bound to this user/project.
        let alphanumeric_code = normalize_password_reset_code(&alphanumeric_code);
        let reset_code_mac =
            password_reset_code_mac(&self.enclave_key, project_id, user.uuid, &alphanumeric_code)
                .map_err(|e| Error::EncryptionError(e.to_string()))?;

        let reset_request = self
            .db
            .get_password_reset_request_by_user_id_and_code(user.uuid, reset_code_mac.to_vec())?;
        let failure = match reset_request {
            Some(request) if request.is_expired() => Error::PasswordResetExpired,
            Some(request) => {
                if hashed_plaintext
                    .as_bytes()
                    .ct_eq(request.hashed_secret.as_bytes())
                    .into()
                {
                    return Ok((user, request));
                }
                Error::InvalidPasswordResetSecret
            }
            None => Error::InvalidPasswordResetRequest,
        };
        attempts.check(attempt_key).map_err(Error::RateLimited)?;
        Err(failure)
    }

    async fn confirm_password_reset(
        &self,
        email: String,
        alphanumeric_code: String,
        plaintext_secret: String,
        new_password: String,
        project_id: i32,
    ) -> Result<AuthContext, Error> {
        let (user, reset_request) = self.verify_password_reset_proof(
            email,
            alphanumeric_code,
            plaintext_secret,
            project_id,
        )?;

        let user_seed_words = generate_twelve_word_seed(self.aws_credential_manager.clone())
            .await?
            .to_string();
        let (password_hash, encrypted_password) =
            self.encrypt_user_password_verifier(new_password).await?;
        let new_wrapping = self.new_password_seed_wrapping_for_user(
            &user,
            &password_hash,
            user_seed_words.as_bytes(),
        )?;
        self.verify_new_password_seed_wrapping_for_user(
            &user,
            &password_hash,
            user_seed_words.as_bytes(),
            &new_wrapping,
        )?;

        let new_auth_context = self.password_auth_context_for_user(&user, &password_hash)?;

        let deployment = self.app_mode.to_string();
        let removed_passkeys = self.db.complete_destructive_password_reset(
            &user,
            &reset_request,
            encrypted_password,
            new_wrapping,
            &deployment,
            &self.enclave_key,
        )?;

        // Send confirmation email in the background
        let app_state = self.clone();
        let user_email = user.email.clone();
        tokio::spawn(async move {
            if let Err(e) = send_password_reset_confirmation_email(
                &app_state,
                project_id,
                user_email.expect("We checked email had to exist above"),
                PasswordResetRecovery::Removed {
                    passkeys_removed: removed_passkeys > 0,
                },
            )
            .await
            {
                error!("Failed to send password reset confirmation email: {:?}", e);
            }
        });

        Ok(new_auth_context)
    }

    /// Seed-preserving recovery reset completion (V2): opens the enrolled seed
    /// with the submitted recovery code and installs a new password credential
    /// over that same seed, consuming the selected reset request without
    /// touching the recovery wrap or any seed-key-encrypted data.
    ///
    /// `mode` decides the fate of enrolled passkeys: `Preserve` re-wraps each
    /// one under the new password and reports that a fresh passkey sign-in is
    /// required, while `RecoverPasskeys` deletes them and seals a standalone
    /// password wrap. Only a password-only account receives tokens.
    /// Failure contract:
    /// - A malformed or checksum-invalid code is rejected before any database
    ///   work; the reset request stays usable.
    /// - A well-formed code that fails to open the wrap consumes exactly the
    ///   selected reset request (one recovery-code guess per emailed code)
    ///   and fails closed; nothing else changes.
    /// - A commit-time race (concurrent completion, password change,
    ///   disablement, or rotation) fails the whole completion without writing
    ///   anything.
    async fn complete_preserving_password_reset_v2(
        &self,
        user: &User,
        reset_request: &PasswordResetRequest,
        recovery_code_input: &str,
        new_password: String,
        mode: RecoveryResetMode,
        allow_tokenless_completion: bool,
    ) -> Result<PasswordResetV2Outcome, Error> {
        // Reject malformed input before any database work; the reset request
        // remains usable for a corrected or destructive attempt.
        let recovery_code = RecoveryCode::parse(recovery_code_input).map_err(|e| {
            debug!("Recovery code rejected as malformed: {}", e);
            Error::InvalidRecoveryCode
        })?;

        let has_passkeys = self.user_has_any_passkey_state(user.uuid)?;
        if matches!(mode, RecoveryResetMode::RecoverPasskeys) && !has_passkeys {
            return Err(Error::AuthenticationError);
        }
        // Refuse a client that cannot handle a tokenless outcome before the
        // recovery code is tried, so a wrong code cannot burn its reset
        // request either. The transaction repeats this under the user lock.
        if has_passkeys && !allow_tokenless_completion {
            return Err(Error::PasskeyResetUpgradeRequired);
        }

        let recovery_wrap = self
            .db
            .get_recovery_wrap(user.uuid)
            .map_err(Error::from)?
            .ok_or(Error::RecoveryNotEnrolled)?;

        if recovery_wrap.wrapping_version != SEED_WRAP_VERSION_V1 {
            return Err(Error::RecoveryNotEnrolled);
        }

        // Open the stored wrap with a recovery-secret auth binding through
        // the same `decrypt_seed_v1` envelope path that sealed it. The AEAD
        // tag is the only correctness check for the submitted code.
        let recovery_auth_binding = compute_recovery_auth_binding(
            &self.enclave_key,
            user.project_id,
            user.uuid,
            recovery_code.secret_bytes(),
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;
        let plaintext_seed = match decrypt_seed_v1(
            &self.enclave_key,
            &recovery_wrap.seed_enc,
            user.uuid,
            user.project_id,
            CredentialKind::Recovery,
            &recovery_auth_binding,
        ) {
            Ok(seed) => zeroize::Zeroizing::new(seed),
            Err(_) => {
                // Anti-brute-force: a well-formed code that fails AEAD burns
                // only the selected reset request. Nothing else changes.
                self.db
                    .consume_selected_password_reset_request(user, reset_request)
                    .map_err(Error::from)?;
                return Err(Error::AuthenticationError);
            }
        };

        // The opened seed must be a valid mnemonic before any mutation: an
        // inconsistent wrap must not fall through to a reseed.
        plaintext_user_seed_to_mnemonic(&plaintext_seed).map_err(|e| {
            error!("Recovery wrap opened to an invalid seed: {:?}", e);
            Error::EncryptionError("Recovery wrap did not contain a valid seed".to_string())
        })?;

        let (password_hash, encrypted_password) =
            self.encrypt_user_password_verifier(new_password).await?;

        let (wrapping, outcome) = match mode {
            RecoveryResetMode::Preserve if has_passkeys => (
                RecoveryResetWrapping::PreservePasskeys {
                    seed: &plaintext_seed,
                    new_verifier: &password_hash,
                },
                PasswordResetV2Outcome::PasskeyLoginRequired,
            ),
            RecoveryResetMode::Preserve => (
                RecoveryResetWrapping::Password(self.new_password_seed_wrapping_for_user(
                    user,
                    &password_hash,
                    &plaintext_seed,
                )?),
                PasswordResetV2Outcome::Password(
                    self.password_auth_context_for_user(user, &password_hash)?,
                ),
            ),
            RecoveryResetMode::RecoverPasskeys => (
                RecoveryResetWrapping::RecoverPasskeys {
                    seed: &plaintext_seed,
                    new_wrapping: self.new_password_seed_wrapping_for_user(
                        user,
                        &password_hash,
                        &plaintext_seed,
                    )?,
                },
                PasswordResetV2Outcome::PasskeysRecovered,
            ),
        };

        let deployment = self.app_mode.to_string();
        self.db
            .complete_preserving_password_reset(
                user,
                reset_request,
                &recovery_wrap,
                encrypted_password,
                wrapping,
                allow_tokenless_completion,
                &deployment,
                &self.enclave_key,
            )
            .map_err(|e| match e {
                DBError::TokenlessResetNotAllowed => Error::PasskeyResetUpgradeRequired,
                e => Error::from(e),
            })?;

        if let PasswordResetV2Outcome::Password(new_auth_context) = &outcome {
            self.verify_seed_wrap_for_auth_context(user, new_auth_context)?;
        }

        // Send confirmation email in the background
        let app_state = self.clone();
        let project_id = user.project_id;
        let user_email = user.email.clone();
        let passkeys_removed = matches!(outcome, PasswordResetV2Outcome::PasskeysRecovered);
        tokio::spawn(async move {
            if let Err(e) = send_password_reset_confirmation_email(
                &app_state,
                project_id,
                user_email.expect("Preserving reset proof verified the email exists"),
                PasswordResetRecovery::Used { passkeys_removed },
            )
            .await
            {
                error!("Failed to send password reset confirmation email: {:?}", e);
            }
        });

        Ok(outcome)
    }

    pub async fn create_platform_password_reset_request(
        &self,
        email: String,
        hashed_secret: String,
    ) -> Result<String, Error> {
        let alphanumeric_code = generate_alphanumeric_code();
        // The public response is the same for every address, including when
        // the account's issuance budget is exhausted.
        let Some(user) = self.db.get_platform_user_by_email(&email)? else {
            debug!("Password reset requested for nonexistent platform user");
            return Ok(alphanumeric_code);
        };
        if user.password_enc.is_none()
            || !web::platform::is_owner_or_local(self, user.uuid)?
            || self
                .rate_limits
                .platform_password_reset_request
                .check(user.uuid)
                .is_err()
        {
            return Ok(alphanumeric_code);
        }

        let secret_key = SecretKey::from_slice(&self.enclave_key)
            .map_err(|e| Error::EncryptionError(e.to_string()))?;
        let encrypted_code = encrypt_key_deterministic(&secret_key, alphanumeric_code.as_bytes());
        let new_request =
            NewPlatformPasswordResetRequest::new(user.uuid, hashed_secret, encrypted_code, 24)
                .map_err(DBError::from)?;
        self.db
            .create_platform_password_reset_request(new_request)?;

        // Lookup is case-insensitive. Deliver only to the stored address.
        let app_state = self.clone();
        let code = alphanumeric_code.clone();
        spawn(async move {
            if send_platform_password_reset_email(
                &app_state,
                app_state.resend_api_key.clone(),
                user.email,
                code,
            )
            .await
            .is_err()
            {
                error!("Failed to send platform password reset email");
            }
        });
        Ok(alphanumeric_code)
    }

    pub async fn confirm_platform_password_reset(
        &self,
        email: String,
        alphanumeric_code: String,
        plaintext_secret: String,
        new_password: String,
    ) -> Result<(), Error> {
        web::password_policy::validate_password(&new_password)
            .map_err(|_| Error::InvalidPasswordResetRequest)?;
        let platform_user = self
            .db
            .get_platform_user_by_email(&email)?
            .ok_or(Error::InvalidPasswordResetRequest)?;
        if platform_user.password_enc.is_none()
            || !web::platform::is_owner_or_local(self, platform_user.uuid)?
        {
            return Err(Error::InvalidPasswordResetRequest);
        }

        let hashed_plaintext = generate_reset_hash(plaintext_secret);
        Self::admit_password_reset_attempt(
            &self.rate_limits.platform_password_reset_attempt,
            platform_user.uuid,
            self.db
                .platform_password_reset_request_is_active_for_secret(
                    platform_user.uuid,
                    &hashed_plaintext,
                )?,
            &hashed_plaintext,
        )?;

        // Deterministically encrypt the provided alphanumeric code for lookup
        let secret_key = SecretKey::from_slice(&self.enclave_key)
            .map_err(|e| Error::EncryptionError(e.to_string()))?;
        let alphanumeric_code = normalize_password_reset_code(&alphanumeric_code);
        let encrypted_code = encrypt_key_deterministic(&secret_key, alphanumeric_code.as_bytes());

        let reset_request = self
            .db
            .get_platform_password_reset_request_by_user_id_and_code(
                platform_user.uuid,
                encrypted_code,
            )?;

        let reset_request = reset_request.ok_or(Error::InvalidPasswordResetRequest)?;
        if reset_request.is_expired() {
            return Err(Error::PasswordResetExpired);
        }
        if !bool::from(
            hashed_plaintext
                .as_bytes()
                .ct_eq(reset_request.hashed_secret.as_bytes()),
        ) {
            return Err(Error::InvalidPasswordResetSecret);
        }
        let permit = acquire_password_hash_permit().await?;
        let password_hash = task::spawn_blocking(move || {
            let _permit = permit;
            password_auth::generate_hash(new_password)
        })
        .await?;
        let encrypted_password = encrypt_with_key(&secret_key, password_hash.as_bytes()).await;
        if !self.db.complete_platform_password_reset(
            &platform_user,
            &reset_request,
            encrypted_password,
            self.hosted.map(|maple| maple.org_id),
        )? {
            return Err(Error::InvalidPasswordResetRequest);
        }

        let app_state = self.clone();
        spawn(async move {
            if send_platform_password_reset_confirmation_email(
                &app_state,
                app_state.resend_api_key.clone(),
                platform_user.email,
            )
            .await
            .is_err()
            {
                error!("Failed to send platform password reset confirmation email");
            }
        });
        Ok(())
    }

    async fn update_user_password_and_seed_wrap(
        &self,
        user: &User,
        auth_context: &AuthContext,
        new_password: String,
    ) -> Result<AuthContext, Error> {
        let expected_password_enc = user
            .password_enc
            .as_deref()
            .ok_or(Error::AuthenticationError)?;
        let plaintext_seed = self.decrypt_seed_for_auth_context(user, auth_context)?;
        let (password_hash, encrypted_password) =
            self.encrypt_user_password_verifier(new_password).await?;
        let new_wrapping =
            self.new_password_seed_wrapping_for_user(user, &password_hash, &plaintext_seed)?;
        let new_auth_context = self.password_auth_context_for_user(user, &password_hash)?;

        let deployment = self.app_mode.to_string();
        self.db.update_user_password_and_seed_wrap(
            user,
            expected_password_enc,
            encrypted_password,
            new_wrapping,
            &deployment,
            &self.enclave_key,
        )?;
        self.verify_seed_wrap_for_auth_context(user, &new_auth_context)?;

        Ok(new_auth_context)
    }

    async fn encrypt_user_password_verifier(
        &self,
        new_password: String,
    ) -> Result<(zeroize::Zeroizing<String>, Vec<u8>), Error> {
        let new_password = zeroize::Zeroizing::new(new_password);
        let permit = acquire_password_hash_permit().await?;
        let password_hash = task::spawn_blocking(move || {
            let _permit = permit;
            zeroize::Zeroizing::new(password_auth::generate_hash(new_password.as_str()))
        })
        .await?;
        let secret_key = SecretKey::from_slice(&self.enclave_key)
            .map_err(|e| Error::EncryptionError(e.to_string()))?;
        let encrypted_password = encrypt_with_key(&secret_key, password_hash.as_bytes()).await;
        Ok((password_hash, encrypted_password))
    }

    pub async fn update_platform_user_password(
        &self,
        user: &PlatformUser,
        new_password: String,
    ) -> Result<(), Error> {
        // Hash the new password off Tokio worker threads
        let permit = acquire_password_hash_permit().await?;
        let password_hash = task::spawn_blocking(move || {
            let _permit = permit;
            password_auth::generate_hash(new_password)
        })
        .await?;

        // Encrypt the hashed password
        let secret_key = SecretKey::from_slice(&self.enclave_key)
            .map_err(|e| Error::EncryptionError(e.to_string()))?;
        let encrypted_password = encrypt_with_key(&secret_key, password_hash.as_bytes()).await;

        // Update the platform user's password
        self.db
            .update_platform_user_password(user, encrypted_password)
            .map_err(Error::from)
    }

    pub async fn create_account_deletion_request(
        &self,
        user_id: Uuid,
        hashed_secret: String,
        project_id: i32,
    ) -> Result<(), Error> {
        // Generate a random UUID for the confirmation code
        let confirmation_code = Uuid::new_v4();

        // Check if the user exists
        match self.db.get_user_by_uuid(user_id) {
            Ok(user) => {
                // Only proceed if user belongs to the project
                if user.project_id != project_id {
                    return Err(Error::UserNotFound);
                }

                // Guest accounts have no email address to deliver a confirmation
                // code to, so avoid inserting unusable orphan deletion requests.
                let Some(user_email) = user.email.clone() else {
                    debug!("Skipping account deletion email request for guest account");
                    return Ok(());
                };

                // User exists, proceed with the actual deletion request
                let secret_key = SecretKey::from_slice(&self.enclave_key)
                    .map_err(|e| Error::EncryptionError(e.to_string()))?;
                let encrypted_code =
                    encrypt_key_deterministic(&secret_key, confirmation_code.as_bytes());

                let new_request = NewAccountDeletionRequest::new(
                    user.uuid,
                    project_id,
                    hashed_secret,
                    encrypted_code,
                    24, // 24 hours expiration
                );

                self.db.create_account_deletion_request(new_request)?;

                // Send the account deletion email in the background
                let app_state = self.clone();
                let code = confirmation_code.to_string();
                tokio::spawn(async move {
                    if let Err(e) =
                        send_account_deletion_email(&app_state, project_id, user_email, code).await
                    {
                        error!("Failed to send account deletion email: {:?}", e);
                    }
                });
            }
            Err(DBError::UserNotFound) => {
                // User doesn't exist, but we don't want to reveal this information
                // So we'll just log it and return as if everything was successful
                debug!("Account deletion requested for missing account");
            }
            Err(e) => {
                // For other errors, we should still log them but not expose them to the user
                error!("Error during account deletion request: {:?}", e);
            }
        }

        // Return Ok regardless of whether we actually created a request
        // The confirmation code is only delivered via email
        Ok(())
    }

    pub async fn confirm_account_deletion(
        &self,
        user_id: Uuid,
        confirmation_code: String,
        plaintext_secret: String,
    ) -> Result<(), Error> {
        let user = self.db.get_user_by_uuid(user_id)?;

        // Parse the confirmation code UUID from string
        let confirmation_code_uuid = match Uuid::parse_str(&confirmation_code) {
            Ok(uuid) => uuid,
            Err(_) => return Err(Error::InvalidAccountDeletionRequest),
        };

        // Deterministically encrypt the provided confirmation code for lookup
        let secret_key = SecretKey::from_slice(&self.enclave_key)
            .map_err(|e| Error::EncryptionError(e.to_string()))?;
        let encrypted_code =
            encrypt_key_deterministic(&secret_key, confirmation_code_uuid.as_bytes());

        let deletion_request = self
            .db
            .get_account_deletion_request_by_user_id_and_code(user.uuid, encrypted_code)?;

        if let Some(deletion_request) = deletion_request {
            // Since we're filtering by expiration_time at the database level,
            // this check serves as an additional validation and converts
            // the model-specific error to an application-level error
            if let Err(AccountDeletionError::RequestExpired) = deletion_request.is_expired() {
                warn!("Account deletion request expired");
                return Err(Error::AccountDeletionExpired);
            }

            // Hash the plaintext secret again for comparison
            let hashed_plaintext = generate_reset_hash(plaintext_secret.clone());

            // Compare the hashed values using constant-time comparison
            if hashed_plaintext
                .as_bytes()
                .ct_eq(deletion_request.hashed_secret.as_bytes())
                .into()
            {
                // Billing is a synchronous prerequisite. Failure leaves the user
                // and confirmation unchanged so the user can cancel manually/retry.
                // Billing owns provider mapping, already-cancelled, and no-plan logic.
                if let Some(billing) = &self.billing_client {
                    if let Err(error) = billing.prepare_account_deletion(user_id).await {
                        warn!(reason = %error, "Billing cleanup blocked account deletion");
                        return Err(Error::BillingCleanupUnavailable);
                    }
                }
                self.db.mark_and_delete_user(&user, &deletion_request)?;

                // Send confirmation email in the background if the user has an email
                if let Some(email) = user.email.clone() {
                    let app_state = self.clone();
                    let project_id = user.project_id;
                    tokio::spawn(async move {
                        if let Err(e) =
                            send_account_deletion_confirmation_email(&app_state, project_id, email)
                                .await
                        {
                            error!(
                                "Failed to send account deletion confirmation email: {:?}",
                                e
                            );
                        }
                    });
                }

                Ok(())
            } else {
                warn!("Secret verification failed");
                Err(Error::InvalidAccountDeletionSecret)
            }
        } else {
            Err(Error::InvalidAccountDeletionRequest)
        }
    }

    async fn authenticate_platform_user(
        &self,
        email: &str,
        password: String,
    ) -> Result<Option<PlatformUser>, Error> {
        let Some(platform_user) = self
            .db
            .get_platform_user_by_email(email)?
            .filter(|user| user.password_enc.is_some())
        else {
            // Hosted login has a single bounded admission budget. Make a
            // missing verifier cost the same hash work as a bad password.
            if self.app_mode != AppMode::Local {
                let permit = acquire_password_hash_permit().await?;
                task::spawn_blocking(move || {
                    let _permit = permit;
                    let _ = password_auth::generate_hash(password);
                })
                .await?;
            }
            return Ok(None);
        };

        let secret_key = SecretKey::from_slice(&self.enclave_key.clone())
            .map_err(|e| Error::EncryptionError(e.to_string()))?;

        let decrypted_password_bytes =
            decrypt_with_key(&secret_key, platform_user.password_enc.as_ref().unwrap())
                .map_err(|e| Error::EncryptionError(e.to_string()))?;

        let decrypted_password_hash = String::from_utf8(decrypted_password_bytes)
            .map_err(|e| Error::EncryptionError(format!("Failed to decode UTF-8: {}", e)))?;

        // Verifying the password is blocking and potentially slow, so we'll do so via
        // `spawn_blocking` under the shared password-hash concurrency cap.
        let permit = acquire_password_hash_permit().await?;
        let res = task::spawn_blocking(move || {
            let _permit = permit;
            verify_password(password, &decrypted_password_hash)
        })
        .await?;

        match res {
            Ok(_) => Ok(Some(platform_user)),
            Err(_) => Ok(None),
        }
    }

    pub async fn get_project_secret(
        &self,
        project_id: i32,
        key_name: &str,
    ) -> Result<Option<String>, Error> {
        // Get the encrypted secret
        let secret = match self
            .db
            .get_org_project_secret_by_key_name_and_project(key_name, project_id)?
        {
            Some(s) => s,
            None => return Ok(None),
        };

        // Decrypt the secret using the enclave key
        let secret_key = SecretKey::from_slice(&self.enclave_key)
            .map_err(|e| Error::EncryptionError(e.to_string()))?;

        let decrypted_bytes = decrypt_with_key(&secret_key, &secret.secret_enc)
            .map_err(|e| Error::EncryptionError(e.to_string()))?;

        // Always return base64 encoded bytes
        Ok(Some(general_purpose::STANDARD.encode(&decrypted_bytes)))
    }

    pub async fn get_project_resend_api_key(
        &self,
        project_id: i32,
    ) -> Result<Option<String>, Error> {
        // Get the project's Resend API key
        self.get_project_secret(project_id, PROJECT_RESEND_API_KEY)
            .await
    }
}

/// Length of emailed password reset codes.
const ALPHANUMERIC_CODE_LEN: usize = 32;

fn generate_alphanumeric_code() -> String {
    const CHARSET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";

    let random_bytes: [u8; ALPHANUMERIC_CODE_LEN] = generate_random();

    random_bytes
        .iter()
        .map(|&b| CHARSET[b as usize % CHARSET.len()] as char)
        .collect()
}

/// Canonical form of a submitted password reset code, applied before lookup.
///
/// Issued codes are uppercase ASCII alphanumerics and lookup is by exact
/// value, so a code retyped in lowercase or pasted with stray whitespace
/// would otherwise miss and spend a guess. Normalizing here makes every
/// client lenient the same way. It is only valid while issued codes contain
/// neither lowercase letters nor whitespace.
fn normalize_password_reset_code(code: &str) -> String {
    code.chars()
        .filter(|c| !c.is_whitespace())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

#[cfg(test)]
mod alphanumeric_code_tests {
    use super::*;

    #[test]
    fn alphanumeric_code_is_32_uppercase_alphanumeric_characters() {
        let code = generate_alphanumeric_code();
        assert_eq!(code.len(), ALPHANUMERIC_CODE_LEN);
        assert!(code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()));
        assert_ne!(code, generate_alphanumeric_code());
    }

    #[test]
    fn normalization_leaves_issued_codes_unchanged() {
        let issued = generate_alphanumeric_code();
        assert_eq!(normalize_password_reset_code(&issued), issued);
        // Codes issued before the move to 32 characters stay valid for 24 hours.
        assert_eq!(normalize_password_reset_code("OABCDE12"), "OABCDE12");
    }

    #[test]
    fn normalization_ignores_case_and_whitespace() {
        for submitted in [
            "oabcde12",
            "OaBcDe12",
            " OABCDE12 ",
            "OABC DE12",
            "oabc\nde12\t",
            "\u{a0}OABC\u{2003}DE12\r\n",
        ] {
            assert_eq!(normalize_password_reset_code(submitted), "OABCDE12");
        }
    }

    #[test]
    fn normalization_keeps_other_characters_for_the_lookup_to_reject() {
        assert_eq!(normalize_password_reset_code("oabc-de12"), "OABC-DE12");
        assert_eq!(normalize_password_reset_code("\u{e9}abc"), "\u{e9}ABC");
        assert_eq!(normalize_password_reset_code(" \n"), "");
    }
}

async fn get_secret(key_name: &str) -> Result<String, Error> {
    let cid = crate::aws_credentials::PARENT_CID;
    let port = crate::aws_credentials::CREDENTIAL_REQUESTER_PORT;

    let sock_addr = VsockAddr::new(cid, port);
    let mut stream = VsockStream::connect(&sock_addr)?;
    crate::aws_credentials::set_vsock_timeouts(&stream, Duration::from_secs(30))?;

    let request = EnclaveRequest {
        request_type: "SecretsManager".to_string(),
        key_name: Some(key_name.to_string()),
    };
    let request_json = serde_json::to_string(&request)?;
    stream.write_all(request_json.as_bytes())?;

    let response = crate::aws_credentials::read_vsock_response_string_limited(
        &mut stream,
        crate::aws_credentials::MAX_VSOCK_RESPONSE_BYTES,
    )?;

    let parent_response: ParentResponse = serde_json::from_str(&response)?;
    if parent_response.response_type == "secret" {
        let secret_json: Value =
            serde_json::from_str(parent_response.response_value.as_str().unwrap())?;

        // Assuming the secret is always a JSON object with a single key-value pair
        if let Some((_, value)) = secret_json.as_object().and_then(|obj| obj.iter().next()) {
            Ok(value.as_str().unwrap_or_default().to_string())
        } else {
            Err(Error::SecretParsingError)
        }
    } else {
        Err(Error::AuthenticationError)
    }
}

fn decode_decrypted_url(
    bytes: Vec<u8>,
    allowed_schemes: &[&str],
    error_message: &'static str,
) -> Result<String, Error> {
    let invalid_url = || Error::EncryptionError(error_message.to_string());
    let value = String::from_utf8(bytes).map_err(|_| invalid_url())?;
    let parsed = url::Url::parse(&value).map_err(|_| invalid_url())?;
    if parsed.host().is_none() || !allowed_schemes.contains(&parsed.scheme()) {
        return Err(invalid_url());
    }
    Ok(value)
}

fn expected_billing_host(app_mode: &AppMode) -> Option<&'static str> {
    match app_mode {
        AppMode::Prod => Some("billing.opensecret.cloud"),
        AppMode::Dev => Some("billing-dev.opensecret.cloud"),
        _ => None,
    }
}

fn expected_os_flags_host(app_mode: &AppMode) -> Option<&'static str> {
    match app_mode {
        AppMode::Prod => Some("flags.opensecret.cloud"),
        AppMode::Dev => Some("flags-dev.opensecret.cloud"),
        _ => None,
    }
}

fn expected_sqs_host(app_mode: &AppMode) -> Option<&'static str> {
    match app_mode {
        AppMode::Prod | AppMode::Dev => Some("sqs.us-east-2.amazonaws.com"),
        _ => None,
    }
}

/// Validates a decrypted enclave service URL without echoing its contents on
/// error. Hosted Dev/Prod modes pin each service to its exact `https://` host
/// (matching the enclave's `/etc/hosts` allowlist), blocking parent-host URL
/// substitution to loopback or arbitrary origins.
fn decode_hosted_service_url(
    bytes: Vec<u8>,
    expected_host: Option<&str>,
    error_message: &'static str,
) -> Result<String, Error> {
    let invalid_url = || Error::EncryptionError(error_message.to_string());
    let value = String::from_utf8(bytes).map_err(|_| invalid_url())?;
    if value.trim() != value || value.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(invalid_url());
    }
    let parsed = url::Url::parse(&value).map_err(|_| invalid_url())?;
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.port().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(invalid_url());
    }
    let host = parsed.host_str().ok_or_else(invalid_url)?;
    if let Some(expected) = expected_host {
        if !host.eq_ignore_ascii_case(expected) {
            return Err(invalid_url());
        }
    }
    Ok(value)
}

#[cfg(test)]
mod decrypted_url_tests {
    use super::*;

    #[test]
    fn accepts_supported_configuration_urls() {
        for database in [
            "postgres://user:password@db.example.test/app",
            "postgresql://user:password@db.example.test/app",
        ] {
            assert_eq!(
                decode_decrypted_url(
                    database.as_bytes().to_vec(),
                    &["postgres", "postgresql"],
                    "Invalid database URL",
                )
                .unwrap(),
                database
            );
        }

        let queue = "https://sqs.example.test/queue";
        assert_eq!(
            decode_decrypted_url(
                queue.as_bytes().to_vec(),
                &["http", "https"],
                "Invalid SQS queue URL",
            )
            .unwrap(),
            queue
        );
    }

    #[test]
    fn rejects_invalid_configuration_urls_without_echoing_them() {
        for (schemes, message, malformed_url) in [
            (
                &["postgres", "postgresql"][..],
                "Invalid database URL",
                &b"postgres://fixture-secret .example.test/app"[..],
            ),
            (
                &["http", "https"][..],
                "Invalid SQS queue URL",
                &b"https://fixture-secret .example.test/queue"[..],
            ),
        ] {
            for bytes in [b"fixture-secret-\xff".to_vec(), malformed_url.to_vec()] {
                let error = decode_decrypted_url(bytes, schemes, message).unwrap_err();
                assert_eq!(error.to_string(), format!("Encryption error: {message}"));
                assert_eq!(
                    format!("{error:?}"),
                    format!("EncryptionError({message:?})")
                );
            }
        }
    }

    #[test]
    fn hosted_service_url_validation_pins_exact_https_hosts_without_echoing() {
        assert_eq!(
            decode_hosted_service_url(
                b"https://billing.opensecret.cloud".to_vec(),
                expected_billing_host(&AppMode::Prod),
                "Invalid billing server URL",
            )
            .unwrap(),
            "https://billing.opensecret.cloud"
        );
        assert_eq!(
            decode_hosted_service_url(
                b"https://billing-dev.opensecret.cloud/".to_vec(),
                expected_billing_host(&AppMode::Dev),
                "Invalid billing server URL",
            )
            .unwrap(),
            "https://billing-dev.opensecret.cloud/"
        );
        assert_eq!(
            decode_hosted_service_url(
                b"https://flags.opensecret.cloud".to_vec(),
                expected_os_flags_host(&AppMode::Prod),
                "Invalid os-flags base URL",
            )
            .unwrap(),
            "https://flags.opensecret.cloud"
        );
        assert_eq!(
            decode_hosted_service_url(
                b"https://sqs.us-east-2.amazonaws.com/123456789012/maple-events".to_vec(),
                expected_sqs_host(&AppMode::Prod),
                "Invalid SQS queue URL",
            )
            .unwrap(),
            "https://sqs.us-east-2.amazonaws.com/123456789012/maple-events"
        );

        for rejected in [
            "http://billing.opensecret.cloud",
            "http://127.0.0.1:8080",
            "https://billing-dev.opensecret.cloud",
            "https://billing.opensecret.cloud:8443",
            "https://billing.opensecret.cloud@evil.example",
            "https://billing.opensecret.cloud?secret=1",
            "https://billing.opensecret.cloud#frag",
            "https://billing.opensecret.cloud\n",
        ] {
            let err = decode_hosted_service_url(
                rejected.as_bytes().to_vec(),
                expected_billing_host(&AppMode::Prod),
                "Invalid billing server URL",
            )
            .unwrap_err();
            assert_eq!(
                err.to_string(),
                "Encryption error: Invalid billing server URL"
            );
        }
    }

    #[test]
    fn hosted_sqs_url_validation_rejects_wrong_region_and_http_in_hosted_modes() {
        let valid_sqs = "https://sqs.us-east-2.amazonaws.com/123456789012/maple-events";
        for mode in [AppMode::Dev, AppMode::Prod] {
            assert_eq!(
                decode_hosted_service_url(
                    valid_sqs.as_bytes().to_vec(),
                    expected_sqs_host(&mode),
                    "Invalid SQS queue URL",
                )
                .unwrap(),
                valid_sqs
            );

            for rejected in [
                "https://sqs.us-west-2.amazonaws.com/123456789012/queue",
                "http://sqs.us-east-2.amazonaws.com/123456789012/maple-events",
                "https://sqs.us-east-2.amazonaws.com:8443/123456789012/maple-events",
                "https://sqs.us-east-2.amazonaws.com@evil.example/123456789012/queue",
            ] {
                let err = decode_hosted_service_url(
                    rejected.as_bytes().to_vec(),
                    expected_sqs_host(&mode),
                    "Invalid SQS queue URL",
                )
                .unwrap_err();
                assert_eq!(err.to_string(), "Encryption error: Invalid SQS queue URL");
                assert_eq!(
                    format!("{err:?}"),
                    "EncryptionError(\"Invalid SQS queue URL\")"
                );
            }
        }
    }
}

async fn get_or_create_enclave_key(
    app_mode: &AppMode,
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<GenKeyResult, Error> {
    let creds = aws_credential_manager
        .read()
        .await
        .clone()
        .expect("non-local mode should have creds")
        .get_credentials()
        .await
        .expect("non-local mode should have creds");

    let aws_kms_key_id = get_kms_key_id(app_mode);

    // Check if the key has been initialized before
    let existing_key = db.get_enclave_secret_by_key(ENCLAVE_KEY_NAME)?;

    resolve_enclave_key_material(
        existing_key.as_ref().map(|secret| secret.value.as_slice()),
        |encrypted_key| {
            let base64_encrypted_key = general_purpose::STANDARD.encode(encrypted_key);
            decrypt_with_kms(
                &creds.region,
                &creds.access_key_id,
                &creds.secret_access_key,
                &creds.token,
                &base64_encrypted_key,
            )
            .map_err(|e| Error::EncryptionError(e.to_string()))
        },
        || {
            create_new_encryption_key(
                &creds.region,
                &creds.access_key_id,
                &creds.secret_access_key,
                &creds.token,
                &aws_kms_key_id,
            )
            .map_err(|e| Error::EncryptionError(e.to_string()))
        },
        |encrypted_key| {
            let new_secret =
                NewEnclaveSecret::new(ENCLAVE_KEY_NAME.to_string(), encrypted_key.to_vec());
            db.create_enclave_secret(new_secret)?;
            Ok(())
        },
    )
}

fn resolve_enclave_key_material<Decrypt, Generate, Persist>(
    existing_encrypted_key: Option<&[u8]>,
    decrypt_existing: Decrypt,
    generate_new: Generate,
    persist_new: Persist,
) -> Result<GenKeyResult, Error>
where
    Decrypt: FnOnce(&[u8]) -> Result<Vec<u8>, Error>,
    Generate: FnOnce() -> Result<GenKeyResult, Error>,
    Persist: FnOnce(&[u8]) -> Result<(), Error>,
{
    if let Some(encrypted_key) = existing_encrypted_key {
        let key = decrypt_existing(encrypted_key)?;
        validate_aes_256_key_length(&key).map_err(|e| Error::EncryptionError(e.to_string()))?;

        return Ok(GenKeyResult {
            key,
            encrypted_key: encrypted_key.to_vec(),
        });
    }

    let key_result = generate_new()?;
    validate_aes_256_key_length(&key_result.key)
        .map_err(|e| Error::EncryptionError(e.to_string()))?;
    persist_new(&key_result.encrypted_key)?;
    Ok(key_result)
}

#[cfg(test)]
mod enclave_key_compatibility_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn existing_enclave_key_is_decrypted_without_generation_or_write() {
        let encrypted_key = vec![3u8; 48];
        let decrypt_calls = Cell::new(0);
        let generate_calls = Cell::new(0);
        let persist_calls = Cell::new(0);

        let result = resolve_enclave_key_material(
            Some(&encrypted_key),
            |stored| {
                decrypt_calls.set(decrypt_calls.get() + 1);
                assert_eq!(stored, encrypted_key);
                Ok(vec![7u8; 32])
            },
            || {
                generate_calls.set(generate_calls.get() + 1);
                Err(Error::EncryptionError(
                    "generation must not run for an existing key".to_string(),
                ))
            },
            |_| {
                persist_calls.set(persist_calls.get() + 1);
                Err(Error::EncryptionError(
                    "persistence must not run for an existing key".to_string(),
                ))
            },
        )
        .unwrap();

        assert_eq!(result.key, vec![7u8; 32]);
        assert_eq!(result.encrypted_key, encrypted_key);
        assert_eq!(decrypt_calls.get(), 1);
        assert_eq!(generate_calls.get(), 0);
        assert_eq!(persist_calls.get(), 0);
    }

    #[test]
    fn existing_enclave_key_decrypt_failure_fails_before_generation_or_write() {
        let encrypted_key = vec![3u8; 48];
        let generate_calls = Cell::new(0);
        let persist_calls = Cell::new(0);

        let result = resolve_enclave_key_material(
            Some(&encrypted_key),
            |_| {
                Err(Error::EncryptionError(
                    "synthetic decrypt failure".to_string(),
                ))
            },
            || {
                generate_calls.set(generate_calls.get() + 1);
                Err(Error::EncryptionError(
                    "generation must not follow a decrypt failure".to_string(),
                ))
            },
            |_| {
                persist_calls.set(persist_calls.get() + 1);
                Ok(())
            },
        );

        assert!(result.is_err());
        assert_eq!(generate_calls.get(), 0);
        assert_eq!(persist_calls.get(), 0);
    }

    #[test]
    fn invalid_existing_enclave_key_length_fails_before_write() {
        let encrypted_key = vec![3u8; 48];
        let persist_calls = Cell::new(0);

        let result = resolve_enclave_key_material(
            Some(&encrypted_key),
            |_| Ok(vec![7u8; 31]),
            || {
                Err(Error::EncryptionError(
                    "generation must not run for an existing key".to_string(),
                ))
            },
            |_| {
                persist_calls.set(persist_calls.get() + 1);
                Ok(())
            },
        );

        assert!(result.is_err());
        assert_eq!(persist_calls.get(), 0);
    }

    #[test]
    fn new_enclave_key_is_written_only_after_successful_generation() {
        let persist_calls = Cell::new(0);
        let expected_encrypted_key = vec![3u8; 48];

        let result = resolve_enclave_key_material(
            None,
            |_| {
                Err(Error::EncryptionError(
                    "decrypt must not run without an existing key".to_string(),
                ))
            },
            || {
                Ok(GenKeyResult {
                    key: vec![7u8; 32],
                    encrypted_key: expected_encrypted_key.clone(),
                })
            },
            |encrypted_key| {
                persist_calls.set(persist_calls.get() + 1);
                assert_eq!(encrypted_key, expected_encrypted_key);
                Ok(())
            },
        )
        .unwrap();

        assert_eq!(result.key, vec![7u8; 32]);
        assert_eq!(result.encrypted_key, expected_encrypted_key);
        assert_eq!(persist_calls.get(), 1);
    }

    #[test]
    fn failed_new_enclave_key_generation_does_not_write() {
        let persist_calls = Cell::new(0);

        let result = resolve_enclave_key_material(
            None,
            |_| {
                Err(Error::EncryptionError(
                    "decrypt must not run without an existing key".to_string(),
                ))
            },
            || {
                Err(Error::EncryptionError(
                    "synthetic generation failure".to_string(),
                ))
            },
            |_| {
                persist_calls.set(persist_calls.get() + 1);
                Ok(())
            },
        );

        assert!(result.is_err());
        assert_eq!(persist_calls.get(), 0);
    }
}

async fn retrieve_openai_api_key(
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<String, Error> {
    let creds = aws_credential_manager
        .read()
        .await
        .clone()
        .expect("non-local mode should have creds")
        .get_credentials()
        .await
        .expect("non-local mode should have creds");

    // check if the key already exists in the db
    let existing_key = db.get_enclave_secret_by_key(OPENAI_API_KEY_NAME)?;

    if let Some(ref encrypted_key) = existing_key {
        // Convert the stored bytes back to base64
        let base64_encrypted_key = general_purpose::STANDARD.encode(&encrypted_key.value);

        debug!("trying to decrypt base64 encrypted api key");

        // Decrypt the existing key
        let decrypted_bytes = decrypt_with_kms(
            &creds.region,
            &creds.access_key_id,
            &creds.secret_access_key,
            &creds.token,
            &base64_encrypted_key,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        // Convert the decrypted bytes to a UTF-8 string
        String::from_utf8(decrypted_bytes)
            .map_err(|e| Error::EncryptionError(format!("Failed to decode UTF-8: {}", e)))
    } else {
        Err(Error::EncryptionError(
            "OpenAI API key not found in the database".to_string(),
        ))
    }
}

async fn get_or_create_jwt_secret(
    app_mode: &AppMode,
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
    enclave_key: &[u8],
) -> Result<Vec<u8>, Error> {
    match app_mode {
        AppMode::Local => {
            // For local mode, use environment variable
            Ok(std::env::var("JWT_SECRET")
                .expect("JWT_SECRET must be set in local mode")
                .into_bytes())
        }
        _ => {
            // Check if JWT secret exists in enclave_secrets
            if let Some(encrypted_jwt_secret) = db.get_enclave_secret_by_key(JWT_SECRET_KEY_NAME)? {
                // Decrypt existing JWT secret
                let secret_key = SecretKey::from_slice(enclave_key)
                    .map_err(|e| Error::EncryptionError(e.to_string()))?;
                decrypt_with_key(&secret_key, &encrypted_jwt_secret.value)
                    .map_err(|e| Error::EncryptionError(e.to_string()))
            } else {
                // Generate new JWT secret
                let jwt_secret = jwt::generate_jwt_secret(aws_credential_manager.clone()).await?;

                // Encrypt and store the new JWT secret
                let secret_key = SecretKey::from_slice(enclave_key)
                    .map_err(|e| Error::EncryptionError(e.to_string()))?;
                let encrypted_jwt_secret = encrypt_with_key(&secret_key, &jwt_secret).await;

                let new_secret =
                    NewEnclaveSecret::new(JWT_SECRET_KEY_NAME.to_string(), encrypted_jwt_secret);
                db.create_enclave_secret(new_secret)?;

                Ok(jwt_secret)
            }
        }
    }
}

fn get_kms_key_id(app_mode: &AppMode) -> String {
    match app_mode {
        AppMode::Prod => "alias/open-secret-prod-enclave".to_string(),
        AppMode::Preview => "alias/open-secret-preview1-enclave".to_string(),
        AppMode::Dev => "alias/open-secret-dev-enclave".to_string(),
        AppMode::Custom(env_name) => format!("alias/open-secret-{}-enclave", env_name),
        AppMode::Local => unreachable!("shouldn't use kms in local mode"),
    }
}

fn is_default_openai_domain(domain: &str) -> bool {
    proxy_config::is_openai_api_base(domain)
}

fn default_os_flags_base_url(app_mode: &AppMode) -> String {
    match app_mode {
        AppMode::Prod => "https://flags.opensecret.cloud".to_string(),
        _ => "https://flags-dev.opensecret.cloud".to_string(),
    }
}

async fn retrieve_resend_api_key(
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<Option<String>, Error> {
    let creds = aws_credential_manager
        .read()
        .await
        .clone()
        .expect("non-local mode should have creds")
        .get_credentials()
        .await
        .expect("non-local mode should have creds");

    // check if the key already exists in the db
    let existing_key = db.get_enclave_secret_by_key(RESEND_API_KEY_NAME)?;

    if let Some(ref encrypted_key) = existing_key {
        // Convert the stored bytes back to base64
        let base64_encrypted_key = general_purpose::STANDARD.encode(&encrypted_key.value);

        debug!("trying to decrypt base64 encrypted Resend API key");

        // Decrypt the existing key
        let decrypted_bytes = decrypt_with_kms(
            &creds.region,
            &creds.access_key_id,
            &creds.secret_access_key,
            &creds.token,
            &base64_encrypted_key,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        // Convert the decrypted bytes to a UTF-8 string
        String::from_utf8(decrypted_bytes)
            .map_err(|e| Error::EncryptionError(format!("Failed to decode UTF-8: {}", e)))
            .map(Some)
    } else {
        tracing::info!("Resend API key not found in the database");
        Ok(None)
    }
}

pub fn generate_reset_hash(password: String) -> String {
    let mut hasher = Sha256::new();
    hasher.update(password.as_bytes());
    format!("{:x}", hasher.finalize())
}

async fn retrieve_billing_api_key(
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<Option<String>, Error> {
    let creds = aws_credential_manager
        .read()
        .await
        .clone()
        .expect("non-local mode should have creds")
        .get_credentials()
        .await
        .expect("non-local mode should have creds");

    // check if the key already exists in the db
    let existing_key = db.get_enclave_secret_by_key(BILLING_API_KEY_NAME)?;

    if let Some(ref encrypted_key) = existing_key {
        // Convert the stored bytes back to base64
        let base64_encrypted_key = general_purpose::STANDARD.encode(&encrypted_key.value);

        debug!("trying to decrypt base64 encrypted billing API key");

        // Decrypt the existing key
        let decrypted_bytes = decrypt_with_kms(
            &creds.region,
            &creds.access_key_id,
            &creds.secret_access_key,
            &creds.token,
            &base64_encrypted_key,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        // Convert the decrypted bytes to a UTF-8 string
        String::from_utf8(decrypted_bytes)
            .map_err(|e| Error::EncryptionError(format!("Failed to decode UTF-8: {}", e)))
            .map(Some)
    } else {
        tracing::info!("Billing API key not found in the database");
        Ok(None)
    }
}

async fn retrieve_billing_server_url(
    app_mode: &AppMode,
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<Option<String>, Error> {
    let creds = aws_credential_manager
        .read()
        .await
        .clone()
        .expect("non-local mode should have creds")
        .get_credentials()
        .await
        .expect("non-local mode should have creds");

    // check if the url already exists in the db
    let existing_url = db.get_enclave_secret_by_key(BILLING_SERVER_URL_NAME)?;

    if let Some(ref encrypted_url) = existing_url {
        // Convert the stored bytes back to base64
        let base64_encrypted_url = general_purpose::STANDARD.encode(&encrypted_url.value);

        debug!("trying to decrypt base64 encrypted billing server URL");

        // Decrypt the existing url
        let decrypted_bytes = decrypt_with_kms(
            &creds.region,
            &creds.access_key_id,
            &creds.secret_access_key,
            &creds.token,
            &base64_encrypted_url,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        decode_hosted_service_url(
            decrypted_bytes,
            expected_billing_host(app_mode),
            "Invalid billing server URL",
        )
        .map(Some)
    } else {
        tracing::info!("Billing server URL not found in the database");
        Ok(None)
    }
}

async fn retrieve_os_flags_api_key(
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<Option<String>, Error> {
    let creds = aws_credential_manager
        .read()
        .await
        .clone()
        .expect("non-local mode should have creds")
        .get_credentials()
        .await
        .expect("non-local mode should have creds");

    let existing_key = db.get_enclave_secret_by_key(OS_FLAGS_API_KEY_NAME)?;

    if let Some(ref encrypted_key) = existing_key {
        let base64_encrypted_key = general_purpose::STANDARD.encode(&encrypted_key.value);

        debug!("trying to decrypt base64 encrypted os-flags API key");

        let decrypted_bytes = decrypt_with_kms(
            &creds.region,
            &creds.access_key_id,
            &creds.secret_access_key,
            &creds.token,
            &base64_encrypted_key,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        String::from_utf8(decrypted_bytes)
            .map_err(|e| Error::EncryptionError(format!("Failed to decode UTF-8: {}", e)))
            .map(Some)
    } else {
        tracing::info!("os-flags API key not found in the database");
        Ok(None)
    }
}

async fn retrieve_os_flags_base_url(
    app_mode: &AppMode,
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<Option<String>, Error> {
    let creds = aws_credential_manager
        .read()
        .await
        .clone()
        .expect("non-local mode should have creds")
        .get_credentials()
        .await
        .expect("non-local mode should have creds");

    let existing_url = db.get_enclave_secret_by_key(OS_FLAGS_BASE_URL_NAME)?;

    if let Some(ref encrypted_url) = existing_url {
        let base64_encrypted_url = general_purpose::STANDARD.encode(&encrypted_url.value);

        debug!("trying to decrypt base64 encrypted os-flags base URL");

        let decrypted_bytes = decrypt_with_kms(
            &creds.region,
            &creds.access_key_id,
            &creds.secret_access_key,
            &creds.token,
            &base64_encrypted_url,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        decode_hosted_service_url(
            decrypted_bytes,
            expected_os_flags_host(app_mode),
            "Invalid os-flags base URL",
        )
        .map(Some)
    } else {
        tracing::info!("os-flags base URL not found in the database");
        Ok(None)
    }
}

async fn retrieve_kagi_api_key(
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<Option<String>, Error> {
    let creds = aws_credential_manager
        .read()
        .await
        .clone()
        .expect("non-local mode should have creds")
        .get_credentials()
        .await
        .expect("non-local mode should have creds");

    let existing_key = db.get_enclave_secret_by_key(KAGI_API_KEY_NAME)?;

    if let Some(ref encrypted_key) = existing_key {
        let base64_encrypted_key = general_purpose::STANDARD.encode(&encrypted_key.value);

        debug!("trying to decrypt base64 encrypted Kagi API key");

        let decrypted_bytes = decrypt_with_kms(
            &creds.region,
            &creds.access_key_id,
            &creds.secret_access_key,
            &creds.token,
            &base64_encrypted_key,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        String::from_utf8(decrypted_bytes)
            .map_err(|e| Error::EncryptionError(format!("Failed to decode UTF-8: {}", e)))
            .map(Some)
    } else {
        tracing::info!("Kagi API key not found in the database");
        Ok(None)
    }
}

async fn retrieve_exa_api_key(
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
    db: Arc<dyn DBConnection + Send + Sync>,
) -> Result<Option<String>, Error> {
    let creds = aws_credential_manager
        .read()
        .await
        .clone()
        .expect("non-local mode should have creds")
        .get_credentials()
        .await
        .expect("non-local mode should have creds");

    let existing_key = db.get_enclave_secret_by_key(EXA_API_KEY_NAME)?;

    if let Some(ref encrypted_key) = existing_key {
        let base64_encrypted_key = general_purpose::STANDARD.encode(&encrypted_key.value);

        debug!("trying to decrypt base64 encrypted Exa API key");

        let decrypted_bytes = decrypt_with_kms(
            &creds.region,
            &creds.access_key_id,
            &creds.secret_access_key,
            &creds.token,
            &base64_encrypted_key,
        )
        .map_err(|e| Error::EncryptionError(e.to_string()))?;

        String::from_utf8(decrypted_bytes)
            .map_err(|e| Error::EncryptionError(format!("Failed to decode UTF-8: {}", e)))
            .map(Some)
    } else {
        tracing::info!("Exa API key not found in the database");
        Ok(None)
    }
}

/// The application routers. They are reachable only inside a Transport V2
/// envelope: every route parses a body the gateway already decrypted and
/// authenticates with the credential the envelope carried.
fn application_routes(app_state: Arc<AppState>) -> Router<()> {
    protected_routes(app_state.clone())
        .merge(passkey_routes(app_state.clone()))
        .merge(
            web::remote::user_only_router(app_state.clone())
                .route_layer(from_fn_with_state(app_state.clone(), require_internal)),
        )
        .route_layer(from_fn_with_state(app_state.clone(), validate_jwt))
        .merge(
            protected_host_safe_routes(app_state.clone()).route_layer(from_fn_with_state(
                app_state.clone(),
                validate_user_or_managed_host_jwt,
            )),
        )
        .merge(web::remote::host_safe_router(app_state.clone()))
        .merge(recovery_router(app_state.clone()))
        .merge(login_routes(app_state.clone()))
        .merge(
            openai_routes(app_state.clone())
                .route_layer(from_fn_with_state(app_state.clone(), require_internal))
                .route_layer(from_fn_with_state(app_state.clone(), validate_openai_auth)),
        )
        .merge(
            openai_models_routes(app_state.clone()).route_layer(from_fn_with_state(
                app_state.clone(),
                validate_optional_openai_auth,
            )),
        )
        .merge(
            system_one_routes(app_state.clone())
                .route_layer(from_fn(reject_managed_work_host))
                .route_layer(from_fn_with_state(app_state.clone(), require_internal))
                .route_layer(from_fn_with_state(app_state.clone(), validate_openai_auth)),
        )
        .merge(
            responses_routes(app_state.clone())
                .route_layer(from_fn_with_state(app_state.clone(), require_internal))
                .route_layer(from_fn_with_state(app_state.clone(), validate_jwt)),
        )
        .merge(
            web_routes(app_state.clone())
                .route_layer(from_fn_with_state(app_state.clone(), require_internal))
                .route_layer(from_fn_with_state(
                    app_state.clone(),
                    validate_user_or_managed_host_jwt,
                )),
        )
        .merge(
            conversations_routes(app_state.clone())
                .route_layer(from_fn_with_state(app_state.clone(), validate_jwt)),
        )
        .merge(
            conversation_projects_routes(app_state.clone())
                .route_layer(from_fn_with_state(app_state.clone(), validate_jwt)),
        )
        .merge(
            instructions_routes(app_state.clone())
                .route_layer(from_fn_with_state(app_state.clone(), validate_jwt)),
        )
        .merge(oauth_routes(app_state.clone()))
        .merge(platform_login_routes(app_state.clone()))
        .merge(
            platform_routes(app_state.clone())
                .route_layer(from_fn_with_state(app_state.clone(), validate_platform_jwt)),
        )
}

/// Everything a client reaches through the Transport V2 gateway.
fn transport_v2_application(app_state: Arc<AppState>) -> Router<()> {
    application_routes(app_state.clone())
        .merge(health_routes())
        .merge(native_handoff_routes(app_state.clone()))
        .merge(managed_host_routes(app_state))
        .layer(from_fn(add_error_contract_header))
}

/// The listener's plaintext surface: liveness, the public attestation
/// document, the relay fleet's service-credential admission check, and the
/// Transport V2 endpoints. Application routes are deliberately absent.
fn public_routes(
    app_state: Arc<AppState>,
    transport_v2_gateway: &transport_v2::gateway::TransportV2Gateway,
) -> Router<()> {
    health_routes()
        .merge(attestation_routes::router(app_state.clone()))
        .merge(web::remote::relay::router(app_state))
        .merge(transport_v2_gateway.router())
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    dotenvy::dotenv().ok();
    http_client::install_crypto_provider().map_err(|_| Error::CryptoProvider)?;

    let app_mode = std::env::var("APP_MODE")
        .map_err(|_| Error::BuilderError("APP_MODE is required".into()))?
        .parse::<AppMode>()
        .map_err(|_| Error::BuilderError("Invalid APP_MODE".into()))?;
    hosted::check_mode(&app_mode)?;

    init_tracing(&app_mode)?;
    info!(app_mode = %app_mode, "OpenSecret logging initialized");
    debug!("Starting application");

    let aws_credential_manager = if app_mode != AppMode::Local {
        Arc::new(RwLock::new(Some(AwsCredentialManager::new())))
    } else {
        Arc::new(RwLock::new(None))
    };

    if app_mode != AppMode::Local {
        // Wait for initial credentials with a timeout
        let timeout = Duration::from_secs(60); // 1 minute timeout
        match tokio::time::timeout(
            timeout,
            aws_credential_manager
                .read()
                .await
                .as_ref()
                .expect("non-local mode should have creds")
                .wait_for_credentials(),
        )
        .await
        {
            Ok(_) => {
                tracing::info!("Initial AWS credentials fetched successfully");
                encrypt::init_enclave_rng_from_nsm()
                    .await
                    .map_err(|e| Error::EncryptionError(e.to_string()))?;
                encrypt::seed_enclave_rng_from_kms(&aws_credential_manager).await;
            }
            Err(_) => {
                tracing::error!("Timed out waiting for initial AWS credentials");
                return Err(Error::AwsCredentialError(AwsCredentialError::Timeout));
            }
        }

        let manager = aws_credential_manager
            .read()
            .await
            .as_ref()
            .expect("non-local mode should have creds")
            .clone();

        // Spawn a task to refresh AWS credentials
        let refresh_manager = manager.clone();
        tokio::spawn(async move {
            let refresh_interval = Duration::from_secs(15 * 60); // 15 minutes
            let retry_interval = Duration::from_secs(5); // 5 seconds

            loop {
                tracing::info!("Refreshing AWS credentials");

                let fetch_res = refresh_manager.fetch_credentials().await;

                match fetch_res {
                    Ok(_creds) => {
                        tracing::info!("AWS credentials refreshed successfully");
                        tokio::time::sleep(refresh_interval).await;
                    }
                    Err(e) => {
                        tracing::error!("Failed to refresh AWS credentials: {:?}", e);
                        tracing::info!("Retrying in 5 seconds...");
                        tokio::time::sleep(retry_interval).await;
                    }
                }
            }
        });
    }

    let pg_url = if app_mode != AppMode::Local {
        // Fetch database URL from Secrets Manager using the new AwsCredentialManager
        let secret_name = match app_mode {
            AppMode::Prod => "opensecret_prod_database_url",
            AppMode::Preview => "opensecret_preview1_database_url",
            AppMode::Dev => "opensecret_dev_database_url",
            AppMode::Custom(ref env_name) => {
                let name = format!("opensecret_{}_database_url", env_name);
                Box::leak(name.into_boxed_str())
            }
            AppMode::Local => unreachable!("just checked"),
        };
        match get_secret(secret_name).await {
            Ok(encrypted_url) => {
                let creds = aws_credential_manager
                    .read()
                    .await
                    .clone()
                    .expect("non-local mode should have creds")
                    .get_credentials()
                    .await
                    .expect("should have just waited for credentials");

                let url_vec = decrypt_with_kms(
                    &creds.region,
                    &creds.access_key_id,
                    &creds.secret_access_key,
                    &creds.token,
                    &encrypted_url,
                )
                .map_err(|e| {
                    tracing::error!("Failed to decrypt database URL: {:?}", e);
                    Error::EncryptionError(e.to_string())
                })?;

                decode_decrypted_url(url_vec, &["postgres", "postgresql"], "Invalid database URL")?
            }
            Err(e) => {
                tracing::error!(
                    "Failed to retrieve database URL from Secrets Manager: {:?}",
                    e
                );
                return Err(e);
            }
        }
    } else {
        std::env::var("DATABASE_URL").expect("DATABASE_URL must be set")
    };

    let db = setup_db(pg_url);

    // enclave secret retrieval
    let enclave_key = if app_mode != AppMode::Local {
        let enclave_key =
            get_or_create_enclave_key(&app_mode, aws_credential_manager.clone(), db.clone())
                .await?;
        enclave_key.key
    } else {
        let enclave_key =
            std::env::var("ENCLAVE_SECRET_MOCK").expect("needs ENCLAVE_SECRET_MOCK in local mode");
        let enclave_key: [u8; 32] = hex::decode(enclave_key)
            .unwrap()
            .try_into()
            .expect("ENCLAVE_SECRET_MOCK must be 32 bytes");
        enclave_key.to_vec()
    };

    let openai_api_base =
        env::var("OPENAI_API_BASE").unwrap_or_else(|_| "https://api.openai.com".to_string());

    let openai_api_key = if is_default_openai_domain(&openai_api_base) {
        if app_mode != AppMode::Local {
            Some(
                retrieve_openai_api_key(aws_credential_manager.clone(), db.clone())
                    .await
                    .expect("OpenAI API key should be retrieved correctly"),
            )
        } else {
            Some(
                std::env::var("OPENAI_API_KEY")
                    .expect("OPENAI_API_KEY must be set for OpenAI domain"),
            )
        }
    } else {
        None // No API key needed if not using OpenAI's domain
    };

    // Tinfoil is a hard runtime requirement for OpenSecret. In local mode the
    // managed workspace symlinks the shared key into this gitignored path.
    let tinfoil_api_key = match env::var("TINFOIL_API_KEY") {
        Ok(key) if !key.trim().is_empty() => key.trim().to_string(),
        _ if app_mode == AppMode::Local => std::fs::read_to_string(
            ".local/secrets/tinfoil_api_key",
        )
        .map(|key| key.trim().to_string())
        .map_err(|error| {
            Error::BuilderError(format!(
                "TINFOIL_API_KEY is required (or write .local/secrets/tinfoil_api_key in local mode): {error}"
            ))
        })?,
        _ => {
            return Err(Error::BuilderError(
                "TINFOIL_API_KEY is required".to_string(),
            ))
        }
    };
    if tinfoil_api_key.is_empty() {
        return Err(Error::BuilderError(
            "TINFOIL_API_KEY must not be empty".to_string(),
        ));
    }

    let jwt_secret = get_or_create_jwt_secret(
        &app_mode,
        aws_credential_manager.clone(),
        db.clone(),
        &enclave_key,
    )
    .await?;

    let resend_api_key = if app_mode != AppMode::Local {
        retrieve_resend_api_key(aws_credential_manager.clone(), db.clone()).await?
    } else {
        optional_env("RESEND_API_KEY")
    };

    let sqs_queue_maple_events_url = if app_mode != AppMode::Local {
        // Get from database if in enclave mode
        if let Some(ref encrypted_url) =
            db.get_enclave_secret_by_key("sqs_queue_maple_events_url")?
        {
            let creds = aws_credential_manager
                .read()
                .await
                .clone()
                .expect("non-local mode should have creds")
                .get_credentials()
                .await
                .expect("should have just waited for credentials");

            // Decrypt the URL
            let url_vec = decrypt_with_kms(
                &creds.region,
                &creds.access_key_id,
                &creds.secret_access_key,
                &creds.token,
                &general_purpose::STANDARD.encode(&encrypted_url.value),
            )
            .map_err(|e| {
                tracing::error!("Failed to decrypt SQS queue URL: {:?}", e);
                Error::EncryptionError(e.to_string())
            })?;

            Some(decode_hosted_service_url(
                url_vec,
                expected_sqs_host(&app_mode),
                "Invalid SQS queue URL",
            )?)
        } else {
            // URL not found in database - this is optional so we'll return None
            None
        }
    } else {
        // In local mode, get from environment variable
        std::env::var("SQS_QUEUE_MAPLE_EVENTS_URL").ok()
    };

    let billing_api_key = if app_mode != AppMode::Local {
        // Get from database if in enclave mode
        retrieve_billing_api_key(aws_credential_manager.clone(), db.clone()).await?
    } else {
        optional_env("BILLING_API_KEY")
    };

    let billing_server_url = if app_mode != AppMode::Local {
        // Get from database if in enclave mode
        retrieve_billing_server_url(&app_mode, aws_credential_manager.clone(), db.clone()).await?
    } else {
        optional_env("BILLING_SERVER_URL")
    };

    let kagi_api_key = if app_mode != AppMode::Local {
        retrieve_kagi_api_key(aws_credential_manager.clone(), db.clone()).await?
    } else {
        optional_env("KAGI_API_KEY")
    };

    let exa_api_key = if app_mode != AppMode::Local {
        retrieve_exa_api_key(aws_credential_manager.clone(), db.clone()).await?
    } else {
        optional_env("EXA_API_KEY")
    };

    let os_flags_api_key = if app_mode != AppMode::Local {
        retrieve_os_flags_api_key(aws_credential_manager.clone(), db.clone()).await?
    } else {
        optional_env("OS_FLAGS_API_KEY")
    };

    let os_flags_base_url = if app_mode != AppMode::Local {
        match retrieve_os_flags_base_url(&app_mode, aws_credential_manager.clone(), db.clone())
            .await?
        {
            Some(url) => Some(url),
            None => {
                let default_url = default_os_flags_base_url(&app_mode);
                tracing::info!(
                    "os-flags base URL not configured; defaulting to {}",
                    default_url
                );
                Some(default_url)
            }
        }
    } else {
        optional_env("OS_FLAGS_BASE_URL")
    };

    let remote_relay_token =
        web::remote::relay::load_token(&app_mode, aws_credential_manager.clone(), db.clone())
            .await?;
    let mut app_state = AppStateBuilder::default()
        .rate_limits(web::rate_limit::RateLimits::from_env().map_err(Error::BuilderError)?)
        .app_mode(app_mode.clone())
        .db(db)
        .enclave_key(enclave_key)
        .aws_credential_manager(aws_credential_manager)
        .openai_api_key(openai_api_key)
        .openai_api_base(openai_api_base)
        .tinfoil_api_key(tinfoil_api_key)
        .maple_inference_api_key(optional_env("MAPLE_INFERENCE_API_KEY"))
        .jwt_secret(jwt_secret)
        .resend_api_key(resend_api_key)
        .sqs_queue_maple_events_url(sqs_queue_maple_events_url)
        .billing_api_key(billing_api_key)
        .billing_server_url(billing_server_url)
        .os_flags_base_url(os_flags_base_url)
        .os_flags_api_key(os_flags_api_key)
        .local_allow_passkey_first_enrollment(resolve_local_passkey_first_enrollment_override(
            &app_mode,
            optional_env("LOCAL_ALLOW_PASSKEY_FIRST_ENROLLMENT").as_deref(),
        ))
        .kagi_api_key(kagi_api_key)
        .exa_api_key(exa_api_key)
        .remote_relay_token(remote_relay_token)
        .build()
        .await?;
    tracing::info!("App state created, app_mode: {:?}", app_mode);

    if app_state.app_mode != AppMode::Local {
        app_state.pin_hosted_settings()?;
    }
    let app_state = Arc::new(app_state);

    if app_state.app_mode == AppMode::Local {
        migrations::run_migrations(
            &app_state,
            optional_env("GITHUB_CLIENT_SECRET"),
            optional_env("GOOGLE_CLIENT_SECRET"),
            optional_env("GITHUB_CLIENT_ID"),
            optional_env("GOOGLE_CLIENT_ID"),
        )
        .await?;
    }

    let cors = CorsLayer::new()
        // allow all method types
        .allow_methods(Any)
        // allow all headers
        .allow_headers(Any)
        // expose the machine-readable recovery contract to browser SDKs
        .expose_headers([
            HeaderName::from_static(ERROR_CONTRACT_HEADER),
            HeaderName::from_static(ERROR_CODE_HEADER),
            HeaderName::from_static(CLIENT_REPLAY_HEADER),
            header::RETRY_AFTER,
        ])
        // allow requests from any origin
        .allow_origin(Any);

    let transport_v2_gateway = transport_v2::gateway::TransportV2Gateway::new(
        app_state.clone(),
        transport_v2_application(app_state.clone()),
    );

    let app = public_routes(app_state.clone(), &transport_v2_gateway)
        .layer(cors)
        .layer(from_fn(add_error_contract_header));

    let bind_addr =
        std::env::var("OPENSECRET_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:3000".to_string());
    let listener = tokio::net::TcpListener::bind(&bind_addr).await.unwrap();

    tracing::info!("Listening on http://{}", bind_addr);

    tokio::select! {
        result = axum::serve(listener, app.into_make_service()) => Ok(result?),
        _ = transport_v2_gateway.run_maintenance() => {
            unreachable!("transport-v2 session maintenance runs until the server stops")
        }
    }
}

#[cfg(test)]
mod auth_hardening_tests {
    use super::*;

    #[test]
    fn normalize_signup_email_trims_lowercases_and_rejects_malformed_inputs() {
        assert_eq!(
            normalize_signup_email("  Alice@Example.COM \t").unwrap(),
            "alice@example.com"
        );
        assert_eq!(
            normalize_signup_email("recovery-123@local.test").unwrap(),
            "recovery-123@local.test"
        );
        assert_eq!(
            normalize_signup_email("user+tag@sub.example.org").unwrap(),
            "user+tag@sub.example.org"
        );

        let too_long = format!("{}@example.com", "a".repeat(245));
        for invalid in [
            "",
            "   ",
            "not-an-email",
            "@example.com",
            "alice@",
            "a b@example.com",
            "alice@example.com\r\nBcc:evil@example.com",
            "alice\0@example.com",
            too_long.as_str(),
        ] {
            assert!(
                matches!(normalize_signup_email(invalid), Err(Error::InvalidEmail)),
                "expected InvalidEmail for {invalid:?}"
            );
        }
    }

    #[tokio::test]
    async fn verify_dummy_password_runs_on_blocking_pool_without_error() {
        verify_dummy_password("wrong-password-123".to_string())
            .await
            .expect("dummy password verification should complete cleanly");
    }

    #[tokio::test]
    async fn password_hash_permit_returns_busy_when_saturated_and_recovers_on_drop() {
        let sem = Arc::new(tokio::sync::Semaphore::new(1));
        let held = acquire_password_hash_permit_from(&sem, std::time::Duration::from_millis(50))
            .await
            .expect("first permit should be acquired");
        assert!(matches!(
            acquire_password_hash_permit_from(&sem, std::time::Duration::from_millis(20)).await,
            Err(Error::PasswordHashBusy)
        ));
        drop(held);
        let recovered =
            acquire_password_hash_permit_from(&sem, std::time::Duration::from_millis(50))
                .await
                .expect("permit should become available after previous holder drops");
        drop(recovered);
    }
}
