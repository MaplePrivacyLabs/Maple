//! Reusable hardened provider OAuth PKCE (`S256`) helper for cloud sandbox
//! providers (starting with Tinfoil's first-party OAuth Apps at
//! `https://dash.tinfoil.sh/oauth/authorize` + `https://api.tinfoil.sh/oauth/{token,revoke}`
//! with `scope=bunkers:manage`).
//!
//! Deliberately separate from `rmcp` MCP OAuth (`agent/mcp/oauth.rs`), which
//! couples completion to MCP transport probing and rejects static public clients.
//! Reuses Work's hardened loopback listener pattern (`TcpSocket::new_v4`,
//! Windows `SO_EXCLUSIVEADDRUSE`, loopback-only peer check, strict `httparse`
//! `Host`/path/state verification) and `sign_in_page_response` CSP page.

use crate::sign_in_page::sign_in_page_response;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rand::RngCore;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpSocket, TcpStream};
use zeroize::{Zeroize, ZeroizeOnDrop};

pub const TINFOIL_AUTHORIZE_ORIGIN: &str = "https://dash.tinfoil.sh";
pub const TINFOIL_API_ORIGIN: &str = "https://api.tinfoil.sh";
/// Legacy Clerk issuer retained only for refreshing/revoking pre-existing stored
/// `ClerkOAuth` credentials from earlier development builds.
pub const TINFOIL_CLERK_ISSUER: &str = "https://clerk.tinfoil.sh";
pub const TINFOIL_OAUTH_SCOPES: &str = "bunkers:manage";
pub const TINFOIL_OAUTH_CALLBACK_PATH: &str = "/oauth/callback";
/// Registered public Maple Work OAuth App client ID on Tinfoil (`dash.tinfoil.sh`).
/// Public clients use PKCE (`S256`) with no client secret.
pub const DEFAULT_TINFOIL_OAUTH_CLIENT_ID: &str =
    "oauthc_SJfuonM4conTnsPGLGJaG5XvoPHX7sR0yvWablHpWp1oN27b";
pub const TINFOIL_OAUTH_CLIENT_ID_ENV: &str = "MAPLE_TINFOIL_OAUTH_CLIENT_ID";
pub const TINFOIL_OAUTH_REDIRECT_PORT_ENV: &str = "MAPLE_TINFOIL_OAUTH_REDIRECT_PORT";

const READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REQUEST_BYTES: usize = 8192;
pub const OAUTH_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Returns the active Tinfoil OAuth client ID for the current build profile.
///
/// Packaged production builds always use the compiled `DEFAULT_TINFOIL_OAUTH_CLIENT_ID`.
/// Non-production builds allow overriding via `MAPLE_TINFOIL_OAUTH_CLIENT_ID`.
pub fn configured_tinfoil_oauth_client_id_for_profile(allow_env_override: bool) -> String {
    if allow_env_override
        && let Ok(val) = std::env::var(TINFOIL_OAUTH_CLIENT_ID_ENV)
        && !val.trim().is_empty()
    {
        return val.trim().to_owned();
    }
    DEFAULT_TINFOIL_OAUTH_CLIENT_ID.to_owned()
}

/// Returns the configured Tinfoil OAuth client ID (honoring env override if set,
/// otherwise falling back to the compiled public Maple Work client ID).
pub fn configured_tinfoil_oauth_client_id() -> Option<String> {
    Some(configured_tinfoil_oauth_client_id_for_profile(true))
}

/// Optional fixed loopback callback port when required for local testing
/// (defaults to `0` — dynamic ephemeral loopback port per RFC 8252).
pub fn configured_tinfoil_oauth_redirect_port_for_profile(allow_env_override: bool) -> u16 {
    if allow_env_override
        && let Ok(val) = std::env::var(TINFOIL_OAUTH_REDIRECT_PORT_ENV)
        && let Ok(port) = val.trim().parse::<u16>()
    {
        return port;
    }
    0
}

pub fn configured_tinfoil_oauth_redirect_port() -> u16 {
    configured_tinfoil_oauth_redirect_port_for_profile(true)
}

