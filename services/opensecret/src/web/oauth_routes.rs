use crate::apple_signin::{generate_apple_client_secret, validate_apple_native_token};
use crate::client_app::ClientApp;
use crate::http_client::{read_body_limited, BodyReadError};
use crate::log_redaction::JsonErrorSummary;
#[cfg(test)]
use crate::models::oauth::NewUserOAuthConnection;
use crate::models::oauth::{OAuthProvider, UserOAuthConnection};
use crate::oauth::{BasicClient, OAuthCodeBinding, OAuthState};
use crate::transport_v2::account::{AccountAuth, AccountDiagnostic};
use crate::turnstile::{save_signup_check_best_effort, ClientStatus, TurnstileCheckContext};
use crate::web::encryption_middleware::{
    decrypt_request, encrypt_response, Decrypted, TransportSession,
};
use crate::web::login_routes::handle_new_user_registration;
use crate::web::platform::common::{
    PROJECT_APPLE_OAUTH_SECRET, PROJECT_GITHUB_OAUTH_SECRET, PROJECT_GOOGLE_OAUTH_SECRET,
};
use crate::GithubProvider;
use crate::GoogleProvider;
use crate::{decrypt_with_key, private_key::generate_twelve_word_seed};
use crate::{encrypt, DBError};
use crate::{
    jwt::{issue_durable_user_tokens, AuthContext},
    models::{
        auth_sessions::UserSessionIssuanceGuard,
        project_settings::OAuthProviderSettings,
        users::{NewUser, User},
    },
    ApiError, AppState,
};
use axum::{
    extract::{Extension, State},
    http::HeaderMap,
    response::Response,
    routing::post,
    Router,
};
use base64::Engine as _;
use oauth2::TokenResponse;
use oauth2::{
    basic::BasicTokenType, AuthorizationCode, EmptyExtraTokenFields, RequestTokenError,
    StandardTokenResponse,
};
use reqwest::header::AUTHORIZATION;
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tracing::{debug, error};
use uuid::Uuid;

const OAUTH_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const OAUTH_REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_OAUTH_RESPONSE_BYTES: usize = 256 * 1024;

static OAUTH_HTTP_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    crate::http_client::client_builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(OAUTH_CONNECT_TIMEOUT)
        .timeout(OAUTH_REQUEST_TIMEOUT)
        .build()
        .expect("failed to build OAuth HTTP client")
});

fn oauth_http_client() -> reqwest::Client {
    OAUTH_HTTP_CLIENT.clone()
}

pub fn router(app_state: Arc<AppState>) -> Router {
    Router::new()
        .route(
            "/auth/github",
            post(|state, ext1, ext2| initiate_oauth(state, ext1, ext2, "github")).layer(
                axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    decrypt_request::<OAuthAuthRequest>,
                ),
            ),
        )
        .route(
            "/auth/github/callback",
            post(|account, state, headers, ext1, ext2| {
                oauth_callback(account, state, headers, ext1, ext2, "github")
            })
            .layer(axum::middleware::from_fn_with_state(
                app_state.clone(),
                decrypt_request::<OAuthCallbackRequest>,
            )),
        )
        .route(
            "/auth/google",
            post(|state, ext1, ext2| initiate_oauth(state, ext1, ext2, "google")).layer(
                axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    decrypt_request::<OAuthAuthRequest>,
                ),
            ),
        )
        .route(
            "/auth/google/callback",
            post(|account, state, headers, ext1, ext2| {
                oauth_callback(account, state, headers, ext1, ext2, "google")
            })
            .layer(axum::middleware::from_fn_with_state(
                app_state.clone(),
                decrypt_request::<OAuthCallbackRequest>,
            )),
        )
        .route(
            "/auth/apple",
            post(|state, ext1, ext2| initiate_oauth(state, ext1, ext2, "apple")).layer(
                axum::middleware::from_fn_with_state(
                    app_state.clone(),
                    decrypt_request::<OAuthAuthRequest>,
                ),
            ),
        )
        .route(
            "/auth/apple/callback",
            post(|account, state, headers, ext1, ext2| {
                oauth_callback(account, state, headers, ext1, ext2, "apple")
            })
            .layer(axum::middleware::from_fn_with_state(
                app_state.clone(),
                decrypt_request::<OAuthCallbackRequest>,
            )),
        )
        .route(
            "/auth/apple/native",
            post(handle_apple_native_signin).layer(axum::middleware::from_fn_with_state(
                app_state.clone(),
                decrypt_request::<AppleNativeSignInRequest>,
            )),
        )
        .with_state(app_state)
}

#[derive(Serialize)]
pub struct OAuthOAuthCallbackResponse {
    auth_url: String,
    state: String,
}

#[derive(Deserialize, Clone)]
pub struct OAuthAuthRequest {
    pub client_id: Uuid,
    #[serde(default)]
    pub redirect_url: Option<String>,
}

#[derive(Deserialize, Clone)]
pub struct OAuthCallbackRequest {
    pub code: String,
    pub state: String,
    #[serde(default)]
    pub turnstile_token: Option<String>,
    #[serde(default)]
    pub turnstile_client_status: Option<String>,
}

impl std::fmt::Debug for OAuthCallbackRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthCallbackRequest")
            .field("code", &"[redacted]")
            .field("state", &"[redacted]")
            .field("turnstile_token", &"[redacted]")
            .field(
                "turnstile_client_status",
                &ClientStatus::normalize(self.turnstile_client_status.as_deref())
                    .map(ClientStatus::as_str),
            )
            .finish()
    }
}

/// How a new account created from an OAuth identity is checked for bots.
/// Callers say which applies, so "no token" is never mistaken for "exempt".
#[derive(Clone, Copy)]
enum OAuthSignupCheck<'a> {
    /// A web callback: verify the Turnstile token the page sent, if any.
    Turnstile {
        token: Option<&'a str>,
        context: TurnstileCheckContext,
    },
    /// Native Apple sign-in has no page to run the widget in, and already
    /// requires an Apple-signed identity token, so it is exempt.
    AppleNativeExempt {
        real_user_status: Option<i32>,
        client_app: Option<ClientApp>,
    },
}

impl OAuthSignupCheck<'_> {
    fn route(self, provider_name: &str) -> Result<&'static str, ApiError> {
        match (self, provider_name) {
            (Self::AppleNativeExempt { .. }, _) => Ok("apple_native"),
            (Self::Turnstile { .. }, "github") => Ok("oauth_github"),
            (Self::Turnstile { .. }, "google") => Ok("oauth_google"),
            (Self::Turnstile { .. }, "apple") => Ok("oauth_apple"),
            (Self::Turnstile { .. }, _) => {
                error!("Unsupported OAuth provider for signup verification");
                Err(ApiError::InternalServerError)
            }
        }
    }
}

/// What the lookup found for a verified provider identity.
enum OAuthAccountLookup {
    /// The subject is already connected; this is a sign-in.
    SignedIn(AuthenticatedOAuthUser),
    /// No account uses the email yet, so the caller may create one.
    NoAccount { email: String },
}

#[derive(Serialize)]
pub struct OAuthCallbackResponse {
    id: Uuid,
    email: String,
    access_token: String,
    refresh_token: String,
}

struct AuthenticatedOAuthUser {
    user: User,
    auth_context: AuthContext,
}

#[derive(Deserialize, Clone)]
pub struct AppleNativeSignInRequest {
    pub identity_token: String,          // JWT from Apple
    pub user_identifier: Option<String>, // Apple's unique user ID (sub) - Optional since we can extract from token
    pub given_name: Option<String>,      // First name (only provided on first sign-in)
    pub family_name: Option<String>,     // Last name (only provided on first sign-in)
    pub client_id: Uuid,                 // Your app's client ID for the project
    pub nonce: Option<String>,           // Optional nonce for preventing replay attacks
}

#[derive(Deserialize, Clone, Debug)]
struct GithubUser {
    id: i64,
    login: String,
    name: Option<String>,
    email: Option<String>,
}

#[derive(Deserialize)]
struct GithubEmail {
    email: String,
    primary: bool,
    verified: bool,
}

#[derive(Deserialize, Clone, Debug)]
struct GoogleUser {
    sub: String,
    email: String,
    email_verified: bool,
    name: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
struct AppleUser {
    sub: String,
    email: Option<String>,
    email_verified: Option<bool>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct AppleTokenResponse {
    access_token: String,
    #[allow(dead_code)]
    token_type: String,
    expires_in: u64,
    refresh_token: Option<String>,
    id_token: String,
}

impl std::fmt::Debug for AppleTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppleTokenResponse")
            .field("access_token", &"[redacted]")
            .field("token_type", &self.token_type)
            .field("expires_in", &self.expires_in)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[redacted]"),
            )
            .field("id_token", &"[redacted]")
            .finish()
    }
}

impl AppleTokenResponse {
    // Convert to OAuth2 StandardTokenResponse
    fn to_standard_token(&self) -> StandardTokenResponse<EmptyExtraTokenFields, BasicTokenType> {
        // Create the base token
        let mut token = StandardTokenResponse::new(
            oauth2::AccessToken::new(self.access_token.clone()),
            BasicTokenType::Bearer,
            EmptyExtraTokenFields {},
        );

        // Add refresh token if available
        if let Some(ref rt) = self.refresh_token {
            token.set_refresh_token(Some(oauth2::RefreshToken::new(rt.clone())));
        }

        // Add expiration
        let expires = std::time::Duration::from_secs(self.expires_in);
        token.set_expires_in(Some(&expires));

        token
    }
}

enum OAuthRedirectSelection<'a> {
    Requested(Option<&'a str>),
    // Only construct after the callback state matches and consumes server-stored state.
    ValidatedState(&'a str),
}

fn select_oauth_redirect_url<'a>(
    settings: &'a OAuthProviderSettings,
    selection: OAuthRedirectSelection<'a>,
) -> Result<&'a str, ApiError> {
    match selection {
        OAuthRedirectSelection::Requested(None) => Ok(&settings.redirect_url),
        OAuthRedirectSelection::Requested(Some(requested)) => {
            if requested == settings.redirect_url
                || settings
                    .additional_redirect_urls
                    .as_ref()
                    .is_some_and(|urls| urls.iter().any(|url| url == requested))
            {
                Ok(requested)
            } else {
                Err(ApiError::BadRequest)
            }
        }
        // Configuration may change while the user authenticates. A validated
        // callback must exchange its code with the same URL used at initiation.
        OAuthRedirectSelection::ValidatedState(redirect_url) => Ok(redirect_url),
    }
}

fn apple_token_exchange_params<'a>(
    oauth_client: &'a BasicClient,
    client_id: &'a str,
    client_secret: &'a str,
    code: &'a str,
) -> Result<[(&'static str, &'a str); 5], ApiError> {
    let redirect_uri = oauth_client
        .redirect_uri()
        .ok_or(ApiError::InternalServerError)?
        .as_str();
    Ok([
        ("client_id", client_id),
        ("client_secret", client_secret),
        ("code", code),
        ("grant_type", "authorization_code"),
        ("redirect_uri", redirect_uri),
    ])
}

