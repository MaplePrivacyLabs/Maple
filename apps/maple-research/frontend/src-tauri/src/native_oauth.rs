use crate::native_transport_root::TransportRootState;
use crate::open_secret_config::{configured_pcr0_environment, normalize_api_url};
use maple_sdk::{
    ClientApp, LoginResponse, NativeOAuthHandoffGrant, OpenSecretClient, Pcr0Environment,
    PreparedNativeOAuthHandoff, TransportV2CacheNamespaceRoot,
};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Instant};
use tauri::State;
use tokio::sync::Mutex;

const NATIVE_OAUTH_ATTEMPT_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);
const NATIVE_OAUTH_NETWORK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn build_native_oauth_client(
    api_url: String,
    cache_root: TransportV2CacheNamespaceRoot,
) -> Result<OpenSecretClient, String> {
    build_native_oauth_client_for_environment(api_url, configured_pcr0_environment()?, cache_root)
}

fn build_native_oauth_client_for_environment(
    api_url: String,
    pcr0_environment: Pcr0Environment,
    cache_root: TransportV2CacheNamespaceRoot,
) -> Result<OpenSecretClient, String> {
    // Fallback comes first for every target; each target enforces separately later.
    let require_release_verification = false;
    OpenSecretClient::new_with_pcr0_environment(api_url, pcr0_environment)
        .and_then(|client| client.with_require_release_verification(require_release_verification))
        .map_err(|error| map_sdk_error("prepare", &error))
        .map(|client| {
            client
                .with_client_app(ClientApp::Chat)
                .with_cache_namespace_root(cache_root)
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BeginNativeOAuthRequest {
    api_url: String,
    cache_namespace_root_base64: String,
}

#[derive(Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NativeOAuthPreparation {
    #[serde(rename = "nativeOAuthAttempt")]
    native_oauth_attempt: String,
    session_id: String,
    request_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RedeemNativeOAuthRequest {
    handoff_grant: String,
}

#[derive(Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NativeOAuthAuthentication {
    user_id: String,
    email: Option<String>,
    access_token: String,
    refresh_token: String,
}

impl From<LoginResponse> for NativeOAuthAuthentication {
    fn from(login: LoginResponse) -> Self {
        Self {
            user_id: login.id.to_string(),
            email: login.email,
            access_token: login.access_token,
            refresh_token: login.refresh_token,
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CancelNativeOAuthRequest {
    #[serde(rename = "nativeOAuthAttempt")]
    native_oauth_attempt: String,
}

struct PendingNativeOAuth {
    attempt_id: String,
    started_at: Instant,
    client: Arc<OpenSecretClient>,
    prepared: PreparedNativeOAuthHandoff,
}

pub struct NativeOAuthState {
    attempt: Mutex<Option<PendingNativeOAuth>>,
}

impl NativeOAuthState {
    pub fn new() -> Self {
        Self {
            attempt: Mutex::new(None),
        }
    }

    async fn begin(
        &self,
        request: BeginNativeOAuthRequest,
        cache_root: TransportV2CacheNamespaceRoot,
    ) -> Result<NativeOAuthPreparation, String> {
        // Serialize begin, redeem, and cancel. A slow attestation can never
        // publish over a newer local attempt.
        let mut current = self.attempt.lock().await;
        let api_url = normalize_api_url(&request.api_url)?;
        let client = Arc::new(build_native_oauth_client(api_url, cache_root)?);
        let prepared = tokio::time::timeout(
            NATIVE_OAUTH_NETWORK_TIMEOUT,
            client.prepare_native_oauth_handoff(),
        )
        .await
        .map_err(|_| "Secure authentication setup timed out; please try again".to_string())?
        .map_err(|error| map_sdk_error("prepare", &error))?;
        let attempt_id = new_attempt_id()?;
        let response = NativeOAuthPreparation {
            native_oauth_attempt: attempt_id.clone(),
            session_id: prepared.session_id().to_string(),
            request_id: prepared.request_id().to_string(),
        };
        *current = Some(PendingNativeOAuth {
            attempt_id,
            started_at: Instant::now(),
            client,
            prepared,
        });
        Ok(response)
    }

    async fn redeem(
        &self,
        request: RedeemNativeOAuthRequest,
    ) -> Result<NativeOAuthAuthentication, String> {
        let grant = NativeOAuthHandoffGrant::new(request.handoff_grant)
            .map_err(|error| map_sdk_error("validate", &error))?;
        let mut current = self.attempt.lock().await;
        if current.as_ref().is_some_and(|attempt| {
            Instant::now()
                .checked_duration_since(attempt.started_at)
                .is_none_or(|age| age > NATIVE_OAUTH_ATTEMPT_TTL)
        }) {
            *current = None;
            return Err("Native authentication expired; restart sign-in".to_string());
        }

        let pending = current
            .as_ref()
            .ok_or_else(|| "Native authentication is not pending; restart sign-in".to_string())?;
        if !pending.prepared.matches_untrusted_grant_target(&grant) {
            // The grant payload is not trusted here. This comparison only
            // prevents an old or injected callback from spending a newer
            // prepared request. The enclave still verifies the signed grant.
            return Err(
                "Native authentication callback does not match the pending sign-in".to_string(),
            );
        }

        // Taking the opaque handle before the await is the one-use boundary.
        // Any timeout or ambiguous transport result consumes the attempt and
        // requires a new browser login rather than resending the request.
        let pending = current
            .take()
            .expect("pending native authentication disappeared while locked");
        let login = match tokio::time::timeout(
            NATIVE_OAUTH_NETWORK_TIMEOUT,
            pending
                .client
                .redeem_native_oauth_handoff(pending.prepared, grant),
        )
        .await
        {
            Ok(Ok(login)) => login,
            Ok(Err(error)) => return Err(map_sdk_error("redeem", &error)),
            Err(_) => {
                return Err(
                    "Secure authentication completion timed out; restart sign-in".to_string(),
                );
            }
        };
        // The confirmation identity comes from the authenticated redemption
        // response, never from untrusted deep-link parameters.
        Ok(login.into())
    }

    async fn cancel(&self, request: CancelNativeOAuthRequest) -> Result<(), String> {
        if !is_attempt_id(&request.native_oauth_attempt) {
            return Err("Native authentication state is invalid".to_string());
        }
        let mut current = self.attempt.lock().await;
        if current
            .as_ref()
            .is_some_and(|attempt| attempt.attempt_id == request.native_oauth_attempt)
        {
            *current = None;
        }
        Ok(())
    }
}

fn new_attempt_id() -> Result<String, String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| "Secure randomness is unavailable".to_string())?;
    if bytes.iter().all(|byte| *byte == 0) {
        return Err("Secure randomness returned an invalid value".to_string());
    }
    Ok(format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    ))
}

fn is_attempt_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_digit() || (b'a'..=b'f').contains(byte),
        })
        && value != "00000000-0000-0000-0000-000000000000"
}