/// Static OAuth provider endpoints and client registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderOAuthConfig {
    pub authorize_url: String,
    pub token_url: String,
    pub revoke_url: String,
    pub auth_context_url: String,
    pub client_id: String,
    pub scopes: String,
    pub resource: Option<String>,
    pub callback_path: String,
    pub fixed_port: u16,
}

impl ProviderOAuthConfig {
    /// First-party Tinfoil OAuth App configuration (`scope=bunkers:manage`).
    pub fn tinfoil(client_id: impl Into<String>) -> Self {
        Self::tinfoil_for_profile(client_id, true)
    }

    pub fn tinfoil_for_profile(client_id: impl Into<String>, allow_env_override: bool) -> Self {
        Self {
            authorize_url: format!("{TINFOIL_AUTHORIZE_ORIGIN}/oauth/authorize"),
            token_url: format!("{TINFOIL_API_ORIGIN}/oauth/token"),
            revoke_url: format!("{TINFOIL_API_ORIGIN}/oauth/revoke"),
            auth_context_url: format!("{TINFOIL_API_ORIGIN}/api/auth/context"),
            client_id: client_id.into(),
            scopes: TINFOIL_OAUTH_SCOPES.to_owned(),
            resource: None,
            callback_path: TINFOIL_OAUTH_CALLBACK_PATH.to_owned(),
            fixed_port: configured_tinfoil_oauth_redirect_port_for_profile(allow_env_override),
        }
    }

    /// Legacy Clerk OAuth configuration for refreshing/revoking previously stored
    /// `ClerkOAuth` credentials.
    pub fn tinfoil_clerk_legacy(issuer: impl Into<String>, client_id: impl Into<String>) -> Self {
        let raw_issuer = issuer.into();
        let trimmed = raw_issuer.trim().trim_end_matches('/');
        let base = if trimmed.is_empty() {
            TINFOIL_CLERK_ISSUER
        } else {
            trimmed
        };
        Self {
            authorize_url: format!("{base}/oauth/authorize"),
            token_url: format!("{base}/oauth/token"),
            revoke_url: format!("{base}/oauth/token/revoke"),
            auth_context_url: format!("{base}/oauth/userinfo"),
            client_id: client_id.into(),
            scopes: "offline_access user:org:read tinfoil:api email".to_owned(),
            resource: Some(TINFOIL_API_ORIGIN.to_owned()),
            callback_path: TINFOIL_OAUTH_CALLBACK_PATH.to_owned(),
            fixed_port: 0,
        }
    }

    pub fn authorize_endpoint(&self) -> &str {
        &self.authorize_url
    }

    pub fn token_endpoint(&self) -> &str {
        &self.token_url
    }

    pub fn auth_context_endpoint(&self) -> &str {
        &self.auth_context_url
    }

    pub fn revoke_endpoint(&self) -> &str {
        &self.revoke_url
    }
}

/// Ephemeral PKCE (`S256`) verifier + challenge pair.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct PkcePair {
    verifier: String,
    #[zeroize(skip)]
    challenge: String,
}

impl PkcePair {
    pub fn generate() -> Result<Self, String> {
        let mut bytes = [0u8; 32];
        rand::rngs::OsRng
            .try_fill_bytes(&mut bytes)
            .map_err(|_| "Could not generate PKCE entropy.".to_owned())?;
        let verifier = URL_SAFE_NO_PAD.encode(bytes);
        bytes.zeroize();
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Ok(Self {
            verifier,
            challenge,
        })
    }

    pub fn verifier(&self) -> &str {
        &self.verifier
    }

    pub fn challenge(&self) -> &str {
        &self.challenge
    }
}

/// OAuth token response returned by `/oauth/token`.
#[derive(Clone, Zeroize, ZeroizeOnDrop, Deserialize)]
pub struct OAuthTokenResponse {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub token_type: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

impl std::fmt::Debug for OAuthTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OAuthTokenResponse")
            .field("access_token", &"[REDACTED]")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_in", &self.expires_in)
            .field("token_type", &self.token_type)
            .finish()
    }
}