async fn get_project_oauth_client(
    app_state: &AppState,
    project_id: i32,
    provider_name: &str,
    redirect_selection: OAuthRedirectSelection<'_>,
) -> Result<BasicClient, ApiError> {
    // Get project OAuth settings
    let oauth_settings = app_state
        .project_oauth_settings(project_id)?
        .ok_or_else(|| {
            error!("OAuth settings not found for project");
            ApiError::BadRequest
        })?;

    // Get provider settings based on provider name
    let (enabled, provider_settings, secret_key) = match provider_name {
        "github" => {
            let enabled = oauth_settings.github_oauth_enabled;
            let settings = oauth_settings.github_oauth_settings;
            let secret = app_state.project_oauth_secret(PROJECT_GITHUB_OAUTH_SECRET, project_id)?;
            (enabled, settings, secret)
        }
        "google" => {
            let enabled = oauth_settings.google_oauth_enabled;
            let settings = oauth_settings.google_oauth_settings;
            let secret = app_state.project_oauth_secret(PROJECT_GOOGLE_OAUTH_SECRET, project_id)?;
            (enabled, settings, secret)
        }
        "apple" => {
            let enabled = oauth_settings.apple_oauth_enabled;
            let mut apple_settings = oauth_settings.apple_oauth_settings.clone();

            // For web-based Apple OAuth flow, append .services to the client ID
            // This is because Apple requires Services ID for web flow, not App ID
            if let Some(ref mut settings) = apple_settings {
                if !settings.client_id.ends_with(".services") {
                    settings.client_id = format!("{}.services", settings.client_id);
                    debug!("Modified Apple client ID for OAuth client");
                }
            }

            let secret = app_state.project_oauth_secret(PROJECT_APPLE_OAUTH_SECRET, project_id)?;

            // Convert AppleOAuthSettings to OAuthProviderSettings for the tuple
            let standard_settings = apple_settings.as_ref().map(|apple| OAuthProviderSettings {
                client_id: apple.client_id.clone(),
                redirect_url: apple.redirect_url.clone(),
                additional_redirect_urls: apple.additional_redirect_urls.clone(),
            });

            (enabled, standard_settings, secret)
        }
        _ => {
            error!("Unsupported OAuth provider");
            return Err(ApiError::BadRequest);
        }
    };

    // Verify OAuth is enabled for this provider
    if !enabled {
        error!("OAuth is not enabled for this project");
        return Err(ApiError::BadRequest);
    }

    // Get provider settings
    let provider_settings = provider_settings.ok_or_else(|| {
        error!("OAuth settings not configured");
        ApiError::BadRequest
    })?;

    // Reject unlisted requested URLs before decrypting credentials, generating
    // provider authorization parameters, or allocating one-time state.
    let redirect_url = select_oauth_redirect_url(&provider_settings, redirect_selection)?;

    // Get and decrypt client secret
    let secret = secret_key.ok_or_else(|| {
        error!("OAuth secret not found");
        ApiError::BadRequest
    })?;

    let secret_key = SecretKey::from_slice(&app_state.enclave_key).map_err(|_| {
        error!("Failed to create secret key from enclave key");
        ApiError::InternalServerError
    })?;

    let client_secret = String::from_utf8(
        decrypt_with_key(&secret_key, &secret.secret_enc).map_err(|_| {
            error!("Failed to decrypt OAuth client secret");
            ApiError::InternalServerError
        })?,
    )
    .map_err(|_| {
        error!("Failed to parse decrypted OAuth client secret as UTF-8");
        ApiError::InternalServerError
    })?;

    // Get the OAuth provider
    let oauth_provider = app_state
        .oauth_manager
        .get_provider(provider_name)
        .ok_or_else(|| {
            error!("OAuth provider not initialized");
            ApiError::InternalServerError
        })?;

    // For Apple, generate a JWT client secret instead of using the raw key
    if provider_name == "apple" {
        debug!("Generating Apple JWT client secret");

        // Get the Apple settings
        let apple_settings = oauth_settings
            .apple_oauth_settings
            .as_ref()
            .ok_or_else(|| {
                error!("Apple OAuth settings not configured");
                ApiError::BadRequest
            })?;

        // The client_secret is the private key in base64 - decode it first
        let private_key_pem = base64::engine::general_purpose::STANDARD
            .decode(&client_secret)
            .map_err(|_e| {
                error!("Failed to base64 decode the Apple private key");
                ApiError::InternalServerError
            })?;

        // Convert to UTF-8 string as it should be a PEM-encoded private key
        let private_key_pem_str = String::from_utf8(private_key_pem).map_err(|_e| {
            error!("Failed to convert Apple private key to string");
            ApiError::InternalServerError
        })?;

        // Make sure client_id for JWT includes .services suffix
        let client_id_with_services = if !apple_settings.client_id.ends_with(".services") {
            format!("{}.services", apple_settings.client_id)
        } else {
            apple_settings.client_id.clone()
        };

        // Check that Team ID and Key ID are configured
        let team_id = apple_settings.team_id.as_ref().ok_or_else(|| {
            error!("Apple OAuth Team ID is not configured");
            ApiError::BadRequest
        })?;

        let key_id = apple_settings.key_id.as_ref().ok_or_else(|| {
            error!("Apple OAuth Key ID is not configured");
            ApiError::BadRequest
        })?;

        // Generate the JWT client secret
        let client_secret_jwt = generate_apple_client_secret(
            team_id,
            key_id,
            &private_key_pem_str,
            &client_id_with_services,
        )
        .map_err(|_e| {
            error!("Failed to generate Apple client secret JWT");
            ApiError::InternalServerError
        })?;

        debug!("Building Apple OAuth client");

        // Use the same client ID for the OAuth client as in the JWT's sub claim
        let client_id_for_client = client_id_with_services.clone();

        // Build and return the client with the JWT as client_secret
        // Important: Use the same client ID with .services suffix for building the client
        oauth_provider
            .build_client(
                client_id_for_client, // Use the same client ID as in the JWT
                client_secret_jwt,
                redirect_url.to_string(),
            )
            .await
            .map_err(|_| {
                error!("Failed to build Apple OAuth client");
                ApiError::InternalServerError
            })
    } else {
        // For other providers, use the client_secret as-is
        oauth_provider
            .build_client(
                provider_settings.client_id.clone(),
                client_secret,
                redirect_url.to_string(),
            )
            .await
            .map_err(|_| ApiError::InternalServerError)
    }
}

pub async fn initiate_oauth(
    State(app_state): State<Arc<AppState>>,
    Decrypted(auth_request): Decrypted<OAuthAuthRequest>,
    Extension(session_id): Extension<TransportSession>,
    provider_name: &str,
) -> Result<Response, ApiError> {
    // Get project
    let project = app_state
        .get_org_project_by_client_id(auth_request.client_id)
        .map_err(|_| ApiError::BadRequest)?;

    // Get OAuth client for this project
    let oauth_client = get_project_oauth_client(
        &app_state,
        project.id,
        provider_name,
        OAuthRedirectSelection::Requested(auth_request.redirect_url.as_deref()),
    )
    .await?;

    // Get the OAuth provider
    let oauth_provider = app_state
        .oauth_manager
        .get_provider(provider_name)
        .ok_or_else(|| {
            error!("OAuth provider not initialized");
            ApiError::InternalServerError
        })?;

    // Every authorization carries a provider-verified authorization-code
    // binding to the transport session that initiated it.
    let authorization = match provider_name {
        "github" => {
            oauth_provider
                .as_github()
                .ok_or(ApiError::InternalServerError)?
                .generate_bound_authorize_url(&oauth_client)
                .await
        }
        "google" => {
            oauth_provider
                .as_google()
                .ok_or(ApiError::InternalServerError)?
                .generate_bound_authorize_url(&oauth_client)
                .await
        }
        "apple" => {
            oauth_provider
                .as_apple()
                .ok_or(ApiError::InternalServerError)?
                .generate_bound_authorize_url(&oauth_client)
                .await
        }
        _ => return Err(ApiError::InternalServerError),
    };
    let initial_url = authorization.auth_url;
    let csrf_token = authorization.csrf_token;

    // Snapshot the actual callback even when the caller omitted redirect_url.
    // Callbacks must not pick up a subsequently changed project default.
    let state = OAuthState {
        csrf_token: csrf_token.secret().clone(),
        client_id: project.client_id,
        redirect_url: oauth_client
            .redirect_uri()
            .ok_or(ApiError::InternalServerError)?
            .as_str()
            .to_string(),
    };

    // Store the complete state in the provider
    oauth_provider
        .store_state_for_session(
            csrf_token.secret(),
            state.clone(),
            session_id.session_id(),
            authorization.code_binding,
        )
        .await
        .map_err(|_| ApiError::TooManyRequests)?;

    let state_json = serde_json::to_string(&state).map_err(|_| ApiError::InternalServerError)?;
    let state_base64 = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(state_json);

    // Replace the CSRF token in the URL with our encoded state
    let auth_url = initial_url.replace(csrf_token.secret(), &state_base64);

    let response = OAuthOAuthCallbackResponse {
        auth_url,
        state: state_base64,
    };
    encrypt_response(&app_state, &session_id, &response).await
}

