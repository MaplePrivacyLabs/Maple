use crate::http_client::{read_body_limited, BodyReadError};
use crate::ApiError;
use chrono::Utc;
use jsonwebtoken::{
    decode_header, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation,
};
use reqwest::Client;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tracing::{debug, error, info};

// Custom deserializer for boolean values that might come as strings "true"/"false"
fn bool_from_string<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: Deserializer<'de>,
{
    // Try to deserialize as various types
    struct BoolVisitor;

    impl serde::de::Visitor<'_> for BoolVisitor {
        type Value = Option<bool>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a boolean, string \"true\"/\"false\", or null")
        }

        // Handle actual boolean values
        fn visit_bool<E>(self, value: bool) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(Some(value))
        }

        // Handle string values "true"/"false"
        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            match value.to_lowercase().as_str() {
                "true" => Ok(Some(true)),
                "false" => Ok(Some(false)),
                // Could add more variants like "1"/"0" if needed
                _ => Err(E::custom("Invalid boolean string")),
            }
        }

        // Handle null values
        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }
    }

    deserializer.deserialize_any(BoolVisitor)
}

const APPLE_JWKS_URL: &str = "https://appleid.apple.com/auth/keys";
const APPLE_ISSUER: &str = "https://appleid.apple.com";
const JWKS_CACHE_TTL: Duration = Duration::from_secs(60 * 60);
const JWKS_REFRESH_COOLDOWN: Duration = Duration::from_secs(60);
const JWKS_EMPTY_RETRY_COOLDOWN: Duration = Duration::from_secs(5);
const JWKS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const JWKS_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_JWKS_RESPONSE_BYTES: usize = 64 * 1024;

// Cache of Apple's public keys, with monotonic timestamps for TTL and refresh
// cooldown enforcement.
pub struct AppleJwksCache {
    keys: HashMap<String, AppleKey>,
    last_updated: Option<Instant>,
    last_refresh_attempt: Option<Instant>,
}

impl AppleJwksCache {
    fn is_fresh(&self, now: Instant, ttl: Duration) -> bool {
        self.last_updated
            .is_some_and(|updated| now.saturating_duration_since(updated) <= ttl)
    }
}

/// Stamps `last_refresh_attempt` on drop when still armed so slow failures and
/// cancelled refreshes start the retry cooldown from completion/cancellation
/// time. Disarmed on success after updating under the single success write lock.
struct RefreshAttemptGuard<'a> {
    cache: &'a RwLock<AppleJwksCache>,
    armed: bool,
}

impl<'a> RefreshAttemptGuard<'a> {
    fn new(cache: &'a RwLock<AppleJwksCache>) -> Self {
        Self { cache, armed: true }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RefreshAttemptGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut cache = self.cache.write().unwrap_or_else(|e| e.into_inner());
            cache.last_refresh_attempt = Some(Instant::now());
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppleKey {
    pub kty: String,
    pub kid: String,
    pub use_type: String,
    pub alg: String,
    pub n: String,
    pub e: String,
}

impl AppleKey {
    pub fn to_decoding_key(&self) -> Result<DecodingKey, ApiError> {
        DecodingKey::from_rsa_components(&self.n, &self.e).map_err(|_| {
            error!("Failed to create decoding key from RSA components");
            ApiError::InternalServerError
        })
    }
}

// Apple ID token claims
#[derive(Debug, Serialize, Deserialize)]
pub struct AppleIdTokenClaims {
    pub iss: String,           // Issuer (should be https://appleid.apple.com)
    pub sub: String,           // Subject - The unique identifier for the user
    pub aud: String,           // Audience - should match your client_id
    pub exp: i64,              // Expiration time
    pub iat: i64,              // Issued at time
    pub email: Option<String>, // User's email (only on first sign-in)
    #[serde(deserialize_with = "bool_from_string", default)]
    pub email_verified: Option<bool>, // Whether email is verified
    #[serde(
        rename = "is_private_email",
        deserialize_with = "bool_from_string",
        default
    )]
    pub is_private_email: Option<bool>, // Whether it's a private relay email
    pub nonce: Option<String>, // Nonce to prevent replay attacks
    pub nonce_supported: Option<bool>,
    pub real_user_status: Option<i32>, // Apple's assessment of whether this is a real person
    pub auth_time: Option<i64>,        // When the authentication occurred
}

// Manager for Apple JWT verification that handles JWKS caching
pub struct AppleJwtVerifier {
    http_client: Client,
    jwks_url: String,
    jwks_cache: Arc<RwLock<AppleJwksCache>>,
    refresh_lock: Arc<Mutex<()>>,
    cache_ttl: Duration,
    refresh_cooldown: Duration,
    empty_retry_cooldown: Duration,
}

impl AppleJwtVerifier {
    pub fn new() -> Self {
        Self::with_config(
            APPLE_JWKS_URL.to_string(),
            JWKS_CACHE_TTL,
            JWKS_REFRESH_COOLDOWN,
            JWKS_EMPTY_RETRY_COOLDOWN,
            JWKS_REQUEST_TIMEOUT,
        )
    }