/// Organization metadata nested inside `GET /api/auth/context`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TinfoilAuthOrganization {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// Non-secret account context returned by `GET https://api.tinfoil.sh/api/auth/context`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TinfoilAuthContext {
    #[serde(default)]
    pub user_id: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub context_type: Option<String>,
    #[serde(default)]
    pub organization: Option<TinfoilAuthOrganization>,
}

impl TinfoilAuthContext {
    /// Format a concise non-secret label for Settings → Remote computers.
    pub fn display_label(&self) -> Option<String> {
        let email = self
            .email
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let org_name = self
            .organization
            .as_ref()
            .map(|o| o.name.trim())
            .filter(|s| !s.is_empty());
        match (email, org_name) {
            (Some(e), Some(org)) => Some(format!("{e} ({org})")),
            (Some(e), None) => Some(e.to_owned()),
            (None, Some(org)) => Some(org.to_owned()),
            (None, None) => None,
        }
    }
}

/// Hardened one-attempt loopback OAuth callback listener.
pub struct LoopbackOAuthListener {
    listener: TcpListener,
    port: u16,
    state: String,
    callback_path: String,
}

pub enum CallbackOutcome {
    Code {
        code: String,
        responder: CallbackResponder,
    },
    Error {
        error: String,
        responder: CallbackResponder,
    },
}

pub struct CallbackResponder(TcpStream);

impl CallbackResponder {
    pub async fn finish_ok(mut self, title: &'static str, message: &'static str) {
        let response = sign_in_page_response("200 OK", title, message);
        let _ = tokio::time::timeout(READ_TIMEOUT, self.0.write_all(response.as_bytes())).await;
    }

    pub async fn finish_error(mut self, title: &'static str, message: &'static str) {
        let response = sign_in_page_response("400 Bad Request", title, message);
        let _ = tokio::time::timeout(READ_TIMEOUT, self.0.write_all(response.as_bytes())).await;
    }
}

impl LoopbackOAuthListener {
    pub fn bind(callback_path: impl Into<String>, fixed_port: u16) -> Result<Self, String> {
        let socket =
            TcpSocket::new_v4().map_err(|e| format!("Could not open OAuth socket: {e}"))?;
        #[cfg(windows)]
        exclusive_bind(&socket).map_err(|e| format!("Could not secure OAuth socket: {e}"))?;
        socket
            .bind(SocketAddr::from((Ipv4Addr::LOCALHOST, fixed_port)))
            .map_err(|e| {
                format!(
                    "Could not bind local OAuth callback port {}: {e}",
                    fixed_port
                )
            })?;
        let listener = socket
            .listen(8)
            .map_err(|e| format!("Could not listen for OAuth callback: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Could not inspect OAuth callback port: {e}"))?
            .port();
        let mut random = [0u8; 24];
        rand::rngs::OsRng
            .try_fill_bytes(&mut random)
            .map_err(|_| "Could not generate OAuth state.".to_owned())?;
        let state = URL_SAFE_NO_PAD.encode(random);
        Ok(Self {
            listener,
            port,
            state,
            callback_path: callback_path.into(),
        })
    }

    pub fn redirect_uri(&self) -> String {
        format!("http://127.0.0.1:{}{}", self.port, self.callback_path)
    }