pub async fn oauth_callback(
    account: AccountDiagnostic,
    State(app_state): State<Arc<AppState>>,
    headers: HeaderMap,
    Decrypted(callback_request): Decrypted<OAuthCallbackRequest>,
    Extension(session_id): Extension<TransportSession>,
    provider_name: &str,
) -> Result<Response, ApiError> {
    debug!("Received OAuth callback code and state");
    // Decode and parse the state
    let state_json = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(&callback_request.state)
        .map_err(|_| {
            error!("Could not decode OAuth state");
            ApiError::BadRequest
        })?;
    debug!("Parsed state from request");
    let state: OAuthState = serde_json::from_slice(&state_json).map_err(|_| {
        error!("Could not parse OAuth state");
        ApiError::BadRequest
    })?;
    debug!("Converted state to OAuthState");

    // Get the OAuth provider
    let oauth_provider = app_state
        .oauth_manager
        .get_provider(provider_name)
        .ok_or_else(|| {
            error!("OAuth provider not initialized");
            ApiError::InternalServerError
        })?;

    // Validate and atomically consume the complete state so a successful match is one-time.
    // A mismatched state is left in the store for the legitimate callback.
    let Some(code_binding) = oauth_provider
        .consume_state_for_session(&state, session_id.session_id())
        .await
    else {
        error!("Invalid state in OAuth callback");
        return Err(ApiError::BadRequest);
    };

    let (pkce_verifier, apple_nonce) = match (provider_name, code_binding) {
        ("github" | "google", OAuthCodeBinding::Pkce(verifier)) => (Some(verifier), None),
        ("apple", OAuthCodeBinding::AppleNonce(nonce)) => (None, Some(nonce)),
        _ => return Err(ApiError::InternalServerError),
    };

    // Get project (we can trust the client_id now since we validated it against our stored state)
    debug!("Resolving project from validated OAuth state");
    let project = app_state
        .get_org_project_by_client_id(state.client_id)
        .map_err(|_| {
            error!("Could not resolve OAuth project");
            ApiError::BadRequest
        })?;

    // Get OAuth client for this project
    let oauth_client = get_project_oauth_client(
        &app_state,
        project.id,
        provider_name,
        OAuthRedirectSelection::ValidatedState(&state.redirect_url),
    )
    .await?;

    // Exchange the code for an access token
    debug!("Exchanging authorization code for access token with provider: {provider_name}");
    // Return both the token and the ID token for Apple
    let (token, apple_id_token): (
        StandardTokenResponse<EmptyExtraTokenFields, BasicTokenType>,
        Option<String>,
    ) = if provider_name == "apple" {
        debug!("Setting up Apple token exchange");

        // Perform the token exchange
        let token_url = "https://appleid.apple.com/auth/token";

        let client = oauth_http_client();

        // Get the parameters from the OAuth client
        let client_id = oauth_client.client_id().as_str();

        // We need to regenerate the JWT here
        // First get the project OAuth settings again
        let oauth_settings = app_state
            .project_oauth_settings(project.id)?
            .ok_or_else(|| {
                error!("OAuth settings not found for project");
                ApiError::BadRequest
            })?;

        // Then get the Apple-specific settings
        let apple_settings = oauth_settings
            .apple_oauth_settings
            .as_ref()
            .ok_or_else(|| {
                error!("Apple OAuth settings not configured");
                ApiError::BadRequest
            })?;

        // Decrypt the private key again
        let secret = app_state
            .project_oauth_secret(PROJECT_APPLE_OAUTH_SECRET, project.id)?
            .ok_or_else(|| {
                error!("Apple OAuth secret not found");
                ApiError::BadRequest
            })?;

        let secret_key = SecretKey::from_slice(&app_state.enclave_key).map_err(|_| {
            error!("Failed to create secret key from enclave key");
            ApiError::InternalServerError
        })?;

        let client_secret_raw = String::from_utf8(
            decrypt_with_key(&secret_key, &secret.secret_enc).map_err(|_| {
                error!("Failed to decrypt OAuth client secret");
                ApiError::InternalServerError
            })?,
        )
        .map_err(|_| {
            error!("Failed to parse decrypted OAuth client secret as UTF-8");
            ApiError::InternalServerError
        })?;

        // The client_secret is the private key in base64 - decode it first
        let private_key_pem = base64::engine::general_purpose::STANDARD
            .decode(&client_secret_raw)
            .map_err(|_e| {
                error!("Failed to base64 decode the Apple private key");
                ApiError::InternalServerError
            })?;

        // Convert to UTF-8 string as it should be a PEM-encoded private key
        let private_key_pem_str = String::from_utf8(private_key_pem).map_err(|_e| {
            error!("Failed to convert Apple private key to string");
            ApiError::InternalServerError
        })?;

        // Make sure client_id for JWT includes .services suffix
        let client_id_with_services = if !apple_settings.client_id.ends_with(".services") {
            format!("{}.services", apple_settings.client_id)
        } else {
            apple_settings.client_id.clone()
        };

        // Check that Team ID and Key ID are configured for token exchange
        let team_id = apple_settings.team_id.as_ref().ok_or_else(|| {
            error!("Apple OAuth Team ID is not configured for token exchange");
            ApiError::BadRequest
        })?;

        let key_id = apple_settings.key_id.as_ref().ok_or_else(|| {
            error!("Apple OAuth Key ID is not configured for token exchange");
            ApiError::BadRequest
        })?;

        // Generate the JWT client secret
        let client_secret = generate_apple_client_secret(
            team_id,
            key_id,
            &private_key_pem_str,
            &client_id_with_services,
        )
        .map_err(|_e| {
            error!("Failed to generate Apple client secret JWT");
            ApiError::InternalServerError
        })?;

        // Make sure the client_id parameter matches what's in the JWT's sub claim
        // Apple requires these to be exactly the same
        // - client_id parameter must match JWT's sub claim exactly
        let client_id_param = if apple_settings.client_id.ends_with(".services") {
            // Settings already have .services suffix
            client_id
        } else {
            // Use the same value with .services suffix that we used in the JWT
            client_id_with_services.as_str()
        };

        // Build the form data for the token request
        let params = apple_token_exchange_params(
            &oauth_client,
            client_id_param,
            &client_secret,
            &callback_request.code,
        )?;

        // Create the request
        let request = client
            .post(token_url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .form(&params);

        // Send the request
        let response = request.send().await.map_err(|_| {
            error!("Apple token request failed");
            ApiError::InternalServerError
        })?;

        // Check the response
        let status = response.status();

        // Check if successful
        if !status.is_success() {
            error!(
                "Apple OAuth token exchange returned non-success status: {}",
                status
            );

            return Err(ApiError::InternalServerError);
        }

        // Parse the successful response with a bounded reader
        let token_bytes = read_body_limited(response, MAX_OAUTH_RESPONSE_BYTES)
            .await
            .map_err(|_| {
                error!("Failed to read Apple token response");
                ApiError::InternalServerError
            })?;

        // Parse the JSON using our custom AppleTokenResponse struct
        let apple_token: AppleTokenResponse =
            serde_json::from_slice(&token_bytes).map_err(|e| {
                error!(
                    "Failed to parse Apple token response: {}",
                    JsonErrorSummary(&e)
                );
                ApiError::InternalServerError
            })?;

        debug!("Successfully parsed Apple token response");

        // Convert AppleTokenResponse to StandardTokenResponse
        let token = apple_token.to_standard_token();

        // Extract id_token for return
        let id_token = apple_token.id_token;

        // Return both the token and the ID token
        (token, Some(id_token))
    } else {
        // For other providers, use the shared hardened OAuth client
        let http_client = oauth_http_client();
        // The code is exchanged only with this session's PKCE verifier.
        let exchange = oauth_client
            .exchange_code(AuthorizationCode::new(callback_request.code.clone()))
            .set_pkce_verifier(pkce_verifier.ok_or(ApiError::InternalServerError)?);
        let token = exchange
            .request_async(&|request: oauth2::HttpRequest| {
                let http_client = http_client.clone();
                async move {
                    let method = request.method().clone();
                    let url = request.uri().to_string();
                    let mut builder = http_client.request(method, url);
                    for (name, value) in request.headers() {
                        builder = builder.header(name, value);
                    }
                    let response = builder
                        .body(request.into_body())
                        .send()
                        .await
                        .map_err(BodyReadError::Transport)?;
                    let status = response.status();
                    let headers = response.headers().clone();
                    let body = read_body_limited(response, MAX_OAUTH_RESPONSE_BYTES).await?;
                    let mut http_response = oauth2::http::Response::new(body);
                    *http_response.status_mut() = status;
                    *http_response.headers_mut() = headers;
                    Ok::<oauth2::HttpResponse, BodyReadError>(http_response)
                }
            })
            .await
            .map_err(|e| {
                match &e {
                    // Error descriptions, JSON paths, URLs and raw bodies can
                    // contain untrusted or credential-bearing provider data.
                    RequestTokenError::Parse(parse_error, _) => error!(
                        "Failed to parse OAuth token response: {}",
                        JsonErrorSummary(parse_error.inner())
                    ),
                    RequestTokenError::Request(_) => error!("OAuth token request failed"),
                    _ => error!("OAuth token exchange failed"),
                }
                ApiError::InternalServerError
            })?;

        // No ID token for non-Apple providers
        (token, None)
    };

    debug!("Successfully obtained {provider_name} token");
    let access_token = token.access_token().secret().to_string();
    let client_app = ClientApp::from_headers(&headers);
    let signup_check = OAuthSignupCheck::Turnstile {
        token: callback_request.turnstile_token.as_deref(),
        context: TurnstileCheckContext::new(
            callback_request.turnstile_client_status.as_deref(),
            client_app,
        ),
    };

    // Fetch user information and find or create the user
    let authenticated_user = match provider_name {
        "github" => {
            debug!("Access token obtained, fetching GitHub user");
            // Get GitHub provider for GitHub-specific operations
            let github_provider = oauth_provider.as_github().ok_or_else(|| {
                error!("Failed to get GithubProvider");
                ApiError::InternalServerError
            })?;
            let github_user = match fetch_github_user(&access_token, github_provider).await {
                Ok(user) => {
                    debug!("Successfully fetched GitHub user");
                    user
                }
                Err(e) => {
                    error!("Failed to fetch GitHub user");
                    return Err(e);
                }
            };

            find_or_create_user_from_oauth(
                &app_state,
                github_user.email.clone(),
                github_user.id.to_string(),
                "github",
                access_token,
                github_user.name.clone().or(Some(github_user.login.clone())),
                project.id,
                signup_check,
            )
            .await?
        }
        "google" => {
            debug!("Access token obtained, fetching Google user");
            // Get Google provider for Google-specific operations
            let google_provider = oauth_provider.as_google().ok_or_else(|| {
                error!("Failed to get GoogleProvider");
                ApiError::InternalServerError
            })?;
            let google_user = match fetch_google_user(&access_token, google_provider).await {
                Ok(user) => {
                    debug!("Successfully fetched Google user");
                    user
                }
                Err(e) => {
                    error!("Failed to fetch Google user");
                    return Err(e);
                }
            };

            find_or_create_user_from_oauth(
                &app_state,
                Some(google_user.email.clone()),
                google_user.sub.clone(),
                "google",
                access_token,
                google_user.name.clone(),
                project.id,
                signup_check,
            )
            .await?
        }
        "apple" => {
            debug!("Access token obtained, processing Apple ID token");

            // Verify we have a valid Apple provider
            let _apple_provider = oauth_provider.as_apple().ok_or_else(|| {
                error!("Failed to get AppleProvider");
                ApiError::InternalServerError
            })?;

            // Get project OAuth settings first
            let oauth_settings =
                app_state
                    .project_oauth_settings(project.id)?
                    .ok_or_else(|| {
                        error!("OAuth settings not found for project");
                        ApiError::BadRequest
                    })?;

            // Get Apple client ID from project OAuth settings
            let mut client_id = oauth_settings
                .apple_oauth_settings
                .ok_or_else(|| {
                    error!("Apple OAuth settings not configured");
                    ApiError::BadRequest
                })?
                .client_id;

            // For web-based OAuth flow, append .services to the client ID
            // This is because Apple requires Services ID for web flow, not App ID
            if !client_id.ends_with(".services") {
                client_id = format!("{}.services", client_id);
                debug!("Modified Apple client ID for web flow");
            }

            // For Apple, we need to extract the ID token from the token exchange response
            debug!("Processing Apple OAuth token response to get ID token");

            // Get the ID token that was returned directly from the token exchange
            // Use unwrap_or_default instead of a match since we know it exists
            let id_token = apple_id_token.ok_or_else(|| {
                error!("Missing Apple ID token that should have been returned from token exchange");
                ApiError::InternalServerError
            })?;

            // Verify the token just like we do for native sign-in
            let apple_user = match fetch_apple_user(
                &app_state,
                &id_token,
                &client_id,
                apple_nonce
                    .as_ref()
                    .ok_or(ApiError::InternalServerError)?
                    .as_str(),
            )
            .await
            {
                Ok(user) => {
                    debug!("Successfully verified Apple ID token");
                    user
                }
                Err(e) => {
                    error!("Failed to verify Apple ID token");
                    return Err(e);
                }
            };

            let sub = apple_user.sub.clone();
            // For Apple web flow, use the refresh token if available, otherwise empty string
            let token_to_store = token
                .refresh_token()
                .map(|rt| rt.secret().to_string())
                .unwrap_or_else(|| "".to_string());

            find_or_create_user_from_oauth(
                &app_state,
                apple_user.email.clone(),
                sub,
                "apple",
                token_to_store,
                apple_user.name.clone(),
                project.id,
                signup_check,
            )
            .await?
        }
        _ => {
            error!("Unsupported provider");
            return Err(ApiError::InternalServerError);
        }
    };

    let client_app = client_app.map(|app| app.as_str().to_owned());
    let auth_response =
        oauth_callback_response(&app_state, &authenticated_user, client_app, account)?;
    encrypt_response(&app_state, &session_id, &auth_response).await
}

async fn fetch_github_user(
    access_token: &str,
    github_provider: &GithubProvider,
) -> Result<GithubUser, ApiError> {
    fetch_github_user_from_urls(
        access_token,
        &github_provider.user_info_url,
        "https://api.github.com/user/emails",
    )
    .await
}

async fn fetch_github_user_from_urls(
    access_token: &str,
    user_url: &str,
    emails_url: &str,
) -> Result<GithubUser, ApiError> {
    let client = oauth_http_client();

    debug!("Sending request to GitHub API");
    let response = client
        .get(user_url)
        .header("Authorization", format!("token {}", access_token))
        .header("User-Agent", "OpenSecret")
        .send()
        .await
        .map_err(|_| {
            error!("Failed to send request to GitHub API");
            ApiError::InternalServerError
        })?;

    let status = response.status();
    debug!("GitHub API response status: {}", status);

    if !status.is_success() {
        error!(
            "GitHub API returned non-success status: {} {}",
            status,
            status.canonical_reason().unwrap_or("")
        );
        return Err(ApiError::InternalServerError);
    }

    let user_body = read_body_limited(response, MAX_OAUTH_RESPONSE_BYTES)
        .await
        .map_err(|_| {
            error!("Failed to read GitHub user response body");
            ApiError::InternalServerError
        })?;

    let mut github_user: GithubUser = serde_json::from_slice(&user_body).map_err(|e| {
        error!("Failed to parse GitHub user JSON: {}", JsonErrorSummary(&e));
        ApiError::InternalServerError
    })?;

    // The public profile's email has no verification flag. Ignore it even if
    // the separate email lookup fails: only an existing linked subject can
    // sign in without an email; new accounts require a verified address.
    github_user.email = None;
    debug!("Fetching GitHub user emails");
    let emails_response = match client
        .get(emails_url)
        .header("Authorization", format!("token {}", access_token))
        .header("User-Agent", "OpenSecret")
        .send()
        .await
    {
        Ok(response) => response,
        Err(_) => {
            error!("Failed to send request for GitHub user emails");
            return Ok(github_user);
        }
    };

    let emails_status = emails_response.status();

    if !emails_status.is_success() {
        error!(
            "GitHub API returned non-success status for emails: {} {}",
            emails_status,
            emails_status.canonical_reason().unwrap_or("")
        );
        return Ok(github_user);
    }

    let emails_body = match read_body_limited(emails_response, MAX_OAUTH_RESPONSE_BYTES).await {
        Ok(body) => body,
        Err(_) => {
            error!("Failed to read GitHub emails response body");
            return Ok(github_user);
        }
    };

    let emails: Vec<GithubEmail> = match serde_json::from_slice(&emails_body) {
        Ok(emails) => emails,
        Err(e) => {
            error!(
                "Failed to parse GitHub emails JSON: {}",
                JsonErrorSummary(&e)
            );
            return Ok(github_user);
        }
    };

    Ok(github_user_with_verified_email(github_user, emails))
}

fn github_user_with_verified_email(mut user: GithubUser, emails: Vec<GithubEmail>) -> GithubUser {
    user.email = emails
        .into_iter()
        .find(|email| email.primary && email.verified && !email.email.trim().is_empty())
        .map(|email| email.email);

    user
}

fn verified_apple_email(
    email: Option<&str>,
    email_verified: Option<bool>,
) -> Result<&str, ApiError> {
    match (email, email_verified) {
        (Some(email), Some(true)) if !email.trim().is_empty() => Ok(email),
        _ => {
            error!("No verified email found in Apple identity token for new user");
            Err(ApiError::NoEmailFound)
        }
    }
}

async fn fetch_google_user(
    access_token: &str,
    google_provider: &GoogleProvider,
) -> Result<GoogleUser, ApiError> {
    let google_user =
        fetch_google_user_from_url(access_token, &google_provider.user_info_url).await?;

    // Ensure email is present and verified
    if google_user.email.is_empty() || !google_user.email_verified {
        error!("Google user email is not present or not verified");
        return Err(ApiError::BadRequest);
    }

    Ok(google_user)
}

async fn fetch_google_user_from_url(
    access_token: &str,
    user_url: &str,
) -> Result<GoogleUser, ApiError> {
    let client = oauth_http_client();

    debug!("Sending request to Google API");
    let response = client
        .get(user_url)
        .header(AUTHORIZATION, format!("Bearer {}", access_token))
        .send()
        .await
        .map_err(|_| {
            error!("Failed to send request to Google API");
            ApiError::InternalServerError
        })?;

    let status = response.status();
    if !status.is_success() {
        error!("Google API returned non-success status: {}", status);
        return Err(ApiError::InternalServerError);
    }

    let body = read_body_limited(response, MAX_OAUTH_RESPONSE_BYTES)
        .await
        .map_err(|_| {
            error!("Failed to read Google user response body");
            ApiError::InternalServerError
        })?;

    let google_user: GoogleUser = serde_json::from_slice(&body).map_err(|_| {
        error!("Failed to parse Google user JSON");
        ApiError::InternalServerError
    })?;

    Ok(google_user)
}

async fn fetch_apple_user(
    app_state: &AppState,
    id_token: &str,
    client_id: &str,
    expected_nonce: &str,
) -> Result<AppleUser, ApiError> {
    debug!("Parsing and validating Apple ID token");

    // A redirect callback passes the nonce generated for its exact state and
    // session; the provider-signed ID token must carry it.
    let claims = validate_apple_native_token(
        &app_state.apple_jwt_verifier,
        id_token,
        client_id,
        Some(expected_nonce),
    )
    .await?;

    // Create an AppleUser from the claims
    let apple_user = AppleUser {
        sub: claims.sub,
        email: claims.email,
        email_verified: claims.email_verified,
        name: None, // Apple doesn't include name in JWT, name comes from frontend
    };

    // Check if we have an email and it's verified
    if let Some(email) = &apple_user.email {
        if !email.is_empty() && apple_user.email_verified.unwrap_or(false) {
            return Ok(apple_user);
        }
    }

    // If we reach here, we either don't have an email or it's not verified
    error!("Apple user email is not present or not verified");
    Err(ApiError::NoEmailFound)
}

fn authenticated_oauth_user(
    app_state: &AppState,
    user: User,
    provider_name: &str,
    provider_user_id: &str,
) -> Result<AuthenticatedOAuthUser, ApiError> {
    let auth_context = app_state
        .oauth_auth_context_for_user(&user, provider_name, provider_user_id)
        .map_err(|_| {
            error!("Failed to compute OAuth auth context");
            ApiError::InternalServerError
        })?;

    app_state
        .verify_seed_wrap_for_auth_context(&user, &auth_context)
        .map_err(|_| {
            error!("OAuth seed wrap verification failed");
            ApiError::Unauthorized
        })?;

    Ok(AuthenticatedOAuthUser { user, auth_context })
}

fn oauth_callback_response(
    app_state: &AppState,
    authenticated_user: &AuthenticatedOAuthUser,
    client_app: Option<String>,
    account: AccountDiagnostic,
) -> Result<OAuthCallbackResponse, ApiError> {
    let (_sid, access_token, refresh_token) = issue_durable_user_tokens(
        &authenticated_user.user,
        &authenticated_user.auth_context,
        app_state,
        client_app,
        UserSessionIssuanceGuard::None,
    )
    .inspect_err(|_| {
        error!("Failed to generate OAuth session tokens");
    })?;

    account.authenticated(&authenticated_user.user, AccountAuth::OAuth);
    Ok(OAuthCallbackResponse {
        id: authenticated_user.user.get_id(),
        email: authenticated_user
            .user
            .get_email()
            .expect("OAuth user must have email")
            .to_string(),
        access_token: access_token.token,
        refresh_token: refresh_token.token,
    })
}

#[allow(clippy::too_many_arguments)]
async fn find_or_create_user_from_oauth(
    app_state: &AppState,
    email: Option<String>,
    provider_user_id: String,
    provider_name: &str,
    access_token: String,
    user_name: Option<String>,
    project_id: i32,
    signup_check: OAuthSignupCheck<'_>,
) -> Result<AuthenticatedOAuthUser, ApiError> {
    let provider = app_state
        .db
        .get_oauth_provider_by_name(provider_name)
        .map_err(|_| {
            error!("Failed to get OAuth provider");
            ApiError::InternalServerError
        })?
        .ok_or_else(|| {
            error!("OAuth provider not found");
            ApiError::InternalServerError
        })?;

    let lookup = || {
        lookup_oauth_account(
            app_state,
            &provider,
            email.clone(),
            &provider_user_id,
            provider_name,
            &access_token,
            project_id,
        )
    };

    let email = match lookup().await? {
        OAuthAccountLookup::SignedIn(user) => return Ok(user),
        OAuthAccountLookup::NoAccount { email } => email,
    };

    // Only a request that is about to create an account reaches Cloudflare.
    let route = signup_check.route(provider_name)?;
    let signup_outcome = match signup_check {
        OAuthSignupCheck::Turnstile { token, context } => {
            app_state
                .turnstile
                .verify_and_enforce(
                    route,
                    token,
                    crate::turnstile::ACTION_OAUTH_CALLBACK,
                    context,
                )
                .await?
        }
        OAuthSignupCheck::AppleNativeExempt {
            real_user_status,
            client_app,
        } => app_state
            .turnstile
            .record_exempt(route, client_app, real_user_status),
    };

    // Generate private key for new user
    let user_seed_words = generate_twelve_word_seed(app_state.aws_credential_manager.clone())
        .await
        .map_err(|_e| ApiError::InternalServerError)?
        .to_string();

    // Create new user
    let new_user =
        NewUser::new(Some(email), None, project_id).with_name(user_name.unwrap_or_default());

    let encrypted_access_token = if !access_token.is_empty() {
        encrypt_access_token(app_state, &access_token).await?
    } else {
        Vec::new()
    };

    let user = match app_state.create_user_with_oauth_seed_wrap(
        new_user,
        provider.id,
        provider_name,
        &provider_user_id,
        encrypted_access_token,
        user_seed_words.as_bytes(),
    ) {
        Ok(user) => user,
        // Another request created an account for this email after the lookup
        // above, which the signup check's network call makes more likely.
        // Answer the way the lookup would have if it had run second.
        Err(crate::Error::UserAlreadyExists) => {
            return match lookup().await? {
                OAuthAccountLookup::SignedIn(user) => Ok(user),
                OAuthAccountLookup::NoAccount { .. } => {
                    error!("OAuth account email conflicted but no account was found");
                    Err(ApiError::InternalServerError)
                }
            };
        }
        Err(_) => {
            error!("Failed to create new OAuth user and seed wrap");
            return Err(ApiError::InternalServerError);
        }
    };

    save_signup_check_best_effort(app_state.db.as_ref(), user.uuid, signup_outcome);

    // Handle new user registration
    handle_new_user_registration(app_state, &user, false).await?;

    authenticated_oauth_user(app_state, user, provider_name, &provider_user_id)
}

/// Signs in an existing provider connection, refuses an email that already
/// belongs to an unlinked account, and otherwise reports that no account
/// exists. Writes nothing except the existing connection's refreshed token.
async fn lookup_oauth_account(
    app_state: &AppState,
    provider: &OAuthProvider,
    email: Option<String>,
    provider_user_id: &str,
    provider_name: &str,
    access_token: &str,
    project_id: i32,
) -> Result<OAuthAccountLookup, ApiError> {
    if let Some(existing_connection) = app_state
        .db
        .get_project_user_oauth_connection_by_provider_subject(
            provider.id,
            provider_user_id,
            project_id,
        )
        .map_err(|_| {
            error!("Failed to get OAuth connection for verified provider subject");
            ApiError::InternalServerError
        })?
    {
        let user = app_state.db.get_user_by_uuid(existing_connection.user_id)?;
        if user.project_id != project_id {
            error!("OAuth connection user belongs to a different project");
            return Err(ApiError::Unauthorized);
        }

        update_provider_connection(app_state, &existing_connection, access_token).await?;
        return authenticated_oauth_user(app_state, user, provider_name, provider_user_id)
            .map(OAuthAccountLookup::SignedIn);
    }

    let email = email
        .filter(|email| !email.trim().is_empty())
        .ok_or_else(|| {
            error!("No valid email found for new OAuth user");
            ApiError::NoEmailFound
        })?;

    match app_state.db.get_user_by_email(email.clone(), project_id) {
        Ok(existing_user) => {
            let existing_connection = app_state
                .db
                .get_user_oauth_connection_by_user_and_provider(existing_user.uuid, provider.id)
                .map_err(|_| {
                    error!("Failed to get existing OAuth connection");
                    ApiError::InternalServerError
                })?;

            if existing_connection.is_some() {
                error!("Existing OAuth connection does not match the verified subject");
            } else {
                error!("Existing user has no connection to this provider");
            }
            Err(ApiError::UserExistsNotLinked)
        }
        Err(DBError::UserNotFound) => Ok(OAuthAccountLookup::NoAccount { email }),
        Err(_) => {
            error!("Database error when fetching user");
            Err(ApiError::InternalServerError)
        }
    }
}

/// Handler for Apple native sign-in (iOS Sign in with Apple)
pub async fn handle_apple_native_signin(
    account: AccountDiagnostic,
    State(app_state): State<Arc<AppState>>,
    headers: HeaderMap,
    Decrypted(request): Decrypted<AppleNativeSignInRequest>,
    Extension(session_id): Extension<TransportSession>,
) -> Result<Response, ApiError> {
    let client_app = ClientApp::from_headers(&headers);
    let session_client_app = client_app.map(|app| app.as_str().to_owned());
    debug!("Handling Apple native sign-in");

    // Get project
    let project = app_state
        .get_org_project_by_client_id(request.client_id)
        .map_err(|_| ApiError::BadRequest)?;

    // Get project OAuth settings
    let oauth_settings = app_state
        .project_oauth_settings(project.id)?
        .ok_or_else(|| {
            error!("OAuth settings not found for project");
            ApiError::BadRequest
        })?;

    // Verify Apple OAuth is enabled
    if !oauth_settings.apple_oauth_enabled {
        error!("Apple OAuth is not enabled for this project");
        return Err(ApiError::BadRequest);
    }

    // Get Apple client ID from project settings
    let apple_oauth_settings = oauth_settings.apple_oauth_settings.ok_or_else(|| {
        error!("Apple OAuth settings not configured");
        ApiError::BadRequest
    })?;

    // Verify the Apple JWT token using the shared verifier with nonce if provided
    debug!("Verifying Apple identity token");
    let claims = app_state
        .apple_jwt_verifier
        .verify_token_for_audiences(
            &request.identity_token,
            &apple_oauth_settings.native_client_ids(),
            request.nonce.as_deref(),
        )
        .await?;

    // If user_identifier is provided, verify it matches the sub from the token
    if let Some(user_id) = &request.user_identifier {
        if *user_id != claims.sub {
            error!("User identifier mismatch in Apple token");
            return Err(ApiError::BadRequest);
        }
    }

    // Use the sub claim from the token as the verified user identifier
    let verified_user_id = claims.sub.clone();

    // Get the Apple provider from the database
    let apple_provider = app_state
        .db
        .get_oauth_provider_by_name("apple")
        .map_err(|_| {
            error!("Failed to get Apple OAuth provider");
            ApiError::InternalServerError
        })?
        .ok_or_else(|| {
            error!("Apple OAuth provider not found");
            ApiError::InternalServerError
        })?;

    // For Apple native flow, we don't need to store any tokens
    // The iOS device handles authentication and token management
    let access_token = "".to_string(); // Empty string instead of storing the ID token

    if let Some(connection) = app_state
        .db
        .get_project_user_oauth_connection_by_provider_subject(
            apple_provider.id,
            &verified_user_id,
            project.id,
        )
        .map_err(|_| {
            error!("Failed to get Apple OAuth connection for verified subject");
            ApiError::InternalServerError
        })?
    {
        debug!("Found existing Apple OAuth connection");

        let user = app_state.db.get_user_by_uuid(connection.user_id)?;
        if user.project_id != project.id {
            error!("Apple OAuth connection user belongs to a different project");
            return Err(ApiError::Unauthorized);
        }

        update_provider_connection(&app_state, &connection, &access_token).await?;

        let authenticated_user =
            authenticated_oauth_user(&app_state, user, "apple", &verified_user_id)?;
        let auth_response =
            oauth_callback_response(&app_state, &authenticated_user, session_client_app, account)?;

        debug!("Apple sign-in successful for existing user");
        return encrypt_response(&app_state, &session_id, &auth_response).await;
    }

    // If we get here, user doesn't exist - need to create new user
    debug!("No existing Apple OAuth connection; creating new user");

    // Apple may omit email on subsequent authorizations. A previously linked
    // subject can sign in above, but a new account must use an email verified
    // in the signed identity token, never the client-provided fallback.
    let email = verified_apple_email(claims.email.as_deref(), claims.email_verified)?.to_string();

    // Construct a name from given_name and family_name if provided
    // and ensure it's None if empty or just whitespace
    let user_name = match (request.given_name.clone(), request.family_name.clone()) {
        (Some(given), Some(family)) => {
            let combined = format!("{} {}", given.trim(), family.trim())
                .trim()
                .to_string();
            if combined.is_empty() {
                None
            } else {
                Some(combined)
            }
        }
        (Some(given), None) => {
            let trimmed = given.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
        (None, Some(family)) => {
            let trimmed = family.trim().to_string();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
        (None, None) => None,
    };

    // Create the new user
    let authenticated_user = find_or_create_user_from_oauth(
        &app_state,
        Some(email),
        verified_user_id,
        "apple",
        access_token,
        user_name,
        project.id,
        OAuthSignupCheck::AppleNativeExempt {
            real_user_status: claims.real_user_status,
            client_app,
        },
    )
    .await?;

    let auth_response =
        oauth_callback_response(&app_state, &authenticated_user, session_client_app, account)?;

    debug!("Apple native sign-in successful for new user");
    encrypt_response(&app_state, &session_id, &auth_response).await
}

async fn update_provider_connection(
    app_state: &AppState,
    connection: &UserOAuthConnection,
    token: &str,
) -> Result<(), ApiError> {
    let mut connection = connection.clone();

    // Only encrypt and update token if it's not empty
    if !token.is_empty() {
        let encrypted_token = encrypt_access_token(app_state, token).await?;
        connection.access_token_enc = encrypted_token;
    }

    app_state
        .db
        .update_user_oauth_connection(&connection)
        .map_err(|_| {
            error!("Failed to update OAuth connection");
            ApiError::InternalServerError
        })?;

    Ok(())
}

#[cfg(test)]
async fn create_provider_connection(
    app_state: &AppState,
    user: &User,
    provider_id: i32,
    provider_user_id: String,
    access_token: &str,
) -> Result<(), ApiError> {
    // Only encrypt/store the token if it's not empty
    let encrypted_token = if !access_token.is_empty() {
        Some(encrypt_access_token(app_state, access_token).await?)
    } else {
        None
    };

    let new_connection = NewUserOAuthConnection {
        user_id: user.uuid,
        provider_id,
        provider_user_id,
        access_token_enc: encrypted_token.unwrap_or_default(),
        refresh_token_enc: None,
        expires_at: None,
    };

    app_state
        .db
        .create_user_oauth_connection(new_connection)
        .map_err(|_| {
            error!("Failed to create new OAuth connection");
            ApiError::InternalServerError
        })?;

    Ok(())
}

async fn encrypt_access_token(
    app_state: &AppState,
    access_token: &str,
) -> Result<Vec<u8>, ApiError> {
    let secret_key = SecretKey::from_slice(&app_state.enclave_key).map_err(|_| {
        error!("Failed to create SecretKey from enclave key");
        ApiError::InternalServerError
    })?;
    Ok(encrypt::encrypt_with_key(&secret_key, access_token.as_bytes()).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        db::setup_test_db,
        models::{org_projects::OrgProject, schema::org_projects},
        seed_wrapping::CredentialKind,
        turnstile::test_support::{
            capture_info_logs, local_check, signup_check_by_user_id, signup_checks_row_count,
            unreachable_siteverify_url, SiteverifyStub,
        },
        AppMode, AppStateBuilder,
    };
    use diesel::{ExpressionMethods, QueryDsl, RunQueryDsl};
    use tokio::sync::RwLock;

    fn redirect_settings() -> OAuthProviderSettings {
        OAuthProviderSettings {
            client_id: "provider-client".to_string(),
            redirect_url: "https://app.example/auth/callback".to_string(),
            additional_redirect_urls: Some(vec![
                "https://auth.example/auth/callback".to_string(),
                "http://127.0.0.1:3000/auth/callback".to_string(),
            ]),
        }
    }

    #[test]
    fn apple_native_registration_requires_a_signed_verified_email() {
        // Older clients still send an email, but it is untrusted and ignored.
        let request: AppleNativeSignInRequest = serde_json::from_value(serde_json::json!({
            "identity_token": "test-token",
            "client_id": Uuid::nil(),
            "email": "untrusted@example.test"
        }))
        .unwrap();
        assert_eq!(request.identity_token, "test-token");

        for (email, verified) in [
            (None, Some(true)),
            (Some(""), Some(true)),
            (Some("  "), Some(true)),
            (Some("untrusted@example.test"), Some(false)),
            (Some("untrusted@example.test"), None),
        ] {
            assert!(matches!(
                verified_apple_email(email, verified),
                Err(ApiError::NoEmailFound)
            ));
        }
        assert_eq!(
            verified_apple_email(Some("signed@example.test"), Some(true)).unwrap(),
            "signed@example.test"
        );
    }

    #[test]
    fn github_public_email_requires_verified_primary_confirmation() {
        let user = || GithubUser {
            id: 1,
            login: "test-user".to_string(),
            name: None,
            email: Some("unverified@example.test".to_string()),
        };
        let email = |address: &str, primary, verified| GithubEmail {
            email: address.to_string(),
            primary,
            verified,
        };

        for emails in [
            vec![],
            vec![email("unverified@example.test", true, false)],
            vec![email("other@example.test", false, true)],
            vec![email(" ", true, true)],
        ] {
            assert!(github_user_with_verified_email(user(), emails)
                .email
                .is_none());
        }

        let confirmed = github_user_with_verified_email(
            user(),
            vec![
                email("unverified@example.test", true, false),
                email("verified@example.test", true, true),
            ],
        );
        assert_eq!(confirmed.email.as_deref(), Some("verified@example.test"));
    }

    #[test]
    fn oauth_initiate_request_keeps_old_payloads_compatible() {
        let client_id = Uuid::from_u128(1);
        for payload in [
            serde_json::json!({ "client_id": client_id }),
            serde_json::json!({ "client_id": client_id, "redirect_url": null }),
        ] {
            let request: OAuthAuthRequest = serde_json::from_value(payload).unwrap();
            assert_eq!(request.client_id, client_id);
            assert!(request.redirect_url.is_none());
        }

        let request: OAuthAuthRequest = serde_json::from_value(serde_json::json!({
            "client_id": client_id,
            "redirect_url": "https://auth.example/auth/callback",
        }))
        .unwrap();
        assert_eq!(
            request.redirect_url.as_deref(),
            Some("https://auth.example/auth/callback")
        );
        assert!(
            serde_json::from_value::<OAuthAuthRequest>(serde_json::json!({
                "client_id": client_id,
                "redirect_url": ["https://auth.example/auth/callback"],
            }))
            .is_err()
        );
    }

    #[test]
    fn oauth_redirect_selection_uses_default_or_an_exact_allowlist_match() {
        let settings = redirect_settings();
        assert_eq!(
            select_oauth_redirect_url(&settings, OAuthRedirectSelection::Requested(None)).unwrap(),
            settings.redirect_url
        );
        for requested in [
            settings.redirect_url.as_str(),
            "https://auth.example/auth/callback",
            "http://127.0.0.1:3000/auth/callback",
        ] {
            assert_eq!(
                select_oauth_redirect_url(
                    &settings,
                    OAuthRedirectSelection::Requested(Some(requested)),
                )
                .unwrap(),
                requested
            );
        }
        for unlisted in [
            "https://other.example/auth/callback",
            "https://auth.example/auth/other",
            "https://auth.example/auth/callback/",
            "https://auth.example/auth/callback?extra=1",
            "https://auth.example/auth/callback#fragment",
            "https://auth.example:443/auth/callback",
            "https://AUTH.example/auth/callback",
            "https://auth.example/auth/%63allback",
            "https://auth.example.evil.example/auth/callback",
            "",
        ] {
            assert!(matches!(
                select_oauth_redirect_url(
                    &settings,
                    OAuthRedirectSelection::Requested(Some(unlisted)),
                ),
                Err(ApiError::BadRequest)
            ));
        }
    }

    #[test]
    fn validated_callback_keeps_selected_url_after_configuration_changes() {
        let mut settings = redirect_settings();
        for request in [None, Some("https://auth.example/auth/callback")] {
            let selected =
                select_oauth_redirect_url(&settings, OAuthRedirectSelection::Requested(request))
                    .unwrap()
                    .to_string();
            settings.redirect_url = "https://new-app.example/auth/callback".to_string();
            settings.additional_redirect_urls = None;
            assert_eq!(
                select_oauth_redirect_url(
                    &settings,
                    OAuthRedirectSelection::ValidatedState(&selected),
                )
                .unwrap(),
                selected
            );
            assert!(matches!(
                select_oauth_redirect_url(
                    &settings,
                    OAuthRedirectSelection::Requested(Some(&selected)),
                ),
                Err(ApiError::BadRequest)
            ));
            settings = redirect_settings();
        }
    }

    #[test]
    fn apple_token_exchange_uses_the_callback_clients_recorded_redirect() {
        let selected = "https://auth.example/auth/apple/callback";
        let client = oauth2::basic::BasicClient::new(oauth2::ClientId::new(
            "apple-client.services".to_string(),
        ))
        .set_auth_uri(oauth2::AuthUrl::new("https://apple.example/authorize".to_string()).unwrap())
        .set_token_uri(oauth2::TokenUrl::new("https://apple.example/token".to_string()).unwrap())
        .set_redirect_uri(oauth2::RedirectUrl::new(selected.to_string()).unwrap());
        let params = apple_token_exchange_params(
            &client,
            "apple-client.services",
            "test-secret",
            "test-code",
        )
        .unwrap();
        assert_eq!(
            params,
            [
                ("client_id", "apple-client.services"),
                ("client_secret", "test-secret"),
                ("code", "test-code"),
                ("grant_type", "authorization_code"),
                ("redirect_uri", selected),
            ]
        );
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_oauth_same_email_different_subject_is_not_linked() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = build_local_test_app_state(database_url).await;
        let project = first_active_project(&app_state);
        let marker = Uuid::new_v4();
        let email = format!("aead-oauth-subject-mismatch-{marker}@example.com");
        let existing_subject = format!("existing-google-sub-{marker}");
        let attacker_subject = format!("attacker-google-sub-{marker}");

        let user = create_oauth_wrapped_user(
            &app_state,
            project.id,
            email.clone(),
            "google",
            existing_subject,
        )
        .await;

        let result = find_or_create_user_from_oauth(
            &app_state,
            Some(email),
            attacker_subject.clone(),
            "google",
            "attacker-access-token".to_string(),
            Some("Attacker Name".to_string()),
            project.id,
            turnstile_oauth_check(None),
        )
        .await;

        assert!(
            matches!(result, Err(ApiError::UserExistsNotLinked)),
            "same email with a different verified provider subject must not be linked"
        );

        let google_provider = app_state
            .db
            .get_oauth_provider_by_name("google")
            .expect("test OAuth provider lookup should succeed")
            .expect("test OAuth provider should exist after AppState build");
        let attacker_connection = app_state
            .db
            .get_project_user_oauth_connection_by_provider_subject(
                google_provider.id,
                &attacker_subject,
                project.id,
            )
            .expect("attacker subject lookup should not error");
        assert!(
            attacker_connection.is_none(),
            "failed same-email OAuth attempt must not create attacker subject connection"
        );

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_oauth_missing_verified_email_allows_linked_subject_only() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = build_local_test_app_state(database_url).await;
        let project = first_active_project(&app_state);
        let marker = Uuid::new_v4();
        let linked_subject = format!("github-linked-{marker}");
        let unlinked_subject = format!("github-unlinked-{marker}");
        let user = create_oauth_wrapped_user(
            &app_state,
            project.id,
            format!("oauth-linked-{marker}@example.test"),
            "github",
            linked_subject.clone(),
        )
        .await;

        let linked = find_or_create_user_from_oauth(
            &app_state,
            None,
            linked_subject,
            "github",
            "".to_string(),
            None,
            project.id,
            turnstile_oauth_check(None),
        )
        .await
        .expect("existing provider subject should sign in without an email claim");
        assert_eq!(linked.user.uuid, user.uuid);

        let unlinked = find_or_create_user_from_oauth(
            &app_state,
            None,
            unlinked_subject.clone(),
            "github",
            "".to_string(),
            None,
            project.id,
            turnstile_oauth_check(None),
        )
        .await;
        assert!(matches!(unlinked, Err(ApiError::NoEmailFound)));

        let provider = app_state
            .db
            .get_oauth_provider_by_name("github")
            .unwrap()
            .unwrap();
        assert!(app_state
            .db
            .get_project_user_oauth_connection_by_provider_subject(
                provider.id,
                &unlinked_subject,
                project.id,
            )
            .unwrap()
            .is_none());

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_oauth_new_user_creates_initial_seed_wrap_and_login_works() {
        let Some(database_url) = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL").ok() else {
            eprintln!("skipping: AEAD_TAMPER_TEST_DATABASE_URL is not set");
            return;
        };

        let app_state = build_local_test_app_state(database_url).await;
        let project = first_active_project(&app_state);
        let marker = Uuid::new_v4();
        let email = format!("aead-oauth-registration-{marker}@example.com");
        let provider_subject = format!("google-sub-{marker}");

        let authenticated_user = find_or_create_user_from_oauth(
            &app_state,
            Some(email.clone()),
            provider_subject.clone(),
            "google",
            "oauth-registration-access-token".to_string(),
            Some("OAuth Registration Test".to_string()),
            project.id,
            turnstile_oauth_check(None),
        )
        .await
        .expect("new OAuth registration should create user and auth context");

        assert_eq!(authenticated_user.user.get_email(), Some(email.as_str()));
        assert_eq!(
            signup_check_by_user_id(&app_state, authenticated_user.user.uuid),
            None,
            "off mode must not write a signup_checks row"
        );

        let google_provider = app_state
            .db
            .get_oauth_provider_by_name("google")
            .expect("test OAuth provider lookup should succeed")
            .expect("test OAuth provider should exist after AppState build");
        let connection = app_state
            .db
            .get_project_user_oauth_connection_by_provider_subject(
                google_provider.id,
                &provider_subject,
                project.id,
            )
            .expect("new OAuth provider subject should load")
            .expect("new OAuth provider subject should be connected");
        assert_eq!(connection.user_id, authenticated_user.user.uuid);

        let verification = app_state
            .db
            .get_email_verification_by_user_id(authenticated_user.user.uuid)
            .expect("new OAuth user should have a verified email row");
        assert!(
            verification.is_verified,
            "OAuth-created users should have verified email rows"
        );

        let oauth_wraps = app_state
            .db
            .get_user_seed_wrappings_for_user_and_kind(
                authenticated_user.user.uuid,
                CredentialKind::OAuth.as_str(),
            )
            .expect("new OAuth user's seed wraps should load");
        assert_eq!(
            oauth_wraps.len(),
            1,
            "OAuth registration should commit exactly one initial OAuth seed wrap"
        );

        app_state
            .verify_seed_wrap_for_auth_context(
                &authenticated_user.user,
                &authenticated_user.auth_context,
            )
            .expect("new OAuth auth context should unwrap the committed seed wrap");

        let _ = app_state.db.delete_user(&authenticated_user.user);
    }

    fn turnstile_oauth_check(token: Option<&str>) -> OAuthSignupCheck<'_> {
        OAuthSignupCheck::Turnstile {
            token,
            context: TurnstileCheckContext::default(),
        }
    }

    #[test]
    fn oauth_callback_request_accepts_optional_turnstile_fields_and_redacts_debug() {
        let without_turnstile: OAuthCallbackRequest =
            serde_json::from_value(serde_json::json!({ "code": "c", "state": "s" })).unwrap();
        assert!(without_turnstile.turnstile_token.is_none());
        assert!(without_turnstile.turnstile_client_status.is_none());

        let token = "turnstile-one-time-token-24680";
        let with_turnstile: OAuthCallbackRequest = serde_json::from_value(serde_json::json!({
            "code": "provider-code-13579",
            "state": "s",
            "turnstile_token": token,
            "turnstile_client_status": "ok",
        }))
        .unwrap();
        assert_eq!(with_turnstile.turnstile_token.as_deref(), Some(token));
        assert_eq!(
            with_turnstile.turnstile_client_status.as_deref(),
            Some("ok")
        );

        let with_unknown_status: OAuthCallbackRequest = serde_json::from_value(serde_json::json!({
            "code": "provider-code-13579",
            "state": "s",
            "turnstile_token": token,
            "turnstile_client_status": "raw-unrecognized-status",
        }))
        .unwrap();

        let debug = format!("{with_unknown_status:?}");
        assert!(!debug.contains(token), "{debug}");
        assert!(!debug.contains("provider-code-13579"), "{debug}");
        assert!(!debug.contains("raw-unrecognized-status"), "{debug}");
        assert!(debug.contains("other"), "{debug}");
    }

    fn passing_oauth_answer() -> serde_json::Value {
        serde_json::json!({
            "success": true,
            "hostname": "localhost",
            "action": crate::turnstile::ACTION_OAUTH_CALLBACK,
            "error-codes": []
        })
    }

    /// A Google identity with no account yet, and the calls that would sign it
    /// up or in.
    struct NewGoogleSubject {
        email: String,
        subject: String,
    }

    impl NewGoogleSubject {
        fn new(label: &str) -> Self {
            let marker = Uuid::new_v4();
            Self {
                email: format!("turnstile-oauth-{label}-{marker}@example.com"),
                subject: format!("turnstile-google-{label}-{marker}"),
            }
        }

        async fn sign_in(
            &self,
            app_state: &AppState,
            project_id: i32,
            signup_check: OAuthSignupCheck<'_>,
        ) -> Result<AuthenticatedOAuthUser, ApiError> {
            find_or_create_user_from_oauth(
                app_state,
                Some(self.email.clone()),
                self.subject.clone(),
                "google",
                "".to_string(),
                None,
                project_id,
                signup_check,
            )
            .await
        }

        fn assert_no_account(&self, app_state: &AppState, project_id: i32) {
            assert!(matches!(
                app_state
                    .db
                    .get_user_by_email(self.email.clone(), project_id),
                Err(DBError::UserNotFound)
            ));
            let provider = app_state
                .db
                .get_oauth_provider_by_name("google")
                .unwrap()
                .unwrap();
            assert!(app_state
                .db
                .get_project_user_oauth_connection_by_provider_subject(
                    provider.id,
                    &self.subject,
                    project_id,
                )
                .unwrap()
                .is_none());
        }
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_oauth_turnstile_block_gates_new_accounts_on_the_token() {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        let stub = SiteverifyStub::answering(passing_oauth_answer()).await;
        let app_state =
            build_turnstile_test_app_state(database_url, local_check("block", stub.url.clone()))
                .await;
        let project = first_active_project(&app_state);

        let count_before_refusal = signup_checks_row_count(&app_state);
        let refused = NewGoogleSubject::new("block-missing");
        let result = refused
            .sign_in(&app_state, project.id, turnstile_oauth_check(None))
            .await;
        assert!(matches!(result, Err(ApiError::SignupVerificationFailed)));
        refused.assert_no_account(&app_state, project.id);
        assert_eq!(
            signup_checks_row_count(&app_state),
            count_before_refusal,
            "refused OAuth signup must not write a signup_checks row"
        );
        assert!(stub.received_tokens().is_empty());

        let (logs, log_guard) = capture_info_logs();
        let admitted = NewGoogleSubject::new("block-passed");
        let user = admitted
            .sign_in(
                &app_state,
                project.id,
                OAuthSignupCheck::Turnstile {
                    token: Some("passing-oauth-token"),
                    context: TurnstileCheckContext::new(Some("ok"), Some(ClientApp::Chat)),
                },
            )
            .await
            .expect("a passing token should create the account")
            .user;
        drop(log_guard);
        assert_eq!(user.get_email(), Some(admitted.email.as_str()));
        assert_eq!(stub.received_tokens(), ["passing-oauth-token"]);
        let saved = signup_check_by_user_id(&app_state, user.uuid)
            .expect("passing OAuth signup should save a signup_checks row");
        assert_eq!(saved.outcome, "passed");

        let logged = logs.text();
        let line = logged
            .lines()
            .find(|line| line.contains("Turnstile signup verification check completed"))
            .unwrap_or_else(|| panic!("no check line in {logged}"));
        for expected in [
            "route=\"oauth_google\"",
            "mode=block",
            "outcome=passed",
            "hostname=\"localhost\"",
            "error_codes=",
            "client_status=\"ok\"",
            "client_app=\"chat\"",
        ] {
            assert!(line.contains(expected), "missing {expected}: {line}");
        }
        assert!(!logged.contains("passing-oauth-token"), "{logged}");
        assert!(!logged.contains(&admitted.email), "{logged}");
        assert!(!logged.contains(&user.uuid.to_string()), "{logged}");

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_oauth_turnstile_block_refuses_a_register_token_and_unreachable_cloudflare() {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        let register_stub = SiteverifyStub::answering(serde_json::json!({
            "success": true,
            "hostname": "localhost",
            "action": crate::turnstile::ACTION_REGISTER,
            "error-codes": []
        }))
        .await;
        let app_state = build_turnstile_test_app_state(
            database_url.clone(),
            local_check("block", register_stub.url.clone()),
        )
        .await;
        let project = first_active_project(&app_state);

        let wrong_action = NewGoogleSubject::new("block-register-action");
        let result = wrong_action
            .sign_in(
                &app_state,
                project.id,
                turnstile_oauth_check(Some("register-page-token")),
            )
            .await;
        assert!(matches!(result, Err(ApiError::SignupVerificationFailed)));
        assert_eq!(register_stub.received_tokens(), ["register-page-token"]);
        wrong_action.assert_no_account(&app_state, project.id);

        let app_state = build_turnstile_test_app_state(
            database_url,
            local_check("block", unreachable_siteverify_url().await),
        )
        .await;
        let unreachable = NewGoogleSubject::new("block-unreachable");
        let result = unreachable
            .sign_in(
                &app_state,
                project.id,
                turnstile_oauth_check(Some("any-token")),
            )
            .await;
        assert!(matches!(
            result,
            Err(ApiError::SignupVerificationUnavailable)
        ));
        unreachable.assert_no_account(&app_state, project.id);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_oauth_turnstile_watch_creates_account_without_token() {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        let stub = SiteverifyStub::answering(passing_oauth_answer()).await;
        let app_state =
            build_turnstile_test_app_state(database_url, local_check("watch", stub.url.clone()))
                .await;
        let project = first_active_project(&app_state);

        let subject = NewGoogleSubject::new("watch-missing");
        let user = subject
            .sign_in(&app_state, project.id, turnstile_oauth_check(None))
            .await
            .expect("watch must create the account without a token")
            .user;
        assert!(stub.received_tokens().is_empty());
        let saved = signup_check_by_user_id(&app_state, user.uuid)
            .expect("watch OAuth signup should save a signup_checks row");
        assert_eq!(saved.outcome, "missing");

        let _ = app_state.db.delete_user(&user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_oauth_turnstile_block_leaves_existing_accounts_off_cloudflare() {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        let stub = SiteverifyStub::answering(passing_oauth_answer()).await;
        let app_state =
            build_turnstile_test_app_state(database_url, local_check("block", stub.url.clone()))
                .await;
        let project = first_active_project(&app_state);

        let linked = NewGoogleSubject::new("block-linked");
        let linked_user = create_oauth_wrapped_user(
            &app_state,
            project.id,
            linked.email.clone(),
            "google",
            linked.subject.clone(),
        )
        .await;
        for token in [None, Some("dropped-token")] {
            let signed_in = linked
                .sign_in(&app_state, project.id, turnstile_oauth_check(token))
                .await
                .expect("an existing connection should sign in in block");
            assert_eq!(signed_in.user.uuid, linked_user.uuid);
        }
        assert_eq!(
            signup_check_by_user_id(&app_state, linked_user.uuid),
            None,
            "signing in to an existing OAuth account must not add a signup_checks row"
        );

        let unlinked = NewGoogleSubject {
            email: linked.email.clone(),
            subject: format!("{}-other", linked.subject),
        };
        for token in [None, Some("dropped-token")] {
            let result = unlinked
                .sign_in(&app_state, project.id, turnstile_oauth_check(token))
                .await;
            assert!(matches!(result, Err(ApiError::UserExistsNotLinked)));
        }

        assert!(
            stub.received_tokens().is_empty(),
            "sign-in and unlinked-email paths must not call siteverify"
        );
        let _ = app_state.db.delete_user(&linked_user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_oauth_turnstile_block_exempts_native_apple_signup() {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        let stub = SiteverifyStub::answering(passing_oauth_answer()).await;
        let app_state =
            build_turnstile_test_app_state(database_url, local_check("block", stub.url.clone()))
                .await;
        let project = first_active_project(&app_state);
        let marker = Uuid::new_v4();
        let email = format!("turnstile-apple-native-{marker}@example.com");

        let (logs, log_guard) = capture_info_logs();
        let authenticated_user = find_or_create_user_from_oauth(
            &app_state,
            Some(email.clone()),
            format!("turnstile-apple-native-{marker}"),
            "apple",
            "".to_string(),
            None,
            project.id,
            OAuthSignupCheck::AppleNativeExempt {
                real_user_status: Some(2),
                client_app: Some(ClientApp::Chat),
            },
        )
        .await
        .expect("native Apple sign-in should create the account in block");
        drop(log_guard);
        assert!(stub.received_tokens().is_empty());

        let saved = signup_check_by_user_id(&app_state, authenticated_user.user.uuid)
            .expect("native Apple signup should save an exempt row");
        assert_eq!(saved.outcome, "exempt");

        let logged = logs.text();
        let line = logged
            .lines()
            .find(|line| line.contains("Turnstile signup verification check completed"))
            .unwrap_or_else(|| panic!("no check line in {logged}"));
        for expected in [
            "route=\"apple_native\"",
            "mode=block",
            "outcome=exempt",
            "client_app=\"chat\"",
            "apple_real_user_status=2",
        ] {
            assert!(line.contains(expected), "missing {expected}: {line}");
        }
        assert!(!logged.contains(&email), "{logged}");
        assert!(
            !logged.contains(&authenticated_user.user.uuid.to_string()),
            "{logged}"
        );

        let _ = app_state.db.delete_user(&authenticated_user.user);
    }

    #[tokio::test]
    #[ignore = "requires AEAD_TAMPER_TEST_DATABASE_URL pointing at disposable migrated local Postgres"]
    async fn db_oauth_signup_email_conflict_returns_the_lookup_result() {
        let database_url = std::env::var("AEAD_TAMPER_TEST_DATABASE_URL")
            .expect("this test requires disposable migrated Postgres");
        let (stub, gate) = SiteverifyStub::gated(passing_oauth_answer()).await;
        let app_state =
            build_turnstile_test_app_state(database_url, local_check("block", stub.url.clone()))
                .await;
        let project = first_active_project(&app_state);

        // The same identity finishes a second sign-in while the first one
        // waits on Cloudflare: the first one signs in to that account.
        let subject = NewGoogleSubject::new("conflict-same-subject");
        let (result, winner) = tokio::join!(
            subject.sign_in(&app_state, project.id, turnstile_oauth_check(Some("tok"))),
            async {
                gate.wait_for_request().await;
                let winner = create_oauth_wrapped_user(
                    &app_state,
                    project.id,
                    subject.email.clone(),
                    "google",
                    subject.subject.clone(),
                )
                .await;
                gate.release();
                winner
            }
        );
        let signed_in = result.expect("a lost creation race should sign in to the winner");
        assert_eq!(signed_in.user.uuid, winner.uuid);

        // A different account takes the email meanwhile: not linked.
        let subject = NewGoogleSubject::new("conflict-other-account");
        let (result, other) = tokio::join!(
            subject.sign_in(&app_state, project.id, turnstile_oauth_check(Some("tok"))),
            async {
                gate.wait_for_request().await;
                let other = app_state
                    .db
                    .create_user(NewUser::new(Some(subject.email.clone()), None, project.id))
                    .expect("conflicting user should insert");
                gate.release();
                other
            }
        );
        assert!(matches!(result, Err(ApiError::UserExistsNotLinked)));

        let _ = app_state.db.delete_user(&winner);
        let _ = app_state.db.delete_user(&other);
    }

    async fn build_local_test_app_state(database_url: String) -> AppState {
        build_turnstile_test_app_state(database_url, crate::turnstile::TurnstileCheck::off()).await
    }

    async fn build_turnstile_test_app_state(
        database_url: String,
        turnstile: crate::turnstile::TurnstileCheck,
    ) -> AppState {
        let db = setup_test_db(database_url);
        AppStateBuilder::default()
            .app_mode(AppMode::Local)
            .db(db)
            .enclave_key([42u8; 32].to_vec())
            .aws_credential_manager(Arc::new(RwLock::new(None)))
            .openai_api_base("http://localhost:9".to_string())
            .tinfoil_api_base("http://localhost:9".to_string())
            .jwt_secret([24u8; 32].to_vec())
            .turnstile(turnstile)
            .build()
            .await
            .expect("local test app state should build")
    }

    fn first_active_project(app_state: &AppState) -> OrgProject {
        let conn = &mut app_state
            .db
            .get_pool()
            .get()
            .expect("test database connection should be available");

        org_projects::table
            .filter(org_projects::status.eq("active"))
            .order(org_projects::id.asc())
            .first::<OrgProject>(conn)
            .expect("test database should contain at least one active project")
    }

    async fn create_oauth_wrapped_user(
        app_state: &AppState,
        project_id: i32,
        email: String,
        provider_name: &str,
        provider_user_id: String,
    ) -> User {
        let user_seed_words = generate_twelve_word_seed(app_state.aws_credential_manager.clone())
            .await
            .expect("test seed should generate")
            .to_string();

        let user = app_state
            .db
            .create_user(NewUser::new(Some(email), None, project_id))
            .expect("test OAuth user should insert");

        let provider = app_state
            .db
            .get_oauth_provider_by_name(provider_name)
            .expect("test OAuth provider lookup should succeed")
            .expect("test OAuth provider should exist after AppState build");

        create_provider_connection(app_state, &user, provider.id, provider_user_id.clone(), "")
            .await
            .expect("test OAuth connection should insert");

        app_state
            .create_oauth_seed_wrap_for_user(
                &user,
                provider_name,
                &provider_user_id,
                user_seed_words.as_bytes(),
            )
            .expect("test OAuth seed wrap should insert");

        user
    }

    #[tokio::test]
    async fn oauth_http_client_refuses_redirects_and_bounds_userinfo_responses() {
        use axum::{
            http::{header, StatusCode},
            routing::get,
            Router,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let valid_google = r#"{"sub":"google-123","email":"user@example.com","email_verified":true,"name":"Test"}"#;
        let oversized_google = format!(
            "{}{}",
            " ".repeat(MAX_OAUTH_RESPONSE_BYTES + 1 - valid_google.len()),
            valid_google
        );
        assert!(oversized_google.len() > MAX_OAUTH_RESPONSE_BYTES);
        assert!(serde_json::from_str::<GoogleUser>(&oversized_google).is_ok());

        let valid_github = r#"{"id":42,"login":"octo","name":"Octo","email":"public@example.com"}"#;
        let oversized_github = format!(
            "{}{}",
            " ".repeat(MAX_OAUTH_RESPONSE_BYTES + 1 - valid_github.len()),
            valid_github
        );
        assert!(oversized_github.len() > MAX_OAUTH_RESPONSE_BYTES);
        assert!(serde_json::from_str::<GithubUser>(&oversized_github).is_ok());

        let valid_emails = r#"[{"email":"verified@example.com","primary":true,"verified":true}]"#;
        let oversized_emails = format!(
            "{}{}",
            " ".repeat(MAX_OAUTH_RESPONSE_BYTES + 1 - valid_emails.len()),
            valid_emails
        );
        assert!(oversized_emails.len() > MAX_OAUTH_RESPONSE_BYTES);
        assert!(serde_json::from_str::<Vec<GithubEmail>>(&oversized_emails).is_ok());

        let stolen_hits = Arc::new(AtomicUsize::new(0));
        let hits = stolen_hits.clone();
        let app = Router::new()
            .route(
                "/redirect",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/stolen")]) }),
            )
            .route(
                "/stolen",
                get(move || {
                    hits.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::OK }
                }),
            )
            .route(
                "/google-ok",
                get(move || async move { (StatusCode::OK, valid_google) }),
            )
            .route(
                "/google-big",
                get(move || {
                    let body = oversized_google.clone();
                    async move { (StatusCode::OK, body) }
                }),
            )
            .route(
                "/github-ok",
                get(move || async move { (StatusCode::OK, valid_github) }),
            )
            .route(
                "/github-big",
                get(move || {
                    let body = oversized_github.clone();
                    async move { (StatusCode::OK, body) }
                }),
            )
            .route(
                "/github-emails-ok",
                get(move || async move { (StatusCode::OK, valid_emails) }),
            )
            .route(
                "/github-emails-big",
                get(move || {
                    let body = oversized_emails.clone();
                    async move { (StatusCode::OK, body) }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        // Shared OAuth client never follows redirects with bearer/token credentials.
        let redirect_resp = oauth_http_client()
            .get(format!("http://{address}/redirect"))
            .header(AUTHORIZATION, "Bearer secret-oauth-token")
            .send()
            .await
            .unwrap();
        assert_eq!(redirect_resp.status(), StatusCode::FOUND);

        // Google userinfo: accepts valid payload, rejects redirects and valid oversized JSON.
        let google_ok =
            fetch_google_user_from_url("secret-token", &format!("http://{address}/google-ok"))
                .await
                .unwrap();
        assert_eq!(google_ok.sub, "google-123");
        assert!(matches!(
            fetch_google_user_from_url("secret-token", &format!("http://{address}/redirect")).await,
            Err(ApiError::InternalServerError)
        ));
        assert!(matches!(
            fetch_google_user_from_url("secret-token", &format!("http://{address}/google-big"))
                .await,
            Err(ApiError::InternalServerError)
        ));

        // GitHub userinfo: rejects redirects and valid oversized profile JSON;
        // preserves linked-account fallback (`email: None`) on redirected or
        // oversized `/user/emails` responses while verifying normal emails.
        assert!(matches!(
            fetch_github_user_from_urls(
                "secret-token",
                &format!("http://{address}/redirect"),
                &format!("http://{address}/github-emails-ok"),
            )
            .await,
            Err(ApiError::InternalServerError)
        ));
        assert!(matches!(
            fetch_github_user_from_urls(
                "secret-token",
                &format!("http://{address}/github-big"),
                &format!("http://{address}/github-emails-ok"),
            )
            .await,
            Err(ApiError::InternalServerError)
        ));
        let github_ok = fetch_github_user_from_urls(
            "secret-token",
            &format!("http://{address}/github-ok"),
            &format!("http://{address}/github-emails-ok"),
        )
        .await
        .unwrap();
        assert_eq!(github_ok.email.as_deref(), Some("verified@example.com"));

        let github_emails_redirect = fetch_github_user_from_urls(
            "secret-token",
            &format!("http://{address}/github-ok"),
            &format!("http://{address}/redirect"),
        )
        .await
        .unwrap();
        assert_eq!(github_emails_redirect.email, None);

        let github_emails_big = fetch_github_user_from_urls(
            "secret-token",
            &format!("http://{address}/github-ok"),
            &format!("http://{address}/github-emails-big"),
        )
        .await
        .unwrap();
        assert_eq!(github_emails_big.email, None);

        assert_eq!(stolen_hits.load(Ordering::SeqCst), 0);
        server.abort();
    }
}