const NATIVE_AUTH_FAILED_ERROR: &str = "Native authentication failed; restart sign-in";
const NATIVE_AUTH_DEVICE_CLOCK_ERROR: &str = "Native authentication failed because this device's date or time looks wrong. Check the device's date, time and time zone settings, then restart sign-in";

fn map_sdk_error(action: &'static str, error: &maple_sdk::Error) -> String {
    let category = match error {
        maple_sdk::Error::Http(_) => "http",
        maple_sdk::Error::Serialization(_) => "serialization",
        maple_sdk::Error::Cbor(_) => "cbor",
        maple_sdk::Error::Crypto(_) => "crypto",
        maple_sdk::Error::AttestationVerificationFailed(_) => "attestation",
        maple_sdk::Error::Session(_) => "session",
        maple_sdk::Error::Encryption(_) => "encryption",
        maple_sdk::Error::Decryption(_) => "decryption",
        maple_sdk::Error::Authentication(_) => "authentication",
        maple_sdk::Error::InvalidResponse(_) => "invalid_response",
        maple_sdk::Error::Api { .. } => "api",
        maple_sdk::Error::Passkey2faRequired => "authentication",
        maple_sdk::Error::PasskeyRestartRequired => "session",
        maple_sdk::Error::Configuration(_) => "configuration",
        maple_sdk::Error::Io(_) => "io",
        maple_sdk::Error::Utf8(_) => "utf8",
        maple_sdk::Error::Base64Decode(_) => "base64",
        maple_sdk::Error::Other(_) => "other",
    };
    log::warn!("OpenSecret native authentication operation failed ({action}, {category})");
    if error.is_device_clock_problem() {
        return NATIVE_AUTH_DEVICE_CLOCK_ERROR.to_string();
    }
    NATIVE_AUTH_FAILED_ERROR.to_string()
}

#[tauri::command]
pub async fn native_oauth_begin(
    state: State<'_, NativeOAuthState>,
    transport_roots: State<'_, TransportRootState>,
    request: BeginNativeOAuthRequest,
) -> Result<NativeOAuthPreparation, String> {
    let cache_root = transport_roots
        .require_exact(&request.api_url, &request.cache_namespace_root_base64)
        .await?;
    state.begin(request, cache_root).await
}

#[tauri::command]
pub async fn native_oauth_redeem(
    state: State<'_, NativeOAuthState>,
    request: RedeemNativeOAuthRequest,
) -> Result<NativeOAuthAuthentication, String> {
    state.redeem(request).await
}