    pub fn build_authorize_url(
        &self,
        config: &ProviderOAuthConfig,
        pkce: &PkcePair,
    ) -> Result<String, String> {
        let mut url = reqwest::Url::parse(config.authorize_endpoint())
            .map_err(|e| format!("Invalid OAuth authorize URL: {e}"))?;
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("response_type", "code");
            pairs.append_pair("client_id", &config.client_id);
            pairs.append_pair("redirect_uri", &self.redirect_uri());
            pairs.append_pair("scope", &config.scopes);
            pairs.append_pair("state", &self.state);
            pairs.append_pair("code_challenge", pkce.challenge());
            pairs.append_pair("code_challenge_method", "S256");
            if let Some(resource) = config.resource.as_deref() {
                pairs.append_pair("resource", resource);
            }
        }
        Ok(url.into())
    }

    pub async fn wait_for_callback(self) -> Result<CallbackOutcome, String> {
        self.wait_for_callback_until(std::future::pending()).await
    }

    pub async fn wait_for_callback_until(
        self,
        cancel: impl std::future::Future<Output = ()>,
    ) -> Result<CallbackOutcome, String> {
        tokio::pin!(cancel);
        tokio::select! {
            _ = &mut cancel => Err("Tinfoil sign-in was cancelled.".to_owned()),
            res = tokio::time::timeout(OAUTH_ATTEMPT_TIMEOUT, self.receive_loop()) => {
                res.map_err(|_| "Browser sign-in timed out. Start again in Maple Work.".to_owned())?
            }
        }
    }

    async fn receive_loop(&self) -> Result<CallbackOutcome, String> {
        loop {
            let (mut stream, peer) = self
                .listener
                .accept()
                .await
                .map_err(|e| format!("OAuth callback accept failed: {e}"))?;
            if peer.ip() != Ipv4Addr::LOCALHOST {
                continue;
            }
            let parsed = tokio::time::timeout(READ_TIMEOUT, self.read_callback(&mut stream))
                .await
                .ok()
                .flatten();
            match parsed {
                Some(Ok(code)) => {
                    return Ok(CallbackOutcome::Code {
                        code,
                        responder: CallbackResponder(stream),
                    });
                }
                Some(Err(err)) => {
                    return Ok(CallbackOutcome::Error {
                        error: err,
                        responder: CallbackResponder(stream),
                    });
                }
                None => {
                    let _ = tokio::time::timeout(
                        READ_TIMEOUT,
                        stream.write_all(
                            b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\nCache-Control: no-store\r\nContent-Length: 0\r\n\r\n",
                        ),
                    )
                    .await;
                }
            }
        }
    }

    async fn read_callback(&self, stream: &mut TcpStream) -> Option<Result<String, String>> {
        let mut bytes = Vec::with_capacity(1024);
        let mut chunk = [0u8; 1024];
        loop {
            let read = stream.read(&mut chunk).await.ok()?;
            if read == 0 || bytes.len() + read > MAX_REQUEST_BYTES {
                return None;
            }
            bytes.extend_from_slice(&chunk[..read]);
            if bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                return parse_callback_request(&bytes, self.port, &self.callback_path, &self.state);
            }
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn parse_callback_request(
    bytes: &[u8],
    port: u16,
    expected_path: &str,
    expected_state: &str,
) -> Option<Result<String, String>> {
    if bytes.len() > MAX_REQUEST_BYTES {
        return None;
    }
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut request = httparse::Request::new(&mut headers);
    let consumed = match request.parse(bytes).ok()? {
        httparse::Status::Complete(consumed) => consumed,
        httparse::Status::Partial => return None,
    };
    if consumed != bytes.len() || request.method != Some("GET") || request.version != Some(1) {
        return None;
    }
    let host = format!("127.0.0.1:{port}");
    let mut hosts = request
        .headers
        .iter()
        .filter(|h| h.name.eq_ignore_ascii_case("host"));
    if hosts.next()?.value != host.as_bytes() || hosts.next().is_some() {
        return None;
    }
    if request.headers.iter().any(|h| {
        h.name.eq_ignore_ascii_case("transfer-encoding")
            || (h.name.eq_ignore_ascii_case("content-length") && h.value != b"0")
    }) {
        return None;
    }
    let target = request.path?;
    let (path, _) = target.split_once('?')?;
    if path != expected_path || target.contains('#') {
        return None;
    }
    let parsed_url = reqwest::Url::parse(&format!("http://{host}{target}")).ok()?;
    let mut state: Option<String> = None;
    let mut code: Option<String> = None;
    let mut error: Option<String> = None;
    let mut error_description: Option<String> = None;
    for (k, v) in parsed_url.query_pairs() {
        match k.as_ref() {
            "state" => state = Some(v.into_owned()),
            "code" => code = Some(v.into_owned()),
            "error" => error = Some(v.into_owned()),
            "error_description" => error_description = Some(v.into_owned()),
            _ => {}
        }
    }
    let received_state = state?;
    if !constant_time_eq(received_state.as_bytes(), expected_state.as_bytes()) {
        return None;
    }
    if let Some(err) = error {
        let detail = error_description
            .filter(|d| !d.trim().is_empty())
            .map(|d| format!("{err}: {d}"))
            .unwrap_or(err);
        return Some(Err(detail));
    }
    let code = code.filter(|c| !c.trim().is_empty())?;
    Some(Ok(code))
}

#[cfg(windows)]
fn exclusive_bind(socket: &TcpSocket) -> std::io::Result<()> {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::{
        SO_EXCLUSIVEADDRUSE, SOCKET_ERROR, SOL_SOCKET, setsockopt,
    };
    let on: i32 = 1;
    let rc = unsafe {
        setsockopt(
            socket.as_raw_socket() as usize,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&raw const on).cast(),
            std::mem::size_of::<i32>() as i32,
        )
    };
    if rc == SOCKET_ERROR {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

pub fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Exchange an OAuth authorization code + PKCE verifier at `/oauth/token`.
pub async fn exchange_authorization_code(
    http: &reqwest::Client,
    config: &ProviderOAuthConfig,
    code: &str,
    redirect_uri: &str,
    verifier: &str,
) -> Result<OAuthTokenResponse, String> {
    let mut form = vec![
        ("grant_type", "authorization_code"),
        ("client_id", config.client_id.as_str()),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("code_verifier", verifier),
    ];
    if let Some(resource) = config.resource.as_deref() {
        form.push(("resource", resource));
    }
    let response = http
        .post(config.token_endpoint())
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Could not reach Tinfoil OAuth token endpoint: {e}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| format!("Could not read Tinfoil OAuth token response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "Tinfoil sign-in token exchange failed (HTTP {}): {}",
            status.as_u16(),
            summarize_oauth_error(&body)
        ));
    }
    let parsed = serde_json::from_str::<OAuthTokenResponse>(&body)
        .map_err(|e| format!("Invalid Tinfoil OAuth token response: {e}"))?;
    if parsed.access_token.trim().is_empty() {
        return Err("Tinfoil OAuth token response did not include an access token.".to_owned());
    }
    if config.scopes == TINFOIL_OAUTH_SCOPES
        && parsed.scope.as_deref().map(str::trim) != Some(TINFOIL_OAUTH_SCOPES)
    {
        return Err(format!(
            "Tinfoil returned unexpected OAuth scope (expected '{}').",
            TINFOIL_OAUTH_SCOPES
        ));
    }
    Ok(parsed)
}