    fn with_config(
        jwks_url: String,
        cache_ttl: Duration,
        refresh_cooldown: Duration,
        empty_retry_cooldown: Duration,
        request_timeout: Duration,
    ) -> Self {
        let http_client = crate::http_client::client_builder()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .connect_timeout(JWKS_CONNECT_TIMEOUT)
            .timeout(request_timeout)
            .build()
            .expect("failed to build Apple JWKS HTTP client");
        Self {
            http_client,
            jwks_url,
            jwks_cache: Arc::new(RwLock::new(AppleJwksCache {
                keys: HashMap::new(),
                last_updated: None,
                last_refresh_attempt: None,
            })),
            refresh_lock: Arc::new(Mutex::new(())),
            cache_ttl,
            refresh_cooldown,
            empty_retry_cooldown: refresh_cooldown.min(empty_retry_cooldown),
        }
    }

    fn read_cache(&self) -> RwLockReadGuard<'_, AppleJwksCache> {
        self.jwks_cache.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write_cache(&self) -> RwLockWriteGuard<'_, AppleJwksCache> {
        self.jwks_cache.write().unwrap_or_else(|e| e.into_inner())
    }

    // Verify an Apple ID token and return the claims if valid
    pub async fn verify_token(
        &self,
        token: &str,
        audience: &str,
        expected_nonce: Option<&str>,
    ) -> Result<AppleIdTokenClaims, ApiError> {
        self.verify_token_for_audiences(token, &[audience], expected_nonce)
            .await
    }

    pub(crate) async fn verify_token_for_audiences(
        &self,
        token: &str,
        audiences: &[&str],
        expected_nonce: Option<&str>,
    ) -> Result<AppleIdTokenClaims, ApiError> {
        // The caller supplies only the project's configured native audiences.
        // Never select an audience from the unverified token or request.
        if audiences.is_empty() {
            return Err(ApiError::InvalidJwt);
        }
        // Get the kid from the token header
        let header = decode_header(token).map_err(|_| {
            error!("Failed to decode JWT header");
            ApiError::InvalidJwt
        })?;

        let kid = header.kid.ok_or_else(|| {
            error!("JWT header doesn't contain kid");
            ApiError::InvalidJwt
        })?;

        debug!("Validating Apple JWT");
        // Get the matching public key
        let decoding_key = self.get_key_for_kid(&kid).await?;

        // Configure validation with more comprehensive checks
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(audiences);
        validation.set_issuer(&[APPLE_ISSUER.to_string()]);
        validation.validate_exp = true;
        validation.validate_nbf = true; // Validate "not before" if present
        validation.required_spec_claims = ["iss", "sub", "aud", "exp", "iat"]
            .iter()
            .map(|&s| s.to_string())
            .collect(); // Require these claims
        validation.leeway = 60; // 60 seconds of leeway for clock skew

        // Decode and verify the token
        let token_data =
            jsonwebtoken::decode::<AppleIdTokenClaims>(token, &decoding_key, &validation).map_err(
                |_| {
                    error!("JWT verification failed");
                    ApiError::InvalidJwt
                },
            )?;

        // Verify nonce if expected_nonce is provided
        if let Some(expected) = expected_nonce {
            match &token_data.claims.nonce {
                Some(token_nonce) => {
                    // OpenSecret retains the raw nonce while the client sends
                    // SHA256(raw nonce) to Apple. Apple returns that supplied
                    // value in the signed token.
                    use sha2::{Digest, Sha256};
                    let mut hasher = Sha256::new();
                    hasher.update(expected.as_bytes());
                    let hashed_nonce = hex::encode(hasher.finalize());

                    if &hashed_nonce != token_nonce {
                        error!("Nonce mismatch in Apple token");
                        return Err(ApiError::InvalidJwt);
                    }
                }
                None => {
                    error!("Expected nonce but none found in token");
                    return Err(ApiError::InvalidJwt);
                }
            }
        }

        debug!("Apple JWT successfully verified");
        Ok(token_data.claims)
    }

    // Get the appropriate key for the given kid, refreshing from Apple with
    // singleflight serialization and a refresh cooldown to prevent unknown-kid
    // outbound amplification.
    async fn get_key_for_kid(&self, kid: &str) -> Result<DecodingKey, ApiError> {
        let now = Instant::now();
        {
            let cache = self.read_cache();
            if cache.is_fresh(now, self.cache_ttl) {
                if let Some(key) = cache.keys.get(kid) {
                    return key.to_decoding_key();
                }
            }
        }

        // Serialize concurrent misses so only one outbound JWKS refresh runs
        // at a time.
        let _refresh_guard = self.refresh_lock.lock().await;

        let now = Instant::now();
        let should_refresh = {
            let cache = self.read_cache();
            let is_fresh = cache.is_fresh(now, self.cache_ttl);
            if is_fresh {
                if let Some(key) = cache.keys.get(kid) {
                    return key.to_decoding_key();
                }
            }
            // When no fresh keys are usable (cold start or TTL expiry), retry
            // on the shorter failure cooldown; when fresh keys are cached, keep
            // the full warm cooldown to bound unknown-kid amplification.
            let cooldown = if !is_fresh || cache.keys.is_empty() {
                self.empty_retry_cooldown
            } else {
                self.refresh_cooldown
            };
            cache
                .last_refresh_attempt
                .is_none_or(|attempt| now.saturating_duration_since(attempt) >= cooldown)
        };

        if should_refresh {
            debug!("Refreshing Apple JWKS cache");
            self.refresh_jwks().await?;
        }

        let now = Instant::now();
        let cache = self.read_cache();
        // Never trust cached keys beyond cache_ttl, even during cooldown
        // after a failed or cancelled refresh.
        if !cache.is_fresh(now, self.cache_ttl) {
            error!("Apple JWKS cache is stale or empty after refresh check");
            return Err(ApiError::InternalServerError);
        }
        let key = cache.keys.get(kid).ok_or_else(|| {
            error!("Apple signing key not found after JWKS check");
            ApiError::InvalidJwt
        })?;

        key.to_decoding_key()
    }

    // Fetch fresh keys from Apple's JWKS endpoint (caller holds `refresh_lock`)
    async fn refresh_jwks(&self) -> Result<(), ApiError> {
        #[derive(Deserialize)]
        struct JwksResponse {
            keys: Vec<JwksKey>,
        }

        #[derive(Deserialize)]
        struct JwksKey {
            kty: String,
            kid: String,
            #[serde(rename = "use")]
            use_type: String,
            alg: String,
            n: String,
            e: String,
        }

        // Stamp cooldown completion time on error or cancellation. On the happy
        // path, we stamp under the single success write lock and disarm before
        // returning so lock scopes are strictly disjoint.
        let mut attempt_guard = RefreshAttemptGuard::new(&self.jwks_cache);

        info!("Fetching Apple JWKS");
        let response = self
            .http_client
            .get(&self.jwks_url)
            .send()
            .await
            .map_err(|_| {
                error!("Failed to fetch Apple JWKS");
                ApiError::InternalServerError
            })?;

        if !response.status().is_success() {
            error!("Apple JWKS request failed: {}", response.status());
            return Err(ApiError::InternalServerError);
        }

        let body = read_body_limited(response, MAX_JWKS_RESPONSE_BYTES)
            .await
            .map_err(|err| {
                match err {
                    BodyReadError::TooLarge { max_bytes } => {
                        error!("Apple JWKS response exceeded {max_bytes} bytes");
                    }
                    BodyReadError::Transport(_) => {
                        error!("Failed to read Apple JWKS response body");
                    }
                }
                ApiError::InternalServerError
            })?;

        let jwks: JwksResponse = serde_json::from_slice(&body).map_err(|_| {
            error!("Failed to parse Apple JWKS response");
            ApiError::InternalServerError
        })?;

        if jwks.keys.is_empty() {
            error!("Apple JWKS response contained zero keys");
            return Err(ApiError::InternalServerError);
        }

        let key_count = {
            let mut cache = self.write_cache();
            cache.keys.clear();

            for key in jwks.keys {
                cache.keys.insert(
                    key.kid.clone(),
                    AppleKey {
                        kty: key.kty,
                        kid: key.kid,
                        use_type: key.use_type,
                        alg: key.alg,
                        n: key.n,
                        e: key.e,
                    },
                );
            }

            let refreshed_at = Instant::now();
            cache.last_updated = Some(refreshed_at);
            cache.last_refresh_attempt = Some(refreshed_at);
            cache.keys.len()
        };
        attempt_guard.disarm();

        debug!("Apple JWKS cache refreshed with {} keys", key_count);
        Ok(())
    }
}

