use crate::auth_sessions::{
    new_user_session_record, parse_host_public_key, validate_device_name, DurableUserSession,
    ManagedHostCapability, ManagedHostContext, ManagedHostPolicy, SessionBinding, SessionCategory,
    MANAGED_HOST_ACCESS_MAX_SECS,
};
use crate::aws_credentials::AwsCredentialManager;
use crate::encrypt::generate_random_bytes_from_enclave;
use crate::models::auth_sessions::NewAuthSessionRow;
use crate::Error;
use std::sync::Arc;

use axum::{
    body::Body,
    extract::{Request, State},
    middleware::Next,
    response::IntoResponse,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Duration, Utc};
use jwt_compact::{alg::Es256k, prelude::*, AlgorithmExt};
use secp256k1::{All, PublicKey, Secp256k1, SecretKey};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use uuid::Uuid;

use crate::db::DBError;
use crate::{ApiError, AppState};
use jsonwebtoken::{
    encode as jwt_encode, Algorithm as JwtAlgorithm, EncodingKey, Header as JwtHeader,
};
use url::Url;

use crate::models::{platform_users::PlatformUser, users::User};
use crate::{
    transport_v2::{
        crypto::SessionId,
        envelope::{Credential, CredentialKind, RequestId},
    },
    web::encryption_middleware::TransportSession,
};

// Audiences of the retired pre-V2 session tokens. Nothing issues or accepts
// them; they stay reserved so a third-party token can never carry one.
const RETIRED_SESSION_AUDIENCES: [&str; 4] =
    ["access", "refresh", "platform_access", "platform_refresh"];

// Every internal audience intentionally exceeds the 50-byte third-party
// audience limit, so no third-party token can carry one.
pub const TRANSPORT_V2_USER_ACCESS: &str = "urn:opensecret:internal:transport-v2:user:access-token";
pub const TRANSPORT_V2_USER_REFRESH: &str =
    "urn:opensecret:internal:transport-v2:user:refresh-token";
pub const TRANSPORT_V2_PLATFORM_ACCESS: &str =
    "urn:opensecret:internal:transport-v2:platform:access-token";
pub const TRANSPORT_V2_PLATFORM_REFRESH: &str =
    "urn:opensecret:internal:transport-v2:platform:refresh-token";
pub const TRANSPORT_V2_NATIVE_HANDOFF: &str =
    "urn:opensecret:internal:transport-v2:user:native-handoff";
pub const TRANSPORT_V2_MANAGED_HOST_ACCESS: &str =
    "urn:opensecret:internal:transport-v2:managed-host:access-token";
pub const TRANSPORT_V2_MANAGED_HOST_REFRESH: &str =
    "urn:opensecret:internal:transport-v2:managed-host:refresh-token";
pub const TRANSPORT_V2_MANAGED_HOST_HANDOFF: &str =
    "urn:opensecret:internal:transport-v2:managed-host:handoff-grant";
const TRANSPORT_V2_ISSUER: &str = "urn:opensecret:transport-v2";
const TRANSPORT_V2_VERSION: u8 = 2;
const TRANSPORT_V2_NATIVE_HANDOFF_TTL: Duration = Duration::minutes(5);
const TRANSPORT_V2_NATIVE_HANDOFF_CLOCK_LEEWAY: Duration = Duration::seconds(30);
pub(crate) const TRANSPORT_V2_NATIVE_HANDOFF_MAX_BYTES: usize = 4 * 1024;

pub const USER_TOKEN_FORMAT_V2: u8 = 2;

#[derive(Debug, Clone)]
pub enum TokenType {
    TransportV2Access,
    TransportV2Refresh,
    ThirdParty { aud: Option<String>, azp: String },
}

#[derive(Clone)]
pub struct NewToken {
    pub token: String,
}

impl std::fmt::Debug for NewToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewToken")
            .field("token", &"[redacted]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct NativeHandoffClaims {
    sub: String,
    iss: String,
    aud: String,
    version: u8,
    kind: String,
    #[serde(rename = "tf")]
    token_format: u8,
    #[serde(rename = "am")]
    auth_method: String,
    #[serde(rename = "pid")]
    project_id: i32,
    #[serde(rename = "ab")]
    auth_binding: String,
    #[serde(rename = "sid")]
    target_session_id: String,
    #[serde(rename = "rid")]
    request_id: String,
    #[serde(rename = "usid", default, skip_serializing_if = "Option::is_none")]
    issuing_user_sid: Option<String>,
}

pub(crate) struct IssuedNativeHandoffGrant {
    pub(crate) grant: String,
    pub(crate) expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ManagedHostHandoffClaims {
    sub: String,
    iss: String,
    aud: String,
    version: u8,
    kind: String,
    #[serde(rename = "jti")]
    grant_id: String,
    #[serde(rename = "usid")]
    issuing_user_sid: String,
    #[serde(rename = "pid")]
    project_id: i32,
    #[serde(rename = "dep")]
    deployment: String,
    #[serde(rename = "tsid")]
    target_session_id: String,
    #[serde(rename = "trid")]
    target_request_id: String,
    #[serde(rename = "hpk")]
    host_public_key: String,
    #[serde(rename = "cat")]
    category: String,
    #[serde(rename = "name", skip_serializing_if = "Option::is_none")]
    device_name: Option<String>,
}

pub(crate) struct IssuedManagedHostHandoffGrant {
    pub(crate) grant: String,
    pub(crate) session_id: Uuid,
    pub(crate) expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ValidatedManagedHostHandoff {
    pub(crate) grant_id: Uuid,
    pub(crate) issuing_user_sid: Uuid,
    pub(crate) user_id: Uuid,
    pub(crate) project_id: i32,
    pub(crate) host_public_key: String,
    pub(crate) device_name: Option<String>,
}

#[derive(Clone)]
pub struct JwtKeys {
    signing_key: SecretKey, // For ES256K
    secp: Secp256k1<All>,
}

impl std::fmt::Debug for JwtKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwtKeys")
            .field("signing_key", &"[redacted]")
            .finish_non_exhaustive()
    }
}

impl JwtKeys {
    pub fn new(secret_bytes: Vec<u8>) -> Result<Self, Error> {
        // check for size before slicing
        if secret_bytes.len() < 32 {
            return Err(Error::EncryptionError(
                "Insufficient key length: must be at least 32 bytes".to_string(),
            ));
        }

        let secp = Secp256k1::new(); // Creates All context
        let signing_key = SecretKey::from_slice(&secret_bytes[..32])
            .map_err(|e| Error::EncryptionError(e.to_string()))?;

        Ok(Self { signing_key, secp })
    }

    pub fn public_key(&self) -> PublicKey {
        PublicKey::from_secret_key(&self.secp, &self.signing_key)
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize, Clone)]
pub struct CustomClaims {
    pub sub: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aud: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub azp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(rename = "tf", skip_serializing_if = "Option::is_none")]
    pub token_format: Option<u8>,
    #[serde(rename = "am", skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
    #[serde(rename = "pid", skip_serializing_if = "Option::is_none")]
    pub project_id: Option<i32>,
    #[serde(rename = "ab", skip_serializing_if = "Option::is_none")]
    pub auth_binding: Option<String>,
    #[serde(rename = "sid", skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(rename = "jti", skip_serializing_if = "Option::is_none")]
    pub token_id: Option<String>,
    #[serde(rename = "cat", skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    #[serde(rename = "hpk", skip_serializing_if = "Option::is_none")]
    pub host_public_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMethod {
    Password,
    OAuth,
}