/// Refresh an OAuth access token using a stored refresh token (used for legacy
/// Clerk OAuth credentials).
pub async fn refresh_oauth_token(
    http: &reqwest::Client,
    config: &ProviderOAuthConfig,
    refresh_token: &str,
) -> Result<OAuthTokenResponse, String> {
    let mut form = vec![
        ("grant_type", "refresh_token"),
        ("client_id", config.client_id.as_str()),
        ("refresh_token", refresh_token),
    ];
    if let Some(resource) = config.resource.as_deref() {
        form.push(("resource", resource));
    }
    let response = http
        .post(config.token_endpoint())
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Could not refresh Tinfoil session: {e}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| format!("Could not read Tinfoil refresh response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "Tinfoil session refresh failed (HTTP {}): {}",
            status.as_u16(),
            summarize_oauth_error(&body)
        ));
    }
    serde_json::from_str::<OAuthTokenResponse>(&body)
        .map_err(|e| format!("Invalid Tinfoil refresh response: {e}"))
}

/// Fetch non-secret account and organization context from `GET /api/auth/context`.
pub async fn fetch_auth_context(
    http: &reqwest::Client,
    config: &ProviderOAuthConfig,
    access_token: &str,
) -> Result<TinfoilAuthContext, String> {
    let response = http
        .get(config.auth_context_endpoint())
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("Could not fetch Tinfoil account context: {e}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| format!("Could not read Tinfoil account context response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "Tinfoil account lookup failed (HTTP {}).",
            status.as_u16()
        ));
    }
    serde_json::from_str::<TinfoilAuthContext>(&body)
        .map_err(|e| format!("Invalid Tinfoil account context response: {e}"))
}