#[tauri::command]
pub async fn native_oauth_cancel(
    state: State<'_, NativeOAuthState>,
    request: CancelNativeOAuthRequest,
) -> Result<(), String> {
    state.cancel(request).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_oauth_uses_the_chat_host_identity() {
        let client = build_native_oauth_client(
            "http://127.0.0.1:3000".to_string(),
            TransportV2CacheNamespaceRoot::from_bytes([0; 32]),
        )
        .unwrap();

        assert_eq!(client.client_app(), Some(ClientApp::Chat));
    }

    #[test]
    fn native_oauth_uses_release_verification_fallback_in_both_environments() {
        let development = build_native_oauth_client_for_environment(
            "http://127.0.0.1:3000".to_string(),
            Pcr0Environment::Development,
            TransportV2CacheNamespaceRoot::from_bytes([0; 32]),
        )
        .unwrap();
        assert!(!development.requires_release_verification());
        assert_eq!(development.client_app(), Some(ClientApp::Chat));

        let production = build_native_oauth_client_for_environment(
            "http://127.0.0.1:3000".to_string(),
            Pcr0Environment::Production,
            TransportV2CacheNamespaceRoot::from_bytes([0; 32]),
        )
        .unwrap();
        assert!(!production.requires_release_verification());
        assert_eq!(production.client_app(), Some(ClientApp::Chat));
    }

    #[test]
    fn sdk_errors_map_to_safe_messages_with_clock_guidance_when_applicable() {
        let clock_error = maple_sdk::Error::AttestationVerificationFailed(
            "This device's clock is about 3 days ahead of the secure enclave (private detail)"
                .to_string(),
        );
        let message = map_sdk_error("prepare", &clock_error);
        assert_eq!(message, NATIVE_AUTH_DEVICE_CLOCK_ERROR);
        assert!(!message.contains("private detail"));

        let other = maple_sdk::Error::AttestationVerificationFailed(
            "private attestation detail".to_string(),
        );
        assert_eq!(map_sdk_error("prepare", &other), NATIVE_AUTH_FAILED_ERROR);
        assert_eq!(
            map_sdk_error("redeem", &maple_sdk::Error::Session("private".to_string())),
            NATIVE_AUTH_FAILED_ERROR
        );
    }

    #[test]
    fn preparation_serializes_the_frontend_oauth_contract() {
        let preparation = NativeOAuthPreparation {
            native_oauth_attempt: "12345678-1234-4234-8234-123456789abc".to_string(),
            session_id: "11111111111111111111111111111111".to_string(),
            request_id: "22222222222222222222222222222222".to_string(),
        };
        assert_eq!(
            serde_json::to_value(preparation).unwrap(),
            serde_json::json!({
                "nativeOAuthAttempt": "12345678-1234-4234-8234-123456789abc",
                "sessionId": "11111111111111111111111111111111",
                "requestId": "22222222222222222222222222222222",
            }),
        );
    }

    #[test]
    fn cancellation_deserializes_the_frontend_oauth_contract() {
        let request = serde_json::from_value::<CancelNativeOAuthRequest>(serde_json::json!({
            "nativeOAuthAttempt": "12345678-1234-4234-8234-123456789abc",
        }))
        .unwrap();
        assert_eq!(
            request.native_oauth_attempt,
            "12345678-1234-4234-8234-123456789abc",
        );
        assert!(
            serde_json::from_value::<CancelNativeOAuthRequest>(serde_json::json!({
                "nativeOauthAttempt": "12345678-1234-4234-8234-123456789abc",
            }))
            .is_err()
        );
    }

    #[test]
    fn confirmation_identity_is_serialized_from_the_verified_login_response() {
        for email in [Some("signed-in@example.test".to_string()), None] {
            let login = LoginResponse {
                id: "12345678-1234-4234-8234-123456789abc".parse().unwrap(),
                email: email.clone(),
                access_token: "test-access-token".to_string(),
                refresh_token: "test-refresh-token".to_string(),
            };
            let authentication = NativeOAuthAuthentication::from(login);
            assert_eq!(
                serde_json::to_value(authentication).unwrap(),
                serde_json::json!({
                    "userId": "12345678-1234-4234-8234-123456789abc",
                    "email": email,
                    "accessToken": "test-access-token",
                    "refreshToken": "test-refresh-token",
                })
            );
        }
    }

    #[test]
    fn local_attempt_ids_are_canonical_and_non_nil() {
        let id = new_attempt_id().unwrap();
        assert!(is_attempt_id(&id));
        for invalid in [
            "",
            "00000000-0000-0000-0000-000000000000",
            "AAAAAAAA-AAAA-AAAA-AAAA-AAAAAAAAAAAA",
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaa",
        ] {
            assert!(!is_attempt_id(invalid), "{invalid}");
        }
    }
}