impl AuthMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthMethod::Password => "password",
            AuthMethod::OAuth => "oauth",
        }
    }

    fn from_str(value: &str) -> Result<Self, ApiError> {
        match value {
            "password" => Ok(AuthMethod::Password),
            "oauth" => Ok(AuthMethod::OAuth),
            _ => Err(ApiError::InvalidJwt),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthContext {
    pub token_format: u8,
    pub method: AuthMethod,
    pub project_id: i32,
    pub auth_binding: [u8; 32],
}

impl AuthContext {
    pub fn new(method: AuthMethod, project_id: i32, auth_binding: [u8; 32]) -> Self {
        Self {
            token_format: USER_TOKEN_FORMAT_V2,
            method,
            project_id,
            auth_binding,
        }
    }

    pub fn apply_to_claims(&self, claims: &mut CustomClaims) {
        claims.token_format = Some(self.token_format);
        claims.auth_method = Some(self.method.as_str().to_string());
        claims.project_id = Some(self.project_id);
        claims.auth_binding = Some(URL_SAFE_NO_PAD.encode(self.auth_binding));
    }

    pub fn from_claims(claims: &CustomClaims) -> Result<Self, ApiError> {
        if claims.token_format != Some(USER_TOKEN_FORMAT_V2) {
            tracing::error!("Missing or invalid user token format");
            return Err(ApiError::InvalidJwt);
        }

        let method = claims
            .auth_method
            .as_deref()
            .ok_or(ApiError::InvalidJwt)
            .and_then(AuthMethod::from_str)?;

        let project_id = claims.project_id.ok_or(ApiError::InvalidJwt)?;

        let auth_binding_claim = claims.auth_binding.as_ref().ok_or(ApiError::InvalidJwt)?;
        let auth_binding_bytes = URL_SAFE_NO_PAD
            .decode(auth_binding_claim)
            .map_err(|_| ApiError::InvalidJwt)?;
        let auth_binding: [u8; 32] = auth_binding_bytes
            .try_into()
            .map_err(|_| ApiError::InvalidJwt)?;

        Ok(Self {
            token_format: USER_TOKEN_FORMAT_V2,
            method,
            project_id,
            auth_binding,
        })
    }
}

impl TokenType {
    pub fn validate_third_party_audience(aud: &str) -> Result<(), ApiError> {
        // Validate third party audience can't use our internal audience types
        const RESERVED_AUDIENCES: [&str; 8] = [
            TRANSPORT_V2_USER_ACCESS,
            TRANSPORT_V2_USER_REFRESH,
            TRANSPORT_V2_PLATFORM_ACCESS,
            TRANSPORT_V2_PLATFORM_REFRESH,
            TRANSPORT_V2_NATIVE_HANDOFF,
            TRANSPORT_V2_MANAGED_HOST_ACCESS,
            TRANSPORT_V2_MANAGED_HOST_REFRESH,
            TRANSPORT_V2_MANAGED_HOST_HANDOFF,
        ];

        // 1. Check for reserved audiences
        if RESERVED_AUDIENCES.contains(&aud) || RETIRED_SESSION_AUDIENCES.contains(&aud) {
            tracing::error!(
                "Third-party tokens cannot use internal audience types: {}",
                aud
            );
            return Err(ApiError::BadRequest);
        }

        // 2. Check length limit (max 50 characters)
        const MAX_AUDIENCE_LENGTH: usize = 50;
        if aud.len() > MAX_AUDIENCE_LENGTH {
            tracing::error!(
                "Audience value exceeds maximum length of {}: {} (length: {})",
                MAX_AUDIENCE_LENGTH,
                aud,
                aud.len()
            );
            return Err(ApiError::BadRequest);
        }

        // 3. Check for null bytes which can cause issues in some systems
        if aud.contains('\0') {
            tracing::error!("Audience contains null bytes which is not allowed");
            return Err(ApiError::BadRequest);
        }

        // 4. Check for character set restrictions - only allow alphanumeric, dots, dashes, colons, and slashes
        // This helps prevent injection attacks while still allowing typical URL characters
        if !aud.chars().all(|c| {
            c.is_alphanumeric()
                || c == '.'
                || c == '-'
                || c == ':'
                || c == '/'
                || c == '_'
                || c == '~'
                || c == '?'
                || c == '&'
                || c == '='
                || c == '+'
                || c == '%'
                || c == '#'
        }) {
            tracing::error!("Audience contains disallowed characters: {}", aud);
            return Err(ApiError::BadRequest);
        }

        // 5. Reject empty audience values
        if aud.is_empty() {
            tracing::error!("Audience value cannot be empty");
            return Err(ApiError::BadRequest);
        }

        // 6. Parse as URI to ensure it's valid if it contains ':'
        if aud.contains(':') {
            Url::parse(aud).map_err(|e| {
                tracing::error!("Invalid audience URI format: {}, error: {:?}", aud, e);
                ApiError::BadRequest
            })?;
        }

        Ok(())
    }
}

impl NewToken {
    /// Attempts to generate a token for third-party authentication using a project-specific JWT key.
    /// Falls back to the default JWT key if no project-specific key exists.
    fn get_third_party_token(
        azp: &str,
        app_state: &AppState,
        header: &Header,
        claims: &Claims<CustomClaims>,
    ) -> Result<String, ApiError> {
        use crate::web::platform::common::THIRD_PARTY_JWT_SECRET;

        // Parse the "azp" value which should be the project client_id
        let project_client_id = Uuid::parse_str(azp).map_err(|e| {
            tracing::error!(
                "Invalid project client_id format in azp: {}, error: {:?}",
                azp,
                e
            );
            ApiError::BadRequest
        })?;

        // Look up the project by client_id (not UUID)
        let project = app_state
            .db
            .get_org_project_by_client_id(project_client_id)
            .map_err(|e| {
                tracing::error!(
                    "Error looking up project with client_id {}: {:?}",
                    project_client_id,
                    e
                );
                match e {
                    DBError::OrgProjectNotFound => ApiError::BadRequest,
                    _ => ApiError::InternalServerError,
                }
            })?;

        // Look up a custom JWT secret for this project
        match app_state
            .db
            .get_org_project_secret_by_key_name_and_project(THIRD_PARTY_JWT_SECRET, project.id)
        {
            Ok(Some(secret)) => {
                // Decrypt the custom JWT secret using the enclave key
                let secret_key =
                    secp256k1::SecretKey::from_slice(&app_state.enclave_key).map_err(|e| {
                        tracing::error!("Failed to create secret key from enclave key: {:?}", e);
                        ApiError::InternalServerError
                    })?;

                let decrypted_key =
                    crate::encrypt::decrypt_with_key(&secret_key, &secret.secret_enc).map_err(
                        |e| {
                            tracing::error!(
                                "Failed to decrypt custom JWT secret for project {}: {:?}",
                                project_client_id,
                                e
                            );
                            ApiError::InternalServerError
                        },
                    )?;

                // For custom secrets, use HS256 algorithm (HMAC with shared secret)
                // This is what third-party services like Supabase expect
                tracing::debug!(
                    "Using custom JWT secret with HS256 for project {}",
                    project_client_id
                );

                // Create HS256 header
                let jwt_header = JwtHeader::new(JwtAlgorithm::HS256);

                // Create encoding key from the decrypted secret
                let encoding_key = EncodingKey::from_secret(&decrypted_key);

                // Encode the token using HS256
                jwt_encode(&jwt_header, claims, &encoding_key).map_err(|e| {
                    tracing::error!("Error creating HS256 token with custom secret: {:?}", e);
                    ApiError::InternalServerError
                })
            }
            Ok(None) => {
                // No custom secret found, use the default key
                tracing::debug!(
                    "No custom JWT secret found for project {}, using default",
                    project_client_id
                );
                let es256k = Es256k::<Sha256>::new(app_state.config.jwt_keys.secp.clone());

                es256k
                    .token(header, claims, &app_state.config.jwt_keys.signing_key)
                    .map_err(|e| {
                        tracing::error!("Error creating token: {:?}", e);
                        ApiError::InternalServerError
                    })
            }
            Err(e) => {
                // Database error looking up the secret
                tracing::error!(
                    "Database error looking up custom JWT secret for project {}: {:?}",
                    project_client_id,
                    e
                );
                Err(ApiError::InternalServerError)
            }
        }
    }

    pub fn new(user: &User, token_type: TokenType, app_state: &AppState) -> Result<Self, ApiError> {
        let (aud, azp, role, duration) = match &token_type {
            TokenType::ThirdParty { aud, azp } => {
                // Validate the audience URL against allowed domains
                if aud.is_some() {
                    TokenType::validate_third_party_audience(aud.as_ref().expect("just checked"))?;
                }

                (
                    aud.clone(),
                    Some(azp.clone()),
                    Some("authenticated".to_string()),
                    Duration::hours(1),
                )
            }
            TokenType::TransportV2Access | TokenType::TransportV2Refresh => {
                tracing::error!("User access/refresh tokens require AuthContext");
                return Err(ApiError::BadRequest);
            }
        };

        let custom_claims = CustomClaims {
            sub: user.get_id().to_string(),
            aud,
            azp,
            role,
            token_format: None,
            auth_method: None,
            project_id: None,
            auth_binding: None,
            session_id: None,
            token_id: None,
            category: None,
            host_public_key: None,
        };

        // Account for clock drift by setting issued_at 1 minute in the past
        let now = Utc::now();
        let iat = now - Duration::minutes(1);
        let exp = iat + duration;

        let mut claims = Claims::new(custom_claims);
        claims.issued_at = Some(iat);
        claims.expiration = Some(exp);
        claims.not_before = Some(iat);

        // Create header with typ field
        let header = Header::empty().with_token_type("JWT");

        // Check if we need to use a custom JWT secret for third-party tokens
        let token_string = if let TokenType::ThirdParty { azp, .. } = &token_type {
            // Try to get the third-party token using project-specific key or fall back to default key
            Self::get_third_party_token(azp, app_state, &header, &claims)?
        } else {
            // For normal user tokens, use the default key
            let es256k = Es256k::<Sha256>::new(app_state.config.jwt_keys.secp.clone());

            es256k
                .token(&header, &claims, &app_state.config.jwt_keys.signing_key)
                .map_err(|e| {
                    tracing::error!("Error creating token: {:?}", e);
                    ApiError::InternalServerError
                })?
        };

        tracing::debug!("Successfully created token");

        Ok(Self {
            token: token_string,
        })
    }

    #[cfg(test)]
    pub fn new_with_auth_context(
        user: &User,
        token_type: TokenType,
        app_state: &AppState,
        auth_context: &AuthContext,
    ) -> Result<Self, ApiError> {
        Self::new_with_auth_context_and_session(
            user,
            token_type,
            app_state,
            auth_context,
            None,
            None,
        )
    }

    pub fn new_with_auth_context_and_session(
        user: &User,
        token_type: TokenType,
        app_state: &AppState,
        auth_context: &AuthContext,
        session_id: Option<Uuid>,
        token_id: Option<Uuid>,
    ) -> Result<Self, ApiError> {
        if user.project_id != auth_context.project_id {
            tracing::error!("User token auth context project does not match user project");
            return Err(ApiError::BadRequest);
        }

        let (aud, duration) = match &token_type {
            TokenType::TransportV2Access => (
                Some(TRANSPORT_V2_USER_ACCESS.to_string()),
                Duration::minutes(app_state.config.access_token_maxage),
            ),
            TokenType::TransportV2Refresh => (
                Some(TRANSPORT_V2_USER_REFRESH.to_string()),
                Duration::days(app_state.config.refresh_token_maxage),
            ),
            TokenType::ThirdParty { .. } => {
                return Err(ApiError::BadRequest);
            }
        };

        let mut custom_claims = CustomClaims {
            sub: user.get_id().to_string(),
            aud,
            azp: None,
            role: None,
            token_format: None,
            auth_method: None,
            project_id: None,
            auth_binding: None,
            session_id: session_id.map(|id| id.to_string()),
            token_id: token_id.map(|id| id.to_string()),
            category: None,
            host_public_key: None,
        };
        auth_context.apply_to_claims(&mut custom_claims);

        tracing::debug!(
            "Creating new v2 user token for user {} with audience {:?}",
            user.get_id(),
            custom_claims.aud
        );

        let now = Utc::now();
        let iat = now - Duration::minutes(1);
        let exp = iat + duration;

        let mut claims = Claims::new(custom_claims);
        claims.issued_at = Some(iat);
        claims.expiration = Some(exp);
        claims.not_before = Some(iat);

        let header = Header::empty().with_token_type("JWT");
        let es256k = Es256k::<Sha256>::new(app_state.config.jwt_keys.secp.clone());

        let token_string = es256k
            .token(&header, &claims, &app_state.config.jwt_keys.signing_key)
            .map_err(|e| {
                tracing::error!("Error creating v2 user token: {:?}", e);
                ApiError::InternalServerError
            })?;

        Ok(Self {
            token: token_string,
        })
    }

    pub fn new_for_managed_host(
        user: &User,
        audience: &str,
        session_id: Uuid,
        token_id: Uuid,
        host_public_key: &str,
        expires_at: DateTime<Utc>,
        app_state: &AppState,
    ) -> Result<Self, ApiError> {
        if audience != TRANSPORT_V2_MANAGED_HOST_ACCESS
            && audience != TRANSPORT_V2_MANAGED_HOST_REFRESH
        {
            return Err(ApiError::BadRequest);
        }
        parse_host_public_key(host_public_key).map_err(|_| ApiError::BadRequest)?;

        // Managed-host tokens intentionally omit AuthContext (tf/am/ab = None)
        // so they can never unwrap user master seeds.
        let custom_claims = CustomClaims {
            sub: user.get_id().to_string(),
            aud: Some(audience.to_owned()),
            azp: None,
            role: None,
            token_format: None,
            auth_method: None,
            project_id: Some(user.project_id),
            auth_binding: None,
            session_id: Some(session_id.to_string()),
            token_id: Some(token_id.to_string()),
            category: Some(SessionCategory::ManagedWorkHost.as_str().to_owned()),
            host_public_key: Some(host_public_key.to_owned()),
        };

        let now = Utc::now();
        let iat = now - Duration::minutes(1);
        let mut claims = Claims::new(custom_claims);
        claims.issued_at = Some(iat);
        claims.expiration = Some(expires_at);
        claims.not_before = Some(iat);

        let header = Header::empty().with_token_type("JWT");
        let es256k = Es256k::<Sha256>::new(app_state.config.jwt_keys.secp.clone());
        let token_string = es256k
            .token(&header, &claims, &app_state.config.jwt_keys.signing_key)
            .map_err(|e| {
                tracing::error!("Error creating managed-host token: {:?}", e);
                ApiError::InternalServerError
            })?;

        Ok(Self {
            token: token_string,
        })
    }

    pub fn new_for_platform_user(
        user: &PlatformUser,
        token_type: TokenType,
        app_state: &AppState,
    ) -> Result<Self, ApiError> {
        let (aud, azp, duration) = match token_type {
            TokenType::TransportV2Access => (
                TRANSPORT_V2_PLATFORM_ACCESS.to_string(),
                None,
                Duration::minutes(app_state.config.access_token_maxage),
            ),
            TokenType::TransportV2Refresh => (
                TRANSPORT_V2_PLATFORM_REFRESH.to_string(),
                None,
                Duration::days(app_state.config.refresh_token_maxage),
            ),
            TokenType::ThirdParty { .. } => {
                // Platform users cannot create third-party tokens
                return Err(ApiError::BadRequest);
            }
        };

        let custom_claims = CustomClaims {
            sub: user.uuid.to_string(),
            aud: Some(aud),
            azp,
            role: None,
            token_format: None,
            auth_method: None,
            project_id: None,
            auth_binding: None,
            session_id: None,
            token_id: None,
            category: None,
            host_public_key: None,
        };

        // Account for clock drift by setting issued_at 1 minute in the past
        let now = Utc::now();
        let iat = now - Duration::minutes(1);
        let exp = iat + duration;

        let mut claims = Claims::new(custom_claims);
        claims.issued_at = Some(iat);
        claims.expiration = Some(exp);
        claims.not_before = Some(iat);

        let header = Header::empty().with_token_type("JWT");
        let es256k = Es256k::<Sha256>::new(app_state.config.jwt_keys.secp.clone());

        let token_string = es256k
            .token(&header, &claims, &app_state.config.jwt_keys.signing_key)
            .map_err(|e| {
                tracing::error!("Error creating token: {:?}", e);
                ApiError::InternalServerError
            })?;

        tracing::debug!("Successfully created platform token");

        Ok(Self {
            token: token_string,
        })
    }
}

pub(crate) fn issue_native_handoff_grant(
    user: &User,
    auth_context: &AuthContext,
    issuing_user_sid: Option<Uuid>,
    target_session_id: SessionId,
    request_id: RequestId,
    app_state: &AppState,
) -> Result<IssuedNativeHandoffGrant, ApiError> {
    if user.project_id != auth_context.project_id {
        return Err(ApiError::BadRequest);
    }
    issue_native_handoff_grant_with_keys(
        user.get_id(),
        auth_context,
        issuing_user_sid,
        target_session_id,
        request_id,
        &app_state.config.jwt_keys,
        Utc::now(),
    )
}

#[allow(clippy::too_many_arguments)]
fn issue_native_handoff_grant_with_keys(
    user_id: Uuid,
    auth_context: &AuthContext,
    issuing_user_sid: Option<Uuid>,
    target_session_id: SessionId,
    request_id: RequestId,
    jwt_keys: &JwtKeys,
    issued_at: DateTime<Utc>,
) -> Result<IssuedNativeHandoffGrant, ApiError> {
    let expiration = issued_at + TRANSPORT_V2_NATIVE_HANDOFF_TTL;
    let custom_claims = NativeHandoffClaims {
        sub: user_id.to_string(),
        iss: TRANSPORT_V2_ISSUER.to_owned(),
        aud: TRANSPORT_V2_NATIVE_HANDOFF.to_owned(),
        version: TRANSPORT_V2_VERSION,
        kind: "native_handoff".to_owned(),
        token_format: auth_context.token_format,
        auth_method: auth_context.method.as_str().to_owned(),
        project_id: auth_context.project_id,
        auth_binding: URL_SAFE_NO_PAD.encode(auth_context.auth_binding),
        target_session_id: target_session_id.to_string(),
        request_id: request_id.to_string(),
        issuing_user_sid: issuing_user_sid.map(|sid| sid.to_string()),
    };
    let mut claims = Claims::new(custom_claims);
    claims.issued_at = Some(issued_at);
    claims.not_before = Some(issued_at);
    claims.expiration = Some(expiration);

    let grant = Es256k::<Sha256>::new(jwt_keys.secp.clone())
        .token(
            &Header::empty().with_token_type("JWT"),
            &claims,
            &jwt_keys.signing_key,
        )
        .map_err(|error| {
            tracing::error!(?error, "failed to create transport-v2 native handoff grant");
            ApiError::InternalServerError
        })?;
    if !is_canonical_compact_jwt(&grant) {
        tracing::error!("issued transport-v2 native handoff grant exceeded its wire contract");
        return Err(ApiError::InternalServerError);
    }

    Ok(IssuedNativeHandoffGrant {
        grant,
        expires_at: expiration,
    })
}

pub(crate) fn validate_native_handoff_grant(
    grant: &str,
    expected_session_id: SessionId,
    expected_request_id: RequestId,
    app_state: &AppState,
) -> Result<(Uuid, AuthContext, Option<Uuid>), ApiError> {
    validate_native_handoff_grant_with_keys(
        grant,
        expected_session_id,
        expected_request_id,
        &app_state.config.jwt_keys,
        Utc::now(),
    )
}

fn validate_native_handoff_grant_with_keys(
    grant: &str,
    expected_session_id: SessionId,
    expected_request_id: RequestId,
    jwt_keys: &JwtKeys,
    now: DateTime<Utc>,
) -> Result<(Uuid, AuthContext, Option<Uuid>), ApiError> {
    if !is_canonical_compact_jwt(grant) {
        return Err(ApiError::InvalidJwt);
    }
    let untrusted = UntrustedToken::new(grant).map_err(|_| ApiError::InvalidJwt)?;
    let public_key = jwt_keys.public_key();
    let token: Token<NativeHandoffClaims> = Es256k::<Sha256>::new(jwt_keys.secp.clone())
        .validator(&public_key)
        .validate(&untrusted)
        .map_err(|_| ApiError::InvalidJwt)?;
    let claims = token.claims();
    if claims.custom.iss != TRANSPORT_V2_ISSUER
        || claims.custom.aud != TRANSPORT_V2_NATIVE_HANDOFF
        || claims.custom.version != TRANSPORT_V2_VERSION
        || claims.custom.kind != "native_handoff"
        || claims.custom.target_session_id != expected_session_id.to_string()
        || claims.custom.request_id != expected_request_id.to_string()
    {
        return Err(ApiError::InvalidJwt);
    }
    validate_native_handoff_times(claims, now)?;

    let user_id = Uuid::parse_str(&claims.custom.sub).map_err(|_| ApiError::InvalidJwt)?;
    if user_id.is_nil() || user_id.to_string() != claims.custom.sub {
        return Err(ApiError::InvalidJwt);
    }
    let auth_context = AuthContext::from_claims(&CustomClaims {
        sub: claims.custom.sub.clone(),
        aud: Some(claims.custom.aud.clone()),
        azp: None,
        role: None,
        token_format: Some(claims.custom.token_format),
        auth_method: Some(claims.custom.auth_method.clone()),
        project_id: Some(claims.custom.project_id),
        auth_binding: Some(claims.custom.auth_binding.clone()),
        session_id: None,
        token_id: None,
        category: None,
        host_public_key: None,
    })?;
    let issuing_user_sid = match claims.custom.issuing_user_sid.as_deref() {
        Some(sid_str) => {
            let sid = Uuid::parse_str(sid_str).map_err(|_| ApiError::InvalidJwt)?;
            if sid.is_nil() || sid.to_string() != sid_str {
                return Err(ApiError::InvalidJwt);
            }
            Some(sid)
        }
        None => None,
    };
    Ok((user_id, auth_context, issuing_user_sid))
}

pub(crate) fn issue_durable_user_tokens(
    user: &User,
    auth_context: &AuthContext,
    app_state: &AppState,
    client_app: Option<String>,
) -> Result<(Uuid, NewToken, NewToken), ApiError> {
    if user.project_id != auth_context.project_id {
        return Err(ApiError::BadRequest);
    }
    let session_id = Uuid::new_v4();
    let access_jti = Uuid::new_v4();
    let refresh_jti = Uuid::new_v4();
    let deployment = app_state.app_mode.to_string();
    let refresh_ttl_secs = app_state
        .config
        .refresh_token_maxage
        .saturating_mul(24 * 60 * 60);
    let record = new_user_session_record(
        session_id,
        user.uuid,
        user.project_id,
        deployment.clone(),
        refresh_jti,
        refresh_ttl_secs,
        client_app,
    );
    let binding = SessionBinding {
        session_id,
        user_id: user.uuid,
        project_id: user.project_id,
        deployment: &deployment,
        category: SessionCategory::User,
    };
    let ciphertext = binding
        .seal(&app_state.enclave_key, &record)
        .map_err(|_| ApiError::InternalServerError)?;
    let row = NewAuthSessionRow::from_sealed(&record, ciphertext)
        .map_err(|_| ApiError::InternalServerError)?;
    app_state
        .db
        .insert_user_auth_session(&row, record.approved_at)
        .map_err(|err| match err {
            DBError::AuthSessionCapacity => ApiError::TooManyRequests,
            _ => ApiError::InternalServerError,
        })?;

    let access_token = NewToken::new_with_auth_context_and_session(
        user,
        TokenType::TransportV2Access,
        app_state,
        auth_context,
        Some(session_id),
        Some(access_jti),
    )?;
    let refresh_token = NewToken::new_with_auth_context_and_session(
        user,
        TokenType::TransportV2Refresh,
        app_state,
        auth_context,
        Some(session_id),
        Some(refresh_jti),
    )?;
    Ok((session_id, access_token, refresh_token))
}

pub(crate) fn issue_managed_host_tokens(
    user: &User,
    session_id: Uuid,
    host_public_key: &str,
    refresh_jti: Uuid,
    effective_expiry: i64,
    app_state: &AppState,
) -> Result<(NewToken, NewToken), ApiError> {
    let now = Utc::now().timestamp();
    let access_exp_ts = now
        .saturating_add(MANAGED_HOST_ACCESS_MAX_SECS)
        .min(effective_expiry);
    let access_exp =
        DateTime::<Utc>::from_timestamp(access_exp_ts, 0).ok_or(ApiError::InternalServerError)?;
    let refresh_exp = DateTime::<Utc>::from_timestamp(effective_expiry, 0)
        .ok_or(ApiError::InternalServerError)?;

    let access_token = NewToken::new_for_managed_host(
        user,
        TRANSPORT_V2_MANAGED_HOST_ACCESS,
        session_id,
        Uuid::new_v4(),
        host_public_key,
        access_exp,
        app_state,
    )?;
    let refresh_token = NewToken::new_for_managed_host(
        user,
        TRANSPORT_V2_MANAGED_HOST_REFRESH,
        session_id,
        refresh_jti,
        host_public_key,
        refresh_exp,
        app_state,
    )?;
    Ok((access_token, refresh_token))
}

pub(crate) fn issue_managed_host_handoff_grant(
    user: &User,
    issuing_user_sid: Uuid,
    target_session_id: SessionId,
    target_request_id: RequestId,
    host_public_key: &str,
    device_name: Option<&str>,
    app_state: &AppState,
) -> Result<IssuedManagedHostHandoffGrant, ApiError> {
    parse_host_public_key(host_public_key)?;
    let device_name = validate_device_name(device_name)?;
    issue_managed_host_handoff_grant_with_keys(
        user.uuid,
        user.project_id,
        &app_state.app_mode.to_string(),
        issuing_user_sid,
        target_session_id,
        target_request_id,
        host_public_key,
        device_name,
        &app_state.config.jwt_keys,
        Utc::now(),
    )
}

#[allow(clippy::too_many_arguments)]
fn issue_managed_host_handoff_grant_with_keys(
    user_id: Uuid,
    project_id: i32,
    deployment: &str,
    issuing_user_sid: Uuid,
    target_session_id: SessionId,
    target_request_id: RequestId,
    host_public_key: &str,
    device_name: Option<String>,
    jwt_keys: &JwtKeys,
    issued_at: DateTime<Utc>,
) -> Result<IssuedManagedHostHandoffGrant, ApiError> {
    let grant_id = Uuid::new_v4();
    let expiration = issued_at + TRANSPORT_V2_NATIVE_HANDOFF_TTL;
    let custom_claims = ManagedHostHandoffClaims {
        sub: user_id.to_string(),
        iss: TRANSPORT_V2_ISSUER.to_owned(),
        aud: TRANSPORT_V2_MANAGED_HOST_HANDOFF.to_owned(),
        version: TRANSPORT_V2_VERSION,
        kind: "managed_host_handoff".to_owned(),
        grant_id: grant_id.to_string(),
        issuing_user_sid: issuing_user_sid.to_string(),
        project_id,
        deployment: deployment.to_owned(),
        target_session_id: target_session_id.to_string(),
        target_request_id: target_request_id.to_string(),
        host_public_key: host_public_key.to_owned(),
        category: SessionCategory::ManagedWorkHost.as_str().to_owned(),
        device_name,
    };
    let mut claims = Claims::new(custom_claims);
    claims.issued_at = Some(issued_at);
    claims.not_before = Some(issued_at);
    claims.expiration = Some(expiration);

    let grant = Es256k::<Sha256>::new(jwt_keys.secp.clone())
        .token(
            &Header::empty().with_token_type("JWT"),
            &claims,
            &jwt_keys.signing_key,
        )
        .map_err(|error| {
            tracing::error!(?error, "failed to create managed-host handoff grant");
            ApiError::InternalServerError
        })?;
    if !is_canonical_compact_jwt(&grant) {
        tracing::error!("issued managed-host handoff grant exceeded its wire contract");
        return Err(ApiError::InternalServerError);
    }

    Ok(IssuedManagedHostHandoffGrant {
        grant,
        session_id: grant_id,
        expires_at: expiration,
    })
}

pub(crate) fn validate_managed_host_handoff_grant(
    grant: &str,
    expected_session_id: SessionId,
    expected_request_id: RequestId,
    app_state: &AppState,
) -> Result<ValidatedManagedHostHandoff, ApiError> {
    validate_managed_host_handoff_grant_with_keys(
        grant,
        &app_state.app_mode.to_string(),
        expected_session_id,
        expected_request_id,
        &app_state.config.jwt_keys,
        Utc::now(),
    )
}

fn validate_managed_host_handoff_grant_with_keys(
    grant: &str,
    expected_deployment: &str,
    expected_session_id: SessionId,
    expected_request_id: RequestId,
    jwt_keys: &JwtKeys,
    now: DateTime<Utc>,
) -> Result<ValidatedManagedHostHandoff, ApiError> {
    if !is_canonical_compact_jwt(grant) {
        return Err(ApiError::InvalidJwt);
    }
    let untrusted = UntrustedToken::new(grant).map_err(|_| ApiError::InvalidJwt)?;
    let public_key = jwt_keys.public_key();
    let token: Token<ManagedHostHandoffClaims> = Es256k::<Sha256>::new(jwt_keys.secp.clone())
        .validator(&public_key)
        .validate(&untrusted)
        .map_err(|_| ApiError::InvalidJwt)?;
    let claims = token.claims();
    if claims.custom.iss != TRANSPORT_V2_ISSUER
        || claims.custom.aud != TRANSPORT_V2_MANAGED_HOST_HANDOFF
        || claims.custom.version != TRANSPORT_V2_VERSION
        || claims.custom.kind != "managed_host_handoff"
        || claims.custom.deployment != expected_deployment
        || claims.custom.target_session_id != expected_session_id.to_string()
        || claims.custom.target_request_id != expected_request_id.to_string()
        || claims.custom.category != SessionCategory::ManagedWorkHost.as_str()
    {
        return Err(ApiError::InvalidJwt);
    }
    validate_native_handoff_times(claims, now)?;

    let user_id = Uuid::parse_str(&claims.custom.sub).map_err(|_| ApiError::InvalidJwt)?;
    let grant_id = Uuid::parse_str(&claims.custom.grant_id).map_err(|_| ApiError::InvalidJwt)?;
    let issuing_user_sid =
        Uuid::parse_str(&claims.custom.issuing_user_sid).map_err(|_| ApiError::InvalidJwt)?;
    if user_id.is_nil()
        || grant_id.is_nil()
        || issuing_user_sid.is_nil()
        || user_id.to_string() != claims.custom.sub
        || grant_id.to_string() != claims.custom.grant_id
        || issuing_user_sid.to_string() != claims.custom.issuing_user_sid
    {
        return Err(ApiError::InvalidJwt);
    }
    parse_host_public_key(&claims.custom.host_public_key).map_err(|_| ApiError::InvalidJwt)?;
    let device_name = validate_device_name(claims.custom.device_name.as_deref())
        .map_err(|_| ApiError::InvalidJwt)?;

    Ok(ValidatedManagedHostHandoff {
        grant_id,
        issuing_user_sid,
        user_id,
        project_id: claims.custom.project_id,
        host_public_key: claims.custom.host_public_key.clone(),
        device_name,
    })
}

fn validate_native_handoff_times<T>(
    claims: &Claims<T>,
    now: DateTime<Utc>,
) -> Result<(), ApiError> {
    let time_options = TimeOptions::new(TRANSPORT_V2_NATIVE_HANDOFF_CLOCK_LEEWAY, move || now);
    claims
        .validate_expiration(&time_options)
        .and_then(|claims| claims.validate_maturity(&time_options))
        .map_err(|_| ApiError::InvalidJwt)?;

    let issued_at = claims.issued_at.ok_or(ApiError::InvalidJwt)?;
    let not_before = claims.not_before.ok_or(ApiError::InvalidJwt)?;
    let expiration = claims.expiration.ok_or(ApiError::InvalidJwt)?;
    let latest_issuance = now + TRANSPORT_V2_NATIVE_HANDOFF_CLOCK_LEEWAY;
    if issued_at != not_before
        || issued_at > latest_issuance
        || expiration <= issued_at
        || expiration - issued_at > TRANSPORT_V2_NATIVE_HANDOFF_TTL
    {
        return Err(ApiError::InvalidJwt);
    }
    Ok(())
}

fn is_canonical_compact_jwt(value: &str) -> bool {
    if value.is_empty() || value.len() > TRANSPORT_V2_NATIVE_HANDOFF_MAX_BYTES {
        return false;
    }
    let mut segments = value.split('.');
    let canonical_segment = |segment: &str| {
        if segment.is_empty()
            || !segment
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return false;
        }
        URL_SAFE_NO_PAD
            .decode(segment)
            .is_ok_and(|decoded| URL_SAFE_NO_PAD.encode(decoded) == segment)
    };
    matches!(
        (segments.next(), segments.next(), segments.next(), segments.next()),
        (Some(header), Some(payload), Some(signature), None)
            if canonical_segment(header)
                && canonical_segment(payload)
                && canonical_segment(signature)
    )
}

pub async fn generate_jwt_secret(
    aws_credential_manager: Arc<tokio::sync::RwLock<Option<AwsCredentialManager>>>,
) -> Result<Vec<u8>, Error> {
    tracing::info!("Generating new JWT secret");
    if let Some(cred_manager) = aws_credential_manager.read().await.as_ref().cloned() {
        let aws_creds = cred_manager
            .get_credentials()
            .await
            .expect("should have creds");

        generate_random_bytes_from_enclave(
            &aws_creds.region,
            &aws_creds.access_key_id,
            &aws_creds.secret_access_key,
            &aws_creds.token,
            32,
        )
        .await
        .map_err(|e| Error::EncryptionError(e.to_string()))
    } else {
        Ok(crate::encrypt::generate_random::<32>().to_vec())
    }
}

/// The bearer token the Transport V2 gateway decrypted from the request
/// envelope. A request that did not come through the gateway has no transport
/// session and therefore no credential; outer HTTP headers are never read.
fn bearer_credential(req: &Request<Body>) -> Option<&str> {
    req.extensions().get::<TransportSession>()?;
    req.extensions()
        .get::<Credential>()
        .filter(|credential| credential.kind() == CredentialKind::Bearer)
        .map(Credential::value)
}

pub(crate) fn verify_durable_user_session(
    data: &AppState,
    user: &User,
    claims: &CustomClaims,
    issued_at: Option<i64>,
) -> Result<Option<DurableUserSession>, ApiError> {
    let Some(ref sid_str) = claims.session_id else {
        if !data.config.allow_legacy_stateless_user_tokens {
            return Err(ApiError::InvalidJwt);
        }
        if let Some(cutoff) = user.legacy_tokens_revoked_before {
            let Some(iat) = issued_at else {
                return Err(ApiError::InvalidJwt);
            };
            if iat < cutoff {
                return Err(ApiError::InvalidJwt);
            }
        }
        return Ok(None);
    };
    let session_id = Uuid::parse_str(sid_str).map_err(|_| ApiError::InvalidJwt)?;
    if session_id.is_nil() || session_id.to_string() != *sid_str {
        return Err(ApiError::InvalidJwt);
    }
    let Some(row) = data
        .db
        .get_auth_session(session_id)
        .map_err(|_| ApiError::InternalServerError)?
    else {
        return Err(ApiError::InvalidJwt);
    };
    if row.user_id != user.uuid
        || row.project_id != user.project_id
        || row.category != SessionCategory::User.as_str()
    {
        return Err(ApiError::InvalidJwt);
    }
    let deployment = data.app_mode.to_string();
    let binding = SessionBinding {
        session_id,
        user_id: user.uuid,
        project_id: user.project_id,
        deployment: &deployment,
        category: SessionCategory::User,
    };
    let record = binding
        .open(&data.enclave_key, &row.ciphertext)
        .map_err(|_| ApiError::InvalidJwt)?;
    if !record.is_active(Utc::now().timestamp()) {
        return Err(ApiError::InvalidJwt);
    }
    Ok(Some(DurableUserSession { session_id }))
}

pub(crate) async fn authenticate_user_access_token(
    data: &AppState,
    token: &str,
) -> Result<(User, AuthContext, Option<DurableUserSession>), ApiError> {
    let (claims, issued_at, access_token_expired) =
        validate_access_token_for_auth_with_iat(token, data, TRANSPORT_V2_USER_ACCESS)?;
    let auth_context = AuthContext::from_claims(&claims)?;
    let user_uuid = Uuid::parse_str(&claims.sub).map_err(|_| ApiError::InvalidJwt)?;
    let user = data
        .db
        .get_user_by_uuid(user_uuid)
        .map_err(|err| match err {
            DBError::UserNotFound => ApiError::InvalidJwt,
            _ => ApiError::InternalServerError,
        })?;
    if user.project_id != auth_context.project_id {
        tracing::error!("JWT auth context project does not match user project");
        return Err(ApiError::InvalidJwt);
    }
    if let Err(e) = data.verify_seed_wrap_for_auth_context(&user, &auth_context) {
        tracing::error!(
            "JWT auth context no longer unwraps an active seed wrap: {:?}",
            e
        );
        return Err(ApiError::InvalidJwt);
    }
    let durable_session = verify_durable_user_session(data, &user, &claims, issued_at)?;
    if access_token_expired {
        return Err(ApiError::AccessTokenExpired);
    }
    Ok((user, auth_context, durable_session))
}

pub(crate) async fn authenticate_managed_host_access_token(
    data: &AppState,
    token: &str,
    required_capability: ManagedHostCapability,
) -> Result<(User, ManagedHostContext), ApiError> {
    let (claims, access_token_expired) =
        validate_access_token_for_auth(token, data, TRANSPORT_V2_MANAGED_HOST_ACCESS)?;

    // Defense-in-depth: managed-host tokens must never carry user AuthContext claims.
    if claims.token_format.is_some()
        || claims.auth_method.is_some()
        || claims.auth_binding.is_some()
    {
        return Err(ApiError::InvalidJwt);
    }

    let category = claims
        .category
        .as_deref()
        .and_then(SessionCategory::from_str_strict)
        .filter(|cat| *cat == SessionCategory::ManagedWorkHost)
        .ok_or(ApiError::InvalidJwt)?;

    if !ManagedHostPolicy::allows(category, required_capability) {
        return Err(ApiError::InvalidJwt);
    }

    let user_uuid = Uuid::parse_str(&claims.sub).map_err(|_| ApiError::InvalidJwt)?;
    let project_id = claims.project_id.ok_or(ApiError::InvalidJwt)?;
    let sid_str = claims.session_id.as_deref().ok_or(ApiError::InvalidJwt)?;
    let session_id = Uuid::parse_str(sid_str).map_err(|_| ApiError::InvalidJwt)?;
    let jti_str = claims.token_id.as_deref().ok_or(ApiError::InvalidJwt)?;
    let token_id = Uuid::parse_str(jti_str).map_err(|_| ApiError::InvalidJwt)?;
    if user_uuid.is_nil()
        || session_id.is_nil()
        || token_id.is_nil()
        || session_id.to_string() != sid_str
        || token_id.to_string() != jti_str
    {
        return Err(ApiError::InvalidJwt);
    }
    let host_public_key = claims
        .host_public_key
        .as_deref()
        .ok_or(ApiError::InvalidJwt)?;
    parse_host_public_key(host_public_key).map_err(|_| ApiError::InvalidJwt)?;

    let user = data
        .db
        .get_user_by_uuid(user_uuid)
        .map_err(|err| match err {
            DBError::UserNotFound => ApiError::InvalidJwt,
            _ => ApiError::InternalServerError,
        })?;
    if user.project_id != project_id {
        return Err(ApiError::InvalidJwt);
    }

    let Some(row) = data
        .db
        .get_auth_session(session_id)
        .map_err(|_| ApiError::InternalServerError)?
    else {
        return Err(ApiError::InvalidJwt);
    };
    if row.user_id != user.uuid
        || row.project_id != user.project_id
        || row.category != SessionCategory::ManagedWorkHost.as_str()
    {
        return Err(ApiError::InvalidJwt);
    }
    let deployment = data.app_mode.to_string();
    let binding = SessionBinding {
        session_id,
        user_id: user.uuid,
        project_id: user.project_id,
        deployment: &deployment,
        category: SessionCategory::ManagedWorkHost,
    };
    let record = binding
        .open(&data.enclave_key, &row.ciphertext)
        .map_err(|_| ApiError::InvalidJwt)?;
    // Enforce grant revocation and 30d/90d deadlines BEFORE 1h JWT expiry so a
    // revoked or expired grant never returns AccessTokenExpired.
    if record.host_public_key.as_deref() != Some(host_public_key)
        || !record.is_active(Utc::now().timestamp())
    {
        return Err(ApiError::InvalidJwt);
    }

    if access_token_expired {
        return Err(ApiError::AccessTokenExpired);
    }

    Ok((
        user,
        ManagedHostContext {
            session_id,
            category,
            host_public_key: host_public_key.to_owned(),
        },
    ))
}

pub(crate) fn peek_signed_token_audience(
    original_token: &str,
    data: &AppState,
) -> Result<String, ApiError> {
    let es256k = Es256k::<Sha256>::new(data.config.jwt_keys.secp.clone());
    let public_key = data.config.jwt_keys.public_key();
    let parsed_token = UntrustedToken::new(original_token).map_err(|_| ApiError::InvalidJwt)?;
    let token: Token<CustomClaims> = es256k
        .validator(&public_key)
        .validate(&parsed_token)
        .map_err(|_| ApiError::InvalidJwt)?;
    token
        .claims()
        .custom
        .aud
        .clone()
        .ok_or(ApiError::InvalidJwt)
}

pub async fn validate_jwt(
    State(data): State<Arc<AppState>>,
    mut req: Request<Body>,
    next: Next,
) -> impl IntoResponse {
    let Some(token) = bearer_credential(&req) else {
        return ApiError::InvalidJwt.into_response();
    };

    let (claims, issued_at, access_token_expired) =
        match validate_access_token_for_auth_with_iat(token, &data, TRANSPORT_V2_USER_ACCESS) {
            Ok(validation) => validation,
            Err(_) => return ApiError::InvalidJwt.into_response(),
        };

    let auth_context = match AuthContext::from_claims(&claims) {
        Ok(auth_context) => auth_context,
        Err(_) => return ApiError::InvalidJwt.into_response(),
    };

    let user_uuid: Uuid = match Uuid::parse_str(&claims.sub) {
        Ok(uuid) => uuid,
        Err(e) => {
            tracing::error!("Error parsing user uuid: {:?}", e);
            return ApiError::InvalidJwt.into_response();
        }
    };

    let user = match data.db.get_user_by_uuid(user_uuid) {
        Ok(user) => user,
        Err(DBError::UserNotFound) => return ApiError::InvalidJwt.into_response(),
        Err(e) => {
            tracing::error!("Error getting user: {:?}", e);
            return ApiError::InternalServerError.into_response();
        }
    };

    if user.project_id != auth_context.project_id {
        tracing::error!("JWT auth context project does not match user project");
        return ApiError::InvalidJwt.into_response();
    }

    if let Err(e) = data.verify_seed_wrap_for_auth_context(&user, &auth_context) {
        tracing::error!(
            "JWT auth context no longer unwraps an active seed wrap: {:?}",
            e
        );
        return ApiError::InvalidJwt.into_response();
    }

    let durable_session = match verify_durable_user_session(&data, &user, &claims, issued_at) {
        Ok(durable_session) => durable_session,
        Err(err) => return err.into_response(),
    };

    if access_token_expired {
        return ApiError::AccessTokenExpired.into_response();
    }

    if let Some(durable_session) = durable_session {
        req.extensions_mut().insert(durable_session);
    }
    req.extensions_mut().insert(auth_context);
    req.extensions_mut().insert(user);
    next.run(req).await
}

/// Accepts either an ordinary user access JWT or a `managed_work_host` access
/// JWT authorized for `required_capability`. Managed-host callers never receive
/// `AuthContext`.
pub async fn validate_user_or_managed_host_jwt_for(
    data: Arc<AppState>,
    required_capability: ManagedHostCapability,
    mut req: Request<Body>,
    next: Next,
) -> impl IntoResponse {
    let Some(token) = bearer_credential(&req) else {
        return ApiError::InvalidJwt.into_response();
    };

    let audience = match peek_signed_token_audience(token, &data) {
        Ok(aud) => aud,
        Err(err) => return err.into_response(),
    };

    match audience.as_str() {
        TRANSPORT_V2_USER_ACCESS => match authenticate_user_access_token(&data, token).await {
            Ok((user, auth_context, durable_session)) => {
                if let Some(durable_session) = durable_session {
                    req.extensions_mut().insert(durable_session);
                }
                req.extensions_mut().insert(auth_context);
                req.extensions_mut().insert(user);
            }
            Err(err) => return err.into_response(),
        },
        TRANSPORT_V2_MANAGED_HOST_ACCESS => {
            match authenticate_managed_host_access_token(&data, token, required_capability).await {
                Ok((user, managed_host)) => {
                    req.extensions_mut().insert(managed_host);
                    req.extensions_mut().insert(user);
                }
                Err(err) => return err.into_response(),
            }
        }
        _ => return ApiError::InvalidJwt.into_response(),
    }

    next.run(req).await
}

pub async fn validate_platform_jwt(
    State(data): State<Arc<AppState>>,
    mut req: Request<Body>,
    next: Next,
) -> impl IntoResponse {
    let Some(token) = bearer_credential(&req) else {
        return ApiError::InvalidJwt.into_response();
    };

    let (claims, access_token_expired) =
        match validate_access_token_for_auth(token, &data, TRANSPORT_V2_PLATFORM_ACCESS) {
            Ok(validation) => validation,
            Err(_) => return ApiError::InvalidJwt.into_response(),
        };

    let platform_user_id: Uuid = match Uuid::parse_str(&claims.sub) {
        Ok(uuid) => uuid,
        Err(e) => {
            tracing::error!("Error parsing platform user uuid: {:?}", e);
            return ApiError::InvalidJwt.into_response();
        }
    };

    let platform_user = match data.db.get_platform_user_by_uuid(platform_user_id) {
        Ok(user) => user,
        Err(e) => {
            tracing::error!("Error getting platform user: {:?}", e);
            return ApiError::Unauthorized.into_response();
        }
    };

    if access_token_expired {
        return ApiError::AccessTokenExpired.into_response();
    }

    req.extensions_mut().insert(platform_user);
    next.run(req).await
}

pub(crate) fn validate_token(
    original_token: &str,
    data: &AppState,
    expected_audience: &str,
) -> Result<CustomClaims, ApiError> {
    validate_token_with_keys(original_token, &data.config.jwt_keys, expected_audience)
}

pub(crate) fn validate_token_with_iat(
    original_token: &str,
    data: &AppState,
    expected_audience: &str,
) -> Result<(CustomClaims, Option<i64>), ApiError> {
    let (claims, issued_at, access_token_expired) = validate_token_with_keys_for_auth_with_iat(
        original_token,
        &data.config.jwt_keys,
        expected_audience,
    )?;
    if access_token_expired {
        Err(ApiError::AccessTokenExpired)
    } else {
        Ok((claims, issued_at))
    }
}

pub(crate) fn validate_access_token_for_auth(
    original_token: &str,
    data: &AppState,
    expected_audience: &str,
) -> Result<(CustomClaims, bool), ApiError> {
    let (claims, _issued_at, expired) =
        validate_access_token_for_auth_with_iat(original_token, data, expected_audience)?;
    Ok((claims, expired))
}

pub(crate) fn validate_access_token_for_auth_with_iat(
    original_token: &str,
    data: &AppState,
    expected_audience: &str,
) -> Result<(CustomClaims, Option<i64>, bool), ApiError> {
    if !is_access_token_audience(expected_audience) {
        return Err(ApiError::InvalidJwt);
    }
    validate_token_with_keys_for_auth_with_iat(
        original_token,
        &data.config.jwt_keys,
        expected_audience,
    )
}

fn validate_token_with_keys(
    original_token: &str,
    jwt_keys: &JwtKeys,
    expected_audience: &str,
) -> Result<CustomClaims, ApiError> {
    let (claims, _issued_at, access_token_expired) =
        validate_token_with_keys_for_auth_with_iat(original_token, jwt_keys, expected_audience)?;
    if access_token_expired {
        Err(ApiError::AccessTokenExpired)
    } else {
        Ok(claims)
    }
}

fn is_access_token_audience(audience: &str) -> bool {
    matches!(
        audience,
        TRANSPORT_V2_USER_ACCESS | TRANSPORT_V2_PLATFORM_ACCESS | TRANSPORT_V2_MANAGED_HOST_ACCESS
    )
}

#[cfg(test)]
fn validate_token_with_keys_for_auth(
    original_token: &str,
    jwt_keys: &JwtKeys,
    expected_audience: &str,
) -> Result<(CustomClaims, bool), ApiError> {
    let (claims, _issued_at, expired) =
        validate_token_with_keys_for_auth_with_iat(original_token, jwt_keys, expected_audience)?;
    Ok((claims, expired))
}

fn validate_token_with_keys_for_auth_with_iat(
    original_token: &str,
    jwt_keys: &JwtKeys,
    expected_audience: &str,
) -> Result<(CustomClaims, Option<i64>, bool), ApiError> {
    // Try ES256K first
    let es256k = Es256k::<Sha256>::new(jwt_keys.secp.clone());
    let public_key = jwt_keys.public_key();

    // First parse the token with the correct type
    let parsed_token = match UntrustedToken::new(original_token) {
        Ok(token) => token,
        Err(e) => {
            tracing::error!("Failed to parse token: {:?}", e);
            return Err(ApiError::InvalidJwt);
        }
    };

    // Deserialize claims first
    let (token, access_token_expired): (Token<CustomClaims>, bool) =
        match es256k.validator(&public_key).validate(&parsed_token) {
            Ok(token) => {
                // Validate the audience before classifying expiration. This ensures
                // an expired token for another audience is never a refresh signal.
                let claims: &Claims<CustomClaims> = token.claims();
                if let Some(audience) = &claims.custom.aud {
                    if audience != expected_audience {
                        tracing::error!(
                            "Invalid audience: got {}, expected {}",
                            audience,
                            expected_audience
                        );
                        return Err(ApiError::InvalidJwt);
                    }
                } else {
                    tracing::error!("Missing audience in token, expected {}", expected_audience);
                    return Err(ApiError::InvalidJwt);
                }

                // Only validate expiration, not maturity. Access-token expiry is
                // carried to the authentication middleware so identity and auth
                // binding checks still run before a refresh signal is emitted.
                let time_options = TimeOptions::default();
                let access_token_expired = match token.claims().validate_expiration(&time_options) {
                    Ok(_) => false,
                    Err(jwt_compact::ValidationError::Expired)
                        if is_access_token_audience(expected_audience) =>
                    {
                        true
                    }
                    Err(e) => {
                        tracing::error!("Token expiration validation failed: {:?}", e);
                        return Err(ApiError::InvalidJwt);
                    }
                };

                (token, access_token_expired)
            }
            Err(e) => {
                tracing::debug!("ES256K validation failed: {:?}", e);
                return Err(ApiError::InvalidJwt);
            }
        };

    let issued_at = token.claims().issued_at.map(|ts| ts.timestamp());
    Ok((
        token.claims().custom.clone(),
        issued_at,
        access_token_expired,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{decode as jwt_decode, DecodingKey, Validation};

    fn test_keys(byte: u8) -> JwtKeys {
        JwtKeys::new(vec![byte; 32]).unwrap()
    }

    fn signed_test_token(
        keys: &JwtKeys,
        audience: &str,
        expiration: Option<chrono::DateTime<Utc>>,
    ) -> String {
        signed_test_token_with_auth_binding(
            keys,
            audience,
            expiration,
            Some(URL_SAFE_NO_PAD.encode([7u8; 32])),
        )
    }

    fn signed_test_token_with_auth_binding(
        keys: &JwtKeys,
        audience: &str,
        expiration: Option<chrono::DateTime<Utc>>,
        auth_binding: Option<String>,
    ) -> String {
        let now = Utc::now();
        let mut claims = Claims::new(CustomClaims {
            sub: Uuid::nil().to_string(),
            aud: Some(audience.to_string()),
            azp: None,
            role: None,
            token_format: Some(USER_TOKEN_FORMAT_V2),
            auth_method: Some(AuthMethod::Password.as_str().to_string()),
            project_id: Some(1),
            auth_binding,
            session_id: None,
            token_id: None,
            category: None,
            host_public_key: None,
        });
        claims.issued_at = Some(now - Duration::minutes(2));
        claims.not_before = Some(now - Duration::minutes(2));
        claims.expiration = expiration;

        Es256k::<Sha256>::new(keys.secp.clone())
            .token(
                &Header::empty().with_token_type("JWT"),
                &claims,
                &keys.signing_key,
            )
            .unwrap()
    }

    #[test]
    fn expired_user_access_token_is_recoverable_only_after_signature_and_audience_validation() {
        let trusted_keys = test_keys(1);
        let other_keys = test_keys(2);
        let expired = Utc::now() - Duration::minutes(1);

        let expired_access =
            signed_test_token(&trusted_keys, TRANSPORT_V2_USER_ACCESS, Some(expired));
        assert!(matches!(
            validate_token_with_keys(&expired_access, &trusted_keys, TRANSPORT_V2_USER_ACCESS),
            Err(ApiError::AccessTokenExpired)
        ));

        let wrong_audience =
            signed_test_token(&trusted_keys, TRANSPORT_V2_USER_REFRESH, Some(expired));
        assert!(matches!(
            validate_token_with_keys(&wrong_audience, &trusted_keys, TRANSPORT_V2_USER_ACCESS),
            Err(ApiError::InvalidJwt)
        ));

        let wrong_signature =
            signed_test_token(&other_keys, TRANSPORT_V2_USER_ACCESS, Some(expired));
        assert!(matches!(
            validate_token_with_keys(&wrong_signature, &trusted_keys, TRANSPORT_V2_USER_ACCESS),
            Err(ApiError::InvalidJwt)
        ));
    }

    #[test]
    fn expired_access_tokens_are_recoverable_but_refresh_tokens_are_not() {
        let keys = test_keys(3);
        let expired = Utc::now() - Duration::minutes(1);

        let refresh = signed_test_token(&keys, TRANSPORT_V2_USER_REFRESH, Some(expired));
        assert!(matches!(
            validate_token_with_keys(&refresh, &keys, TRANSPORT_V2_USER_REFRESH),
            Err(ApiError::InvalidJwt)
        ));

        let platform_access = signed_test_token(&keys, TRANSPORT_V2_PLATFORM_ACCESS, Some(expired));
        assert!(matches!(
            validate_token_with_keys(&platform_access, &keys, TRANSPORT_V2_PLATFORM_ACCESS),
            Err(ApiError::AccessTokenExpired)
        ));
    }

    #[test]
    fn token_audiences_are_exactly_separated_across_principal_and_token_kinds() {
        let keys = test_keys(6);
        let audiences = [
            TRANSPORT_V2_USER_ACCESS,
            TRANSPORT_V2_USER_REFRESH,
            TRANSPORT_V2_PLATFORM_ACCESS,
            TRANSPORT_V2_PLATFORM_REFRESH,
        ];

        for issued_audience in audiences {
            let token = signed_test_token(
                &keys,
                issued_audience,
                Some(Utc::now() + Duration::minutes(5)),
            );
            for expected_audience in audiences {
                let result = validate_token_with_keys(&token, &keys, expected_audience);
                assert_eq!(
                    result.is_ok(),
                    issued_audience == expected_audience,
                    "token for {issued_audience} was validated as {expected_audience}"
                );
            }
        }

        for transport_v2_audience in [
            TRANSPORT_V2_USER_ACCESS,
            TRANSPORT_V2_USER_REFRESH,
            TRANSPORT_V2_PLATFORM_ACCESS,
            TRANSPORT_V2_PLATFORM_REFRESH,
        ] {
            assert!(
                transport_v2_audience.len() > 50,
                "internal audiences must remain outside the third-party audience space"
            );
        }
    }

    #[test]
    fn retired_session_audiences_are_reserved_and_never_accepted() {
        let keys = test_keys(10);
        for retired_audience in RETIRED_SESSION_AUDIENCES {
            assert!(TokenType::validate_third_party_audience(retired_audience).is_err());
            assert!(!is_access_token_audience(retired_audience));

            let token = signed_test_token(
                &keys,
                retired_audience,
                Some(Utc::now() + Duration::minutes(5)),
            );
            for accepted_audience in [
                TRANSPORT_V2_USER_ACCESS,
                TRANSPORT_V2_USER_REFRESH,
                TRANSPORT_V2_PLATFORM_ACCESS,
                TRANSPORT_V2_PLATFORM_REFRESH,
            ] {
                assert!(
                    matches!(
                        validate_token_with_keys(&token, &keys, accepted_audience),
                        Err(ApiError::InvalidJwt)
                    ),
                    "a {retired_audience} token was validated as {accepted_audience}"
                );
            }
        }
    }

    #[test]
    fn native_handoff_grant_is_exactly_session_request_and_key_bound() {
        let trusted_keys = test_keys(7);
        let other_keys = test_keys(8);
        let user_id = Uuid::from_u128(7);
        let auth_context = AuthContext::new(AuthMethod::Password, 42, [0x33; 32]);
        let session_id = SessionId::from_bytes([0x44; 16]);
        let request_id = RequestId::from_bytes([0x55; 16]);
        let now = Utc::now();
        let issuing_sid = Some(Uuid::from_u128(99));
        let issued = issue_native_handoff_grant_with_keys(
            user_id,
            &auth_context,
            issuing_sid,
            session_id,
            request_id,
            &trusted_keys,
            now,
        )
        .unwrap();

        assert_eq!(
            validate_native_handoff_grant_with_keys(
                &issued.grant,
                session_id,
                request_id,
                &trusted_keys,
                now,
            )
            .unwrap(),
            (user_id, auth_context, issuing_sid)
        );
        assert!(validate_native_handoff_grant_with_keys(
            &issued.grant,
            SessionId::from_bytes([0x45; 16]),
            request_id,
            &trusted_keys,
            now,
        )
        .is_err());
        assert!(validate_native_handoff_grant_with_keys(
            &issued.grant,
            session_id,
            RequestId::from_bytes([0x56; 16]),
            &trusted_keys,
            now,
        )
        .is_err());
        assert!(validate_native_handoff_grant_with_keys(
            &issued.grant,
            session_id,
            request_id,
            &other_keys,
            now,
        )
        .is_err());
        assert!(TokenType::validate_third_party_audience(TRANSPORT_V2_NATIVE_HANDOFF).is_err());
        assert!(
            TRANSPORT_V2_NATIVE_HANDOFF.len() > 50,
            "the handoff audience must remain outside the third-party audience space"
        );
    }

    #[test]
    fn native_handoff_grant_rejects_expired_and_noncanonical_wire_values() {
        let keys = test_keys(9);
        let auth_context = AuthContext::new(AuthMethod::OAuth, 3, [0x66; 32]);
        let session_id = SessionId::from_bytes([0x77; 16]);
        let request_id = RequestId::from_bytes([0x88; 16]);
        let now = Utc::now();
        let expired = issue_native_handoff_grant_with_keys(
            Uuid::from_u128(9),
            &auth_context,
            None,
            session_id,
            request_id,
            &keys,
            now - Duration::minutes(10),
        )
        .unwrap();
        assert!(validate_native_handoff_grant_with_keys(
            &expired.grant,
            session_id,
            request_id,
            &keys,
            now,
        )
        .is_err());

        let mut padded = expired.grant;
        padded.push('=');
        assert!(!is_canonical_compact_jwt(&padded));
        assert!(!is_canonical_compact_jwt(
            &"x".repeat(TRANSPORT_V2_NATIVE_HANDOFF_MAX_BYTES + 1)
        ));
    }

    #[test]
    fn expired_access_claims_are_available_for_auth_binding_validation() {
        let keys = test_keys(5);
        let malformed_binding = URL_SAFE_NO_PAD.encode([7u8; 31]);
        let token = signed_test_token_with_auth_binding(
            &keys,
            TRANSPORT_V2_USER_ACCESS,
            Some(Utc::now() - Duration::minutes(1)),
            Some(malformed_binding),
        );

        let (claims, access_token_expired) =
            validate_token_with_keys_for_auth(&token, &keys, TRANSPORT_V2_USER_ACCESS).unwrap();
        assert!(access_token_expired);
        assert!(matches!(
            AuthContext::from_claims(&claims),
            Err(ApiError::InvalidJwt)
        ));
    }

    #[test]
    fn valid_access_and_malformed_tokens_do_not_report_expiration() {
        let keys = test_keys(4);
        let valid = signed_test_token(
            &keys,
            TRANSPORT_V2_USER_ACCESS,
            Some(Utc::now() + Duration::minutes(5)),
        );
        let missing_expiration = signed_test_token(&keys, TRANSPORT_V2_USER_ACCESS, None);

        assert!(validate_token_with_keys(&valid, &keys, TRANSPORT_V2_USER_ACCESS).is_ok());
        assert!(matches!(
            validate_token_with_keys(&missing_expiration, &keys, TRANSPORT_V2_USER_ACCESS),
            Err(ApiError::InvalidJwt)
        ));
        assert!(matches!(
            validate_token_with_keys("not-a-jwt", &keys, TRANSPORT_V2_USER_ACCESS),
            Err(ApiError::InvalidJwt)
        ));
    }

    #[test]
    fn test_jsonwebtoken_hs256_round_trip() {
        let now = Utc::now();
        let claims = {
            let mut claims = Claims::new(CustomClaims {
                sub: "user-id".to_string(),
                aud: Some("https://example.com".to_string()),
                azp: Some(Uuid::nil().to_string()),
                role: Some("authenticated".to_string()),
                token_format: None,
                auth_method: None,
                project_id: None,
                auth_binding: None,
                session_id: None,
                token_id: None,
                category: None,
                host_public_key: None,
            });
            claims.issued_at = Some(now);
            claims.not_before = Some(now);
            claims.expiration = Some(now + Duration::minutes(5));
            claims
        };

        let token = jwt_encode(
            &JwtHeader::new(JwtAlgorithm::HS256),
            &claims,
            &EncodingKey::from_secret(b"super-secret"),
        )
        .expect("token should encode");

        let mut validation = Validation::new(JwtAlgorithm::HS256);
        validation.set_audience(&["https://example.com"]);

        let decoded = jwt_decode::<Claims<CustomClaims>>(
            &token,
            &DecodingKey::from_secret(b"super-secret"),
            &validation,
        )
        .expect("token should decode");

        assert_eq!(decoded.claims.custom, claims.custom);
    }

    #[test]
    fn auth_context_round_trips_through_custom_claims() {
        let auth_context = AuthContext::new(AuthMethod::Password, 7, [3u8; 32]);
        let mut claims = CustomClaims {
            sub: Uuid::nil().to_string(),
            aud: Some(TRANSPORT_V2_USER_ACCESS.to_string()),
            azp: None,
            role: None,
            token_format: None,
            auth_method: None,
            project_id: None,
            auth_binding: None,
            session_id: None,
            token_id: None,
            category: None,
            host_public_key: None,
        };

        auth_context.apply_to_claims(&mut claims);
        let parsed = AuthContext::from_claims(&claims).unwrap();

        assert_eq!(auth_context, parsed);
        let expected_binding = URL_SAFE_NO_PAD.encode([3u8; 32]);
        assert_eq!(
            claims.auth_binding.as_deref(),
            Some(expected_binding.as_str())
        );
    }

    #[test]
    fn auth_context_rejects_user_claims_without_an_auth_context() {
        for audience in [
            TRANSPORT_V2_USER_ACCESS,
            TRANSPORT_V2_USER_REFRESH,
            TRANSPORT_V2_MANAGED_HOST_ACCESS,
            TRANSPORT_V2_MANAGED_HOST_REFRESH,
        ] {
            let claims = CustomClaims {
                sub: Uuid::nil().to_string(),
                aud: Some(audience.to_string()),
                azp: None,
                role: None,
                token_format: None,
                auth_method: None,
                project_id: None,
                auth_binding: None,
                session_id: None,
                token_id: None,
                category: None,
                host_public_key: None,
            };

            assert!(
                AuthContext::from_claims(&claims).is_err(),
                "{audience} claims without auth context must be rejected"
            );
        }
    }

    #[test]
    fn auth_context_rejects_bad_method() {
        let mut claims = CustomClaims {
            sub: Uuid::nil().to_string(),
            aud: Some(TRANSPORT_V2_USER_ACCESS.to_string()),
            azp: None,
            role: None,
            token_format: None,
            auth_method: None,
            project_id: None,
            auth_binding: None,
            session_id: None,
            token_id: None,
            category: None,
            host_public_key: None,
        };
        AuthContext::new(AuthMethod::OAuth, 7, [4u8; 32]).apply_to_claims(&mut claims);
        claims.auth_method = Some("api_key".to_string());

        assert!(AuthContext::from_claims(&claims).is_err());
    }

    #[test]
    fn auth_context_rejects_wrong_binding_length() {
        let mut claims = CustomClaims {
            sub: Uuid::nil().to_string(),
            aud: Some(TRANSPORT_V2_USER_ACCESS.to_string()),
            azp: None,
            role: None,
            token_format: None,
            auth_method: None,
            project_id: None,
            auth_binding: None,
            session_id: None,
            token_id: None,
            category: None,
            host_public_key: None,
        };
        AuthContext::new(AuthMethod::Password, 7, [5u8; 32]).apply_to_claims(&mut claims);
        claims.auth_binding = Some(URL_SAFE_NO_PAD.encode([5u8; 31]));

        assert!(AuthContext::from_claims(&claims).is_err());
    }

    #[test]
    fn managed_host_audiences_are_reserved_and_isolated() {
        let keys = test_keys(11);
        for aud in [
            TRANSPORT_V2_MANAGED_HOST_ACCESS,
            TRANSPORT_V2_MANAGED_HOST_REFRESH,
            TRANSPORT_V2_MANAGED_HOST_HANDOFF,
        ] {
            assert!(aud.len() > 50);
            assert!(TokenType::validate_third_party_audience(aud).is_err());
        }
        assert!(is_access_token_audience(TRANSPORT_V2_MANAGED_HOST_ACCESS));
        assert!(!is_access_token_audience(TRANSPORT_V2_MANAGED_HOST_REFRESH));
        assert!(!is_access_token_audience(TRANSPORT_V2_MANAGED_HOST_HANDOFF));

        let host_access = signed_test_token(
            &keys,
            TRANSPORT_V2_MANAGED_HOST_ACCESS,
            Some(Utc::now() + Duration::minutes(5)),
        );
        assert!(matches!(
            validate_token_with_keys(&host_access, &keys, TRANSPORT_V2_USER_ACCESS),
            Err(ApiError::InvalidJwt)
        ));
    }

    #[test]
    fn managed_host_handoff_grant_round_trips_and_enforces_bindings() {
        let keys = test_keys(12);
        let signing = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let host_key = hex::encode(signing.verifying_key().as_bytes());
        let user_id = Uuid::from_u128(101);
        let issuing_sid = Uuid::from_u128(102);
        let session_id = SessionId::from_bytes([0xaa; 16]);
        let request_id = RequestId::from_bytes([0xbb; 16]);
        let now = Utc::now();

        let issued = issue_managed_host_handoff_grant_with_keys(
            user_id,
            7,
            "local",
            issuing_sid,
            session_id,
            request_id,
            &host_key,
            Some("Dev Sandbox".into()),
            &keys,
            now,
        )
        .unwrap();

        let validated = validate_managed_host_handoff_grant_with_keys(
            &issued.grant,
            "local",
            session_id,
            request_id,
            &keys,
            now,
        )
        .unwrap();
        assert_eq!(validated.grant_id, issued.session_id);
        assert_eq!(validated.issuing_user_sid, issuing_sid);
        assert_eq!(validated.user_id, user_id);
        assert_eq!(validated.project_id, 7);
        assert_eq!(validated.host_public_key, host_key);
        assert_eq!(validated.device_name.as_deref(), Some("Dev Sandbox"));

        // Wrong deployment, session, request, or expired timestamp must fail.
        assert!(validate_managed_host_handoff_grant_with_keys(
            &issued.grant,
            "prod",
            session_id,
            request_id,
            &keys,
            now,
        )
        .is_err());
        assert!(validate_managed_host_handoff_grant_with_keys(
            &issued.grant,
            "local",
            SessionId::from_bytes([0xac; 16]),
            request_id,
            &keys,
            now,
        )
        .is_err());
        assert!(validate_managed_host_handoff_grant_with_keys(
            &issued.grant,
            "local",
            session_id,
            RequestId::from_bytes([0xbc; 16]),
            &keys,
            now,
        )
        .is_err());
        assert!(validate_managed_host_handoff_grant_with_keys(
            &issued.grant,
            "local",
            session_id,
            request_id,
            &keys,
            now + Duration::minutes(6),
        )
        .is_err());
    }
}