/// Best-effort RFC 7009 token revocation on disconnect.
pub async fn revoke_oauth_token(
    http: &reqwest::Client,
    config: &ProviderOAuthConfig,
    token: &str,
) -> Result<(), String> {
    let form = [("client_id", config.client_id.as_str()), ("token", token)];
    let response = http
        .post(config.revoke_endpoint())
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("Could not revoke Tinfoil token: {e}"))?;
    if !response.status().is_success() {
        return Err(format!(
            "Tinfoil token revocation returned HTTP {}.",
            response.status().as_u16()
        ));
    }
    Ok(())
}

fn summarize_oauth_error(body: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
        let err = val.get("error").and_then(|v| v.as_str()).unwrap_or("");
        let desc = val
            .get("error_description")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !desc.is_empty() && !err.is_empty() {
            return format!("{err}: {desc}");
        }
        if !desc.is_empty() {
            return desc.to_owned();
        }
        if !err.is_empty() {
            return err.to_owned();
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "empty response".to_owned()
    } else {
        trimmed.chars().take(180).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use axum::{Form, Json, Router};
    use std::collections::HashMap;

    #[test]
    fn pkce_challenge_matches_sha256_base64url() {
        let pair = PkcePair::generate().unwrap();
        assert!(pair.verifier().len() >= 43);
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(pair.verifier().as_bytes()));
        assert_eq!(pair.challenge(), expected);
    }

    #[test]
    fn callback_parser_rejects_wrong_state_and_accepts_valid_code() {
        let good = b"GET /oauth/callback?code=abc123&state=expected-state HTTP/1.1\r\nHost: 127.0.0.1:41234\r\n\r\n";
        let res = parse_callback_request(good, 41234, "/oauth/callback", "expected-state");
        assert_eq!(res, Some(Ok("abc123".to_owned())));

        let wrong_state = b"GET /oauth/callback?code=abc123&state=other HTTP/1.1\r\nHost: 127.0.0.1:41234\r\n\r\n";
        assert_eq!(
            parse_callback_request(wrong_state, 41234, "/oauth/callback", "expected-state"),
            None
        );

        let wrong_host = b"GET /oauth/callback?code=abc123&state=expected-state HTTP/1.1\r\nHost: evil.example:41234\r\n\r\n";
        assert_eq!(
            parse_callback_request(wrong_host, 41234, "/oauth/callback", "expected-state"),
            None
        );

        let err_cb = b"GET /oauth/callback?error=access_denied&error_description=Cancelled&state=expected-state HTTP/1.1\r\nHost: 127.0.0.1:41234\r\n\r\n";
        assert_eq!(
            parse_callback_request(err_cb, 41234, "/oauth/callback", "expected-state"),
            Some(Err("access_denied: Cancelled".to_owned()))
        );
    }

    #[test]
    fn default_tinfoil_oauth_config_targets_bunkers_manage() {
        let cfg = ProviderOAuthConfig::tinfoil(DEFAULT_TINFOIL_OAUTH_CLIENT_ID);
        assert_eq!(
            cfg.authorize_endpoint(),
            "https://dash.tinfoil.sh/oauth/authorize"
        );
        assert_eq!(cfg.token_endpoint(), "https://api.tinfoil.sh/oauth/token");
        assert_eq!(cfg.revoke_endpoint(), "https://api.tinfoil.sh/oauth/revoke");
        assert_eq!(
            cfg.auth_context_endpoint(),
            "https://api.tinfoil.sh/api/auth/context"
        );
        assert_eq!(cfg.scopes, "bunkers:manage");
        assert_eq!(cfg.resource, None);
        assert_eq!(cfg.callback_path, "/oauth/callback");
        assert_eq!(
            configured_tinfoil_oauth_client_id_for_profile(false),
            DEFAULT_TINFOIL_OAUTH_CLIENT_ID
        );
    }

    #[test]
    fn auth_context_display_label_handles_personal_and_org() {
        let personal = TinfoilAuthContext {
            user_id: Some("user_1".into()),
            email: Some("alice@maple.ai".into()),
            context_type: Some("personal".into()),
            organization: None,
        };
        assert_eq!(personal.display_label().as_deref(), Some("alice@maple.ai"));

        let org = TinfoilAuthContext {
            user_id: Some("user_1".into()),
            email: Some("alice@maple.ai".into()),
            context_type: Some("organization".into()),
            organization: Some(TinfoilAuthOrganization {
                id: "org_1".into(),
                name: "Maple".into(),
            }),
        };
        assert_eq!(
            org.display_label().as_deref(),
            Some("alice@maple.ai (Maple)")
        );

        let org_only = TinfoilAuthContext {
            user_id: Some("user_1".into()),
            email: None,
            context_type: Some("organization".into()),
            organization: Some(TinfoilAuthOrganization {
                id: "org_1".into(),
                name: "Maple".into(),
            }),
        };
        assert_eq!(org_only.display_label().as_deref(), Some("Maple"));
    }

    #[tokio::test]
    async fn loopback_listener_bunkers_exchange_context_and_revoke_round_trip() {
        let listener = LoopbackOAuthListener::bind("/oauth/callback", 0).unwrap();
        let pkce = PkcePair::generate().unwrap();
        let expected_verifier = pkce.verifier().to_owned();
        let redirect_uri = listener.redirect_uri();
        let revoked_tokens =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
        let revoked_capture = revoked_tokens.clone();

        let mock_app = Router::new()
            .route(
                "/oauth/token",
                post(move |Form(form): Form<HashMap<String, String>>| {
                    let expected = expected_verifier.clone();
                    async move {
                        assert_eq!(
                            form.get("grant_type").map(String::as_str),
                            Some("authorization_code")
                        );
                        assert_eq!(
                            form.get("client_id").map(String::as_str),
                            Some("oauthc_test")
                        );
                        assert_eq!(form.get("code").map(String::as_str), Some("test-code-42"));
                        assert_eq!(
                            form.get("code_verifier").map(String::as_str),
                            Some(expected.as_str())
                        );
                        assert!(!form.contains_key("resource"));
                        Json(serde_json::json!({
                            "access_token": "bkr_test_token_1",
                            "token_type": "Bearer",
                            "scope": "bunkers:manage"
                        }))
                    }
                }),
            )
            .route(
                "/api/auth/context",
                get(|| async {
                    Json(serde_json::json!({
                        "user_id": "user_123",
                        "email": "alice@maple.ai",
                        "context_type": "organization",
                        "organization": { "id": "org_1", "name": "Maple" }
                    }))
                }),
            )
            .route(
                "/oauth/revoke",
                post(move |Form(form): Form<HashMap<String, String>>| {
                    let revoked_capture = revoked_capture.clone();
                    async move {
                        revoked_capture.lock().unwrap().push((
                            form.get("client_id").cloned().unwrap_or_default(),
                            form.get("token").cloned().unwrap_or_default(),
                        ));
                        axum::http::StatusCode::OK
                    }
                }),
            );
        let idp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let idp_addr = idp_listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(idp_listener, mock_app).await.unwrap();
        });

        let config = ProviderOAuthConfig {
            authorize_url: format!("http://{idp_addr}/oauth/authorize"),
            token_url: format!("http://{idp_addr}/oauth/token"),
            revoke_url: format!("http://{idp_addr}/oauth/revoke"),
            auth_context_url: format!("http://{idp_addr}/api/auth/context"),
            client_id: "oauthc_test".to_owned(),
            scopes: TINFOIL_OAUTH_SCOPES.to_owned(),
            resource: None,
            callback_path: "/oauth/callback".to_owned(),
            fixed_port: 0,
        };
        let auth_url = listener.build_authorize_url(&config, &pkce).unwrap();
        let parsed = reqwest::Url::parse(&auth_url).unwrap();
        let state = parsed
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        assert_eq!(
            parsed
                .query_pairs()
                .find(|(k, _)| k == "scope")
                .map(|(_, v)| v.into_owned())
                .as_deref(),
            Some("bunkers:manage")
        );
        assert!(parsed.query_pairs().all(|(k, _)| k != "resource"));

        let callback_task = tokio::spawn(listener.wait_for_callback());
        let http = reqwest::Client::new();
        // Stray wrong-state request should be ignored with 400.
        let bad = http
            .get(format!("{redirect_uri}?code=wrong&state=bad"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad.status(), reqwest::StatusCode::BAD_REQUEST);

        let good_client = http.clone();
        let cb_url = format!("{redirect_uri}?code=test-code-42&state={state}");
        let browser_req =
            tokio::spawn(async move { good_client.get(cb_url).send().await.unwrap() });

        let outcome = callback_task.await.unwrap().unwrap();
        let (code, responder) = match outcome {
            CallbackOutcome::Code { code, responder } => (code, responder),
            CallbackOutcome::Error { error, .. } => panic!("unexpected error: {error}"),
        };
        assert_eq!(code, "test-code-42");
        responder
            .finish_ok("Connected", "You can return to Maple Work.")
            .await;
        let browser_resp = browser_req.await.unwrap();
        assert_eq!(browser_resp.status(), reqwest::StatusCode::OK);

        let tokens =
            exchange_authorization_code(&http, &config, &code, &redirect_uri, pkce.verifier())
                .await
                .unwrap();
        assert_eq!(tokens.access_token, "bkr_test_token_1");
        assert_eq!(tokens.scope.as_deref(), Some("bunkers:manage"));
        assert!(format!("{tokens:?}").contains("[REDACTED]"));
        assert!(!format!("{tokens:?}").contains("bkr_test_token_1"));

        let ctx = fetch_auth_context(&http, &config, &tokens.access_token)
            .await
            .unwrap();
        assert_eq!(ctx.email.as_deref(), Some("alice@maple.ai"));
        assert_eq!(
            ctx.display_label().as_deref(),
            Some("alice@maple.ai (Maple)")
        );

        revoke_oauth_token(&http, &config, &tokens.access_token)
            .await
            .unwrap();
        assert_eq!(
            *revoked_tokens.lock().unwrap(),
            vec![("oauthc_test".to_owned(), "bkr_test_token_1".to_owned())]
        );
    }

    #[tokio::test]
    async fn exchange_rejects_unexpected_scope_for_bunkers() {
        let mock_app = Router::new().route(
            "/oauth/token",
            post(|| async {
                Json(serde_json::json!({
                    "access_token": "tk_wrong_inference_key",
                    "token_type": "Bearer"
                }))
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, mock_app).await.unwrap();
        });

        let config = ProviderOAuthConfig {
            authorize_url: format!("http://{addr}/oauth/authorize"),
            token_url: format!("http://{addr}/oauth/token"),
            revoke_url: format!("http://{addr}/oauth/revoke"),
            auth_context_url: format!("http://{addr}/api/auth/context"),
            client_id: "oauthc_test".to_owned(),
            scopes: TINFOIL_OAUTH_SCOPES.to_owned(),
            resource: None,
            callback_path: "/oauth/callback".to_owned(),
            fixed_port: 0,
        };
        let http = reqwest::Client::new();
        let err = exchange_authorization_code(
            &http,
            &config,
            "code123",
            "http://127.0.0.1:41234/oauth/callback",
            "verifier123",
        )
        .await
        .unwrap_err();
        assert!(err.contains("bunkers:manage"), "unexpected err: {err}");
    }

    #[tokio::test]
    async fn loopback_listener_cancellation_aborts_immediately() {
        let listener = LoopbackOAuthListener::bind("/oauth/callback", 0).unwrap();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(listener.wait_for_callback_until(async move {
            let _ = rx.await;
        }));
        let _ = tx.send(());
        let err = tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("cancellation should resolve immediately")
            .unwrap()
            .err()
            .expect("cancelled listener should return Err");
        assert!(err.contains("cancelled"), "unexpected error: {err}");
    }
}