// Validates an Apple ID token using the provided verifier
pub async fn validate_apple_native_token(
    verifier: &AppleJwtVerifier,
    identity_token: &str,
    client_id: &str,
    nonce: Option<&str>,
) -> Result<AppleIdTokenClaims, ApiError> {
    verifier
        .verify_token(identity_token, client_id, nonce)
        .await
}

// Apple client secret JWT claims structure
#[derive(Serialize)]
pub struct AppleClientSecretClaims {
    iss: String, // Team ID
    iat: i64,    // Issued at timestamp
    exp: i64,    // Expiration timestamp
    aud: String, // Audience (always "https://appleid.apple.com")
    sub: String, // Client ID (your Services ID)
}

/// Generates an Apple client secret JWT
///
/// This function creates and signs a JWT that Apple requires for the token
/// exchange step of OAuth2. Apple doesn't use a static client secret like
/// other providers; instead, it requires a JWT signed with your private key.
///
/// * `team_id` - Your Apple Developer Team ID (10-character string)
/// * `key_id` - The Key ID for your private key from Apple Developer portal (10-character string)
/// * `private_key_pem` - The .p8 private key content (PEM format)
/// * `client_id` - Your Apple Services ID (for web flows) or App ID (for native flows)
///
/// Returns a signed JWT string or an error
pub fn generate_apple_client_secret(
    team_id: &str,
    key_id: &str,
    private_key_pem: &str,
    client_id: &str,
) -> Result<String, Box<dyn std::error::Error>> {
    debug!("Generating Apple client secret JWT");

    // Create JWT header with ES256 algorithm and Key ID
    let mut header = Header::new(Algorithm::ES256);
    header.kid = Some(key_id.to_owned());

    // Current timestamp for iat claim
    // Backdate by 60 seconds to account for potential clock drift
    let now = Utc::now().timestamp() - 60;

    // Create claims - exp must be less than 6 months (15,777,000 seconds) in the future
    // Using 5 months (150 days) to be safe
    let exp_time = now + 60 * 60 * 24 * 150; // 150 days in seconds

    let claims = AppleClientSecretClaims {
        iss: team_id.to_owned(),
        iat: now,
        exp: exp_time,
        aud: "https://appleid.apple.com".to_owned(),
        sub: client_id.to_owned(),
    };

    // Check if the private key looks like a PEM format
    let has_begin = private_key_pem.contains("-----BEGIN");
    let has_end = private_key_pem.contains("-----END");

    if !has_begin || !has_end {
        error!("Private key doesn't appear to be in PEM format");
        return Err("Invalid private key format - not a valid PEM".into());
    }

    // Create ES256 encoding key from the PEM-formatted private key
    let key = EncodingKey::from_ec_pem(private_key_pem.as_bytes()).map_err(|e| {
        error!("Failed to create encoding key from PEM");
        Box::new(e) as Box<dyn std::error::Error>
    })?;

    // Sign JWT with the private key
    let token = encode(&header, &claims, &key).map_err(|e| {
        error!("Failed to encode JWT");
        Box::new(e) as Box<dyn std::error::Error>
    })?;

    debug!("Generated Apple client secret JWT successfully");
    Ok(token)
}

#[cfg(test)]
pub(crate) use tests::generate_test_ec_keypair_pems;

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::{
        encoding::{AsDer, Pkcs8V1Der, PublicKeyX509Der},
        rsa,
        signature::{
            EcdsaKeyPair, KeyPair as _, ECDSA_P256_SHA256_FIXED_SIGNING,
            ECDSA_P384_SHA384_FIXED_SIGNING,
        },
    };
    use base64::{
        engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
        Engine as _,
    };

    fn der_to_pem(label: &str, der: &[u8]) -> String {
        let encoded = STANDARD.encode(der);
        let mut pem = format!("-----BEGIN {label}-----\n");
        for chunk in encoded.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(chunk).expect("base64 is valid UTF-8"));
            pem.push('\n');
        }
        pem.push_str(&format!("-----END {label}-----\n"));
        pem
    }

    pub(crate) fn generate_test_ec_keypair_pems() -> (String, String) {
        let key_pair = EcdsaKeyPair::generate(&ECDSA_P256_SHA256_FIXED_SIGNING)
            .expect("EC key should generate");
        let private_der = key_pair.to_pkcs8v1().expect("private key should serialize");
        let public_der: PublicKeyX509Der<'static> = key_pair
            .public_key()
            .as_der()
            .expect("public key should serialize");

        (
            der_to_pem("PRIVATE KEY", private_der.as_ref()),
            der_to_pem("PUBLIC KEY", public_der.as_ref()),
        )
    }

    fn generate_test_rsa_key_material() -> (String, String, String) {
        let key_pair =
            rsa::KeyPair::generate(rsa::KeySize::Rsa2048).expect("RSA key should generate");
        let private_der: Pkcs8V1Der<'static> =
            key_pair.as_der().expect("private key should serialize");
        let private_pem = der_to_pem("PRIVATE KEY", private_der.as_ref());

        let modulus = URL_SAFE_NO_PAD.encode(
            key_pair
                .public_key()
                .modulus()
                .big_endian_without_leading_zero(),
        );
        let exponent = URL_SAFE_NO_PAD.encode(
            key_pair
                .public_key()
                .exponent()
                .big_endian_without_leading_zero(),
        );

        (private_pem, modulus, exponent)
    }

    #[derive(Debug, Deserialize)]
    struct TestAppleClientSecretClaims {
        iss: String,
        iat: i64,
        exp: i64,
        aud: String,
        sub: String,
    }

    #[test]
    fn hosted_oauth_pin_vectors_cover_all_providers_and_reject_bad_keys() {
        use crate::hosted::oauth_pin;
        use base64::engine::general_purpose::STANDARD;
        use sha2::{Digest, Sha256};

        // Same bytes, different provider-specific domains. The fixed vectors
        // catch changes to the version, separators or byte representation.
        for (provider, expected) in [
            (
                "google",
                "65b2fc3f334afd66bf734e6329555d032068d7d6986b6dbdcca6b072dba09803",
            ),
            (
                "github",
                "5a5ba6a7ec8aca4143b15b14df1fcf4d39ae391dde80f13a7846068519ef61d2",
            ),
        ] {
            assert_eq!(
                hex::encode(oauth_pin(provider, b"synthetic-client-secret").unwrap()),
                expected
            );
            assert!(oauth_pin(provider, b"").is_err());
        }
        assert!(oauth_pin("other", b"synthetic-client-secret").is_err());

        // Decode the public SPKI PEM independently of the rustls
        // parsing and signing path used for discovery.
        let (private, public) = generate_test_ec_keypair_pems();
        let spki_b64: String = public
            .lines()
            .filter(|line| !line.starts_with("-----"))
            .collect();
        let spki = STANDARD.decode(spki_b64).unwrap();
        let expected: [u8; 32] = Sha256::digest(spki).into();
        for pem in [private.clone(), private.replace('\n', "\r\n")] {
            assert_eq!(
                oauth_pin("apple", STANDARD.encode(pem).as_bytes()).unwrap(),
                expected
            );
        }
        let wrong_key = EcdsaKeyPair::generate(&ECDSA_P384_SHA384_FIXED_SIGNING).unwrap();
        let wrong_key_pem = der_to_pem("PRIVATE KEY", wrong_key.to_pkcs8v1().unwrap().as_ref());
        for invalid in [
            String::new(),
            "invalid-base64".into(),
            STANDARD.encode(b"invalid-key"),
            STANDARD.encode(public),
            STANDARD.encode(wrong_key_pem),
        ] {
            assert!(oauth_pin("apple", invalid.as_bytes()).is_err());
        }
    }

    #[test]
    fn test_generate_apple_client_secret_round_trip() {
        let (private_key_pem, public_key_pem) = generate_test_ec_keypair_pems();

        let token = generate_apple_client_secret(
            "TEAM123456",
            "KEY1234567",
            &private_key_pem,
            "com.opensecret.test",
        )
        .expect("should generate Apple client secret");

        let header = decode_header(&token).expect("header should decode");
        assert_eq!(header.alg, Algorithm::ES256);
        assert_eq!(header.kid.as_deref(), Some("KEY1234567"));

        let mut validation = Validation::new(Algorithm::ES256);
        validation.set_audience(&[APPLE_ISSUER]);

        let decoded = jsonwebtoken::decode::<TestAppleClientSecretClaims>(
            &token,
            &DecodingKey::from_ec_pem(public_key_pem.as_bytes()).expect("public key should parse"),
            &validation,
        )
        .expect("token should decode");

        assert_eq!(decoded.claims.iss, "TEAM123456");
        assert_eq!(decoded.claims.aud, APPLE_ISSUER);
        assert_eq!(decoded.claims.sub, "com.opensecret.test");
        assert!(decoded.claims.exp > decoded.claims.iat);
    }

    #[test]
    fn test_apple_key_rsa_components_decode_rs256_token() {
        let (private_key_pem, modulus, exponent) = generate_test_rsa_key_material();

        let claims = AppleIdTokenClaims {
            iss: APPLE_ISSUER.to_string(),
            sub: "apple-user-id".to_string(),
            aud: "com.opensecret.test".to_string(),
            exp: Utc::now().timestamp() + 3600,
            iat: Utc::now().timestamp(),
            email: Some("user@example.com".to_string()),
            email_verified: Some(true),
            is_private_email: Some(false),
            nonce: None,
            nonce_supported: Some(true),
            real_user_status: Some(1),
            auth_time: None,
        };

        let token = encode(
            &Header::new(Algorithm::RS256),
            &claims,
            &EncodingKey::from_rsa_pem(private_key_pem.as_bytes())
                .expect("private key should parse"),
        )
        .expect("token should encode");

        let apple_key = AppleKey {
            kty: "RSA".to_string(),
            kid: "rsa01".to_string(),
            use_type: "sig".to_string(),
            alg: "RS256".to_string(),
            n: modulus,
            e: exponent,
        };

        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_audience(&["com.opensecret.test"]);
        validation.set_issuer(&[APPLE_ISSUER]);
        validation.required_spec_claims = ["iss", "sub", "aud", "exp", "iat"]
            .iter()
            .map(|claim| claim.to_string())
            .collect();

        let decoded = jsonwebtoken::decode::<AppleIdTokenClaims>(
            &token,
            &apple_key
                .to_decoding_key()
                .expect("components should parse"),
            &validation,
        )
        .expect("token should decode");

        assert_eq!(decoded.claims.sub, "apple-user-id");
        assert_eq!(decoded.claims.aud, "com.opensecret.test");
    }

    #[tokio::test]
    async fn configured_native_audiences_accept_only_exact_signed_matches() {
        let (private_key_pem, modulus, exponent) = generate_test_rsa_key_material();
        let verifier = AppleJwtVerifier::new();
        {
            let mut cache = verifier.write_cache();
            cache.last_updated = Some(Instant::now());
            cache.keys.insert(
                "native-test".to_string(),
                AppleKey {
                    kty: "RSA".to_string(),
                    kid: "native-test".to_string(),
                    use_type: "sig".to_string(),
                    alg: "RS256".to_string(),
                    n: modulus,
                    e: exponent,
                },
            );
        }
        let settings = crate::models::project_settings::AppleOAuthSettings {
            client_id: "com.example.app".to_string(),
            additional_native_client_ids: Some(vec!["com.example.app.dev".to_string()]),
            ..Default::default()
        };
        let encoding_key = EncodingKey::from_rsa_pem(private_key_pem.as_bytes()).unwrap();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("native-test".to_string());
        let base_claims = serde_json::json!({
            "iss": APPLE_ISSUER, "sub": "same-team-user",
            "aud": "com.example.app", "iat": Utc::now().timestamp(),
            "exp": Utc::now().timestamp() + 3600,
            "nonce": hex::encode(sha2::Sha256::digest(b"raw-nonce")),
        });
        use sha2::Digest;
        for (audience, accepted) in [
            ("com.example.app", true),
            ("com.example.app.dev", true),
            ("com.example.app.services", false),
            ("com.example.app.dev.evil", false),
            ("com.example.App.dev", false),
            ("com.other.app", false),
        ] {
            let mut claims = base_claims.clone();
            claims["aud"] = serde_json::json!(audience);
            let token = encode(&header, &claims, &encoding_key).unwrap();
            assert_eq!(
                verifier
                    .verify_token_for_audiences(
                        &token,
                        &settings.native_client_ids(),
                        Some("raw-nonce")
                    )
                    .await
                    .is_ok(),
                accepted
            );
            // Existing web verification still accepts only its selected Services ID.
            assert_eq!(
                verifier
                    .verify_token(&token, "com.example.app.services", Some("raw-nonce"))
                    .await
                    .is_ok(),
                audience == "com.example.app.services"
            );
        }
        for (field, value) in [
            ("iss", serde_json::json!("https://attacker.example")),
            ("exp", serde_json::json!(Utc::now().timestamp() - 120)),
            ("nonce", serde_json::json!("wrong-nonce")),
            ("nonce", serde_json::Value::Null),
        ] {
            let mut claims = base_claims.clone();
            claims[field] = value;
            let token = encode(&header, &claims, &encoding_key).unwrap();
            assert!(verifier
                .verify_token_for_audiences(
                    &token,
                    &settings.native_client_ids(),
                    Some("raw-nonce")
                )
                .await
                .is_err());
        }
        let token = encode(&header, &base_claims, &encoding_key).unwrap();
        assert!(verifier
            .verify_token_for_audiences(&token, &[], None)
            .await
            .is_err());
        let (other_private_key, _, _) = generate_test_rsa_key_material();
        let forged = encode(
            &header,
            &base_claims,
            &EncodingKey::from_rsa_pem(other_private_key.as_bytes()).unwrap(),
        )
        .unwrap();
        assert!(verifier
            .verify_token_for_audiences(&forged, &settings.native_client_ids(), Some("raw-nonce"))
            .await
            .is_err());
        let legacy = crate::models::project_settings::AppleOAuthSettings {
            client_id: "com.example.app".to_string(),
            ..Default::default()
        };
        let mut dev_claims = base_claims;
        dev_claims["aud"] = serde_json::json!("com.example.app.dev");
        let dev_token = encode(&header, &dev_claims, &encoding_key).unwrap();
        assert!(verifier
            .verify_token_for_audiences(&dev_token, &legacy.native_client_ids(), Some("raw-nonce"))
            .await
            .is_err());
    }

    #[tokio::test]
    async fn jwks_unknown_kid_flood_is_singleflighted_and_cooldown_bounded() {
        use axum::{routing::get, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let (_, modulus, exponent) = generate_test_rsa_key_material();
        let hits = Arc::new(AtomicUsize::new(0));
        let observed = hits.clone();
        let app = Router::new().route(
            "/auth/keys",
            get(move || {
                let observed = observed.clone();
                let modulus = modulus.clone();
                let exponent = exponent.clone();
                async move {
                    observed.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    Json(serde_json::json!({
                        "keys": [{
                            "kty": "RSA",
                            "kid": "real-apple-kid",
                            "use": "sig",
                            "alg": "RS256",
                            "n": modulus,
                            "e": exponent
                        }]
                    }))
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let verifier = Arc::new(AppleJwtVerifier::with_config(
            format!("http://{address}/auth/keys"),
            JWKS_CACHE_TTL,
            Duration::from_secs(60),
            JWKS_EMPTY_RETRY_COOLDOWN,
            JWKS_REQUEST_TIMEOUT,
        ));

        // 20 concurrent unknown-kid lookups must trigger at most one outbound fetch.
        let mut tasks = Vec::new();
        for i in 0..20 {
            let verifier = verifier.clone();
            tasks.push(tokio::spawn(async move {
                verifier.get_key_for_kid(&format!("fake-kid-{i}")).await
            }));
        }
        for task in tasks {
            assert!(matches!(task.await.unwrap(), Err(ApiError::InvalidJwt)));
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Subsequent unknown-kid misses within cooldown must not refetch, while
        // the real cached key still succeeds.
        assert!(matches!(
            verifier.get_key_for_kid("another-fake-kid").await,
            Err(ApiError::InvalidJwt)
        ));
        assert!(verifier.get_key_for_kid("real-apple-kid").await.is_ok());
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        server.abort();
    }

    #[tokio::test]
    async fn jwks_refuses_redirects_and_oversized_bodies() {
        use axum::{
            http::{header, StatusCode},
            routing::get,
            Router,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let (_, modulus, exponent) = generate_test_rsa_key_material();
        let valid_jwks_prefix = format!(
            "{{\"keys\":[{{\"kty\":\"RSA\",\"kid\":\"oversized-kid\",\"use\":\"sig\",\"alg\":\"RS256\",\"n\":\"{modulus}\",\"e\":\"{exponent}\"}}]}}"
        );
        // Valid JSON padded with leading spaces to exceed MAX_JWKS_RESPONSE_BYTES
        // so the test proves size-limit enforcement rather than JSON parse failure.
        let padded_valid_jwks = format!(
            "{}{}",
            " ".repeat(MAX_JWKS_RESPONSE_BYTES + 1 - valid_jwks_prefix.len()),
            valid_jwks_prefix
        );
        assert!(padded_valid_jwks.len() > MAX_JWKS_RESPONSE_BYTES);
        assert!(serde_json::from_str::<serde_json::Value>(&padded_valid_jwks).is_ok());

        let target_hits = Arc::new(AtomicUsize::new(0));
        let hits = target_hits.clone();
        let app = Router::new()
            .route(
                "/redirect",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/target")]) }),
            )
            .route(
                "/target",
                get(move || {
                    hits.fetch_add(1, Ordering::SeqCst);
                    async { StatusCode::OK }
                }),
            )
            .route(
                "/oversized",
                get(move || {
                    let body = padded_valid_jwks.clone();
                    async move { (StatusCode::OK, body) }
                }),
            );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let redirect_verifier = AppleJwtVerifier::with_config(
            format!("http://{address}/redirect"),
            JWKS_CACHE_TTL,
            Duration::from_secs(60),
            JWKS_EMPTY_RETRY_COOLDOWN,
            JWKS_REQUEST_TIMEOUT,
        );
        assert!(matches!(
            redirect_verifier.get_key_for_kid("any").await,
            Err(ApiError::InternalServerError)
        ));
        assert_eq!(target_hits.load(Ordering::SeqCst), 0);

        let big_verifier = AppleJwtVerifier::with_config(
            format!("http://{address}/oversized"),
            JWKS_CACHE_TTL,
            Duration::from_secs(60),
            JWKS_EMPTY_RETRY_COOLDOWN,
            JWKS_REQUEST_TIMEOUT,
        );
        assert!(matches!(
            big_verifier.get_key_for_kid("oversized-kid").await,
            Err(ApiError::InternalServerError)
        ));

        server.abort();
    }

    #[tokio::test]
    async fn jwks_refuses_expired_keys_after_failed_or_empty_refresh_and_recovers() {
        use axum::{http::StatusCode, response::IntoResponse, routing::get, Json, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let (_, modulus, exponent) = generate_test_rsa_key_material();
        let mode = Arc::new(AtomicUsize::new(0)); // 0 = 500, 1 = empty keys, 2 = healthy
        let hits = Arc::new(AtomicUsize::new(0));
        let server_mode = mode.clone();
        let server_hits = hits.clone();
        let server_mod = modulus.clone();
        let server_exp = exponent.clone();
        let app = Router::new().route(
            "/auth/keys",
            get(move || {
                let server_mode = server_mode.clone();
                let server_hits = server_hits.clone();
                let server_mod = server_mod.clone();
                let server_exp = server_exp.clone();
                async move {
                    server_hits.fetch_add(1, Ordering::SeqCst);
                    match server_mode.load(Ordering::SeqCst) {
                        0 => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
                        1 => Json(serde_json::json!({ "keys": [] })).into_response(),
                        _ => Json(serde_json::json!({
                            "keys": [{
                                "kty": "RSA",
                                "kid": "expired-kid",
                                "use": "sig",
                                "alg": "RS256",
                                "n": server_mod,
                                "e": server_exp
                            }]
                        }))
                        .into_response(),
                    }
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        // Use a short cache_ttl so TTL expiry is deterministically exercised
        // even on ephemeral CI runners whose monotonic clock uptime is < 1h.
        let verifier = AppleJwtVerifier::with_config(
            format!("http://{address}/auth/keys"),
            Duration::from_millis(60),
            Duration::from_secs(60),
            Duration::from_millis(80),
            Duration::from_secs(5),
        );
        {
            let mut cache = verifier.write_cache();
            cache.last_updated = Some(Instant::now());
            assert!(cache.last_updated.is_some());
            cache.keys.insert(
                "expired-kid".to_string(),
                AppleKey {
                    kty: "RSA".to_string(),
                    kid: "expired-kid".to_string(),
                    use_type: "sig".to_string(),
                    alg: "RS256".to_string(),
                    n: modulus,
                    e: exponent,
                },
            );
        }

        // While within TTL, the cached key is accepted with zero outbound fetches.
        assert!(verifier.get_key_for_kid("expired-kid").await.is_ok());
        assert_eq!(hits.load(Ordering::SeqCst), 0);

        // Wait past cache_ttl so `last_updated` is `Some(expired)` (not `None`).
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(verifier.read_cache().last_updated.is_some());

        // First call tries to refresh, fails with 500, and must NOT serve expired key.
        assert!(matches!(
            verifier.get_key_for_kid("expired-kid").await,
            Err(ApiError::InternalServerError)
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Second call during cooldown must still refuse the expired key (0 extra fetches).
        assert!(matches!(
            verifier.get_key_for_kid("expired-kid").await,
            Err(ApiError::InternalServerError)
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // After retry cooldown, an empty keyset response also fails closed without
        // serving the expired key.
        tokio::time::sleep(Duration::from_millis(100)).await;
        mode.store(1, Ordering::SeqCst);
        assert!(matches!(
            verifier.get_key_for_kid("expired-kid").await,
            Err(ApiError::InternalServerError)
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(matches!(
            verifier.get_key_for_kid("expired-kid").await,
            Err(ApiError::InternalServerError)
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        // Once Apple recovers and cooldown passes, refresh succeeds and key works.
        tokio::time::sleep(Duration::from_millis(100)).await;
        mode.store(2, Ordering::SeqCst);
        assert!(verifier.get_key_for_kid("expired-kid").await.is_ok());
        assert_eq!(hits.load(Ordering::SeqCst), 3);

        server.abort();
    }

    #[tokio::test]
    async fn jwks_slow_cold_failure_and_cancellation_apply_completion_cooldown() {
        use axum::{http::StatusCode, routing::get, Router};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = hits.clone();
        let app = Router::new().route(
            "/slow",
            get(move || {
                let server_hits = server_hits.clone();
                async move {
                    server_hits.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_secs(5)).await;
                    StatusCode::OK
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        // Request timeout (200ms) exceeds empty_retry_cooldown (80ms).
        // Because cooldown is stamped at completion rather than start, queued
        // waiters must NOT immediately fire another slow fetch after the first
        // times out.
        let verifier = Arc::new(AppleJwtVerifier::with_config(
            format!("http://{address}/slow"),
            JWKS_CACHE_TTL,
            Duration::from_secs(60),
            Duration::from_millis(80),
            Duration::from_millis(200),
        ));

        let mut tasks = Vec::new();
        for _ in 0..8 {
            let verifier = verifier.clone();
            tasks.push(tokio::spawn(async move {
                verifier.get_key_for_kid("cold-kid").await
            }));
        }
        for task in tasks {
            assert!(matches!(
                task.await.unwrap(),
                Err(ApiError::InternalServerError)
            ));
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Cancellation after empty_retry_cooldown (110ms > 80ms) but before
        // request_timeout (200ms) proves Drop stamps cooldown at cancellation
        // time rather than start time.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let cancelled = tokio::time::timeout(
            Duration::from_millis(110),
            verifier.get_key_for_kid("cold-kid"),
        )
        .await;
        assert!(cancelled.is_err());
        assert_eq!(hits.load(Ordering::SeqCst), 2);
        assert!(matches!(
            verifier.get_key_for_kid("cold-kid").await,
            Err(ApiError::InternalServerError)
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        server.abort();
    }

    #[tokio::test]
    async fn jwks_key_rotation_fails_during_warm_cooldown_and_recovers_after() {
        use axum::{routing::get, Json, Router};
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        use tokio::net::TcpListener;

        let (_, modulus, exponent) = generate_test_rsa_key_material();
        let rotated = Arc::new(AtomicBool::new(false));
        let hits = Arc::new(AtomicUsize::new(0));
        let server_rotated = rotated.clone();
        let server_hits = hits.clone();
        let app = Router::new().route(
            "/auth/keys",
            get(move || {
                let server_rotated = server_rotated.clone();
                let server_hits = server_hits.clone();
                let modulus = modulus.clone();
                let exponent = exponent.clone();
                async move {
                    server_hits.fetch_add(1, Ordering::SeqCst);
                    let kid = if server_rotated.load(Ordering::SeqCst) {
                        "apple-kid-v2"
                    } else {
                        "apple-kid-v1"
                    };
                    Json(serde_json::json!({
                        "keys": [{
                            "kty": "RSA",
                            "kid": kid,
                            "use": "sig",
                            "alg": "RS256",
                            "n": modulus,
                            "e": exponent
                        }]
                    }))
                }
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let verifier = AppleJwtVerifier::with_config(
            format!("http://{address}/auth/keys"),
            JWKS_CACHE_TTL,
            Duration::from_millis(120),
            Duration::from_millis(50),
            Duration::from_secs(5),
        );

        assert!(verifier.get_key_for_kid("apple-kid-v1").await.is_ok());
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Rotate upstream during warm cooldown: new kid is rejected until cooldown elapses.
        rotated.store(true, Ordering::SeqCst);
        assert!(matches!(
            verifier.get_key_for_kid("apple-kid-v2").await,
            Err(ApiError::InvalidJwt)
        ));
        assert_eq!(hits.load(Ordering::SeqCst), 1);

        // Once cooldown elapses, the verifier refreshes and accepts the rotated key.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(verifier.get_key_for_kid("apple-kid-v2").await.is_ok());
        assert_eq!(hits.load(Ordering::SeqCst), 2);

        server.abort();
    }
}
