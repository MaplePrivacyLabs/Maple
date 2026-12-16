//! Reusable hardened provider OAuth PKCE (`S256`) helper for cloud sandbox
//! providers (starting with Tinfoil Clerk OAuth at `https://clerk.tinfoil.sh`).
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

pub const TINFOIL_CLERK_ISSUER: &str = "https://clerk.tinfoil.sh";
pub const TINFOIL_API_ORIGIN: &str = "https://api.tinfoil.sh";
pub const TINFOIL_OAUTH_SCOPES: &str = "offline_access user:org:read tinfoil:api email";
pub const TINFOIL_OAUTH_CALLBACK_PATH: &str = "/oauth/callback";
pub const TINFOIL_OAUTH_CLIENT_ID_ENV: &str = "MAPLE_TINFOIL_OAUTH_CLIENT_ID";
pub const TINFOIL_OAUTH_REDIRECT_PORT_ENV: &str = "MAPLE_TINFOIL_OAUTH_REDIRECT_PORT";

const READ_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_REQUEST_BYTES: usize = 8192;
pub const OAUTH_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// Returns the configured Tinfoil Clerk OAuth client ID if Maple Work has a
/// registered client configured via `MAPLE_TINFOIL_OAUTH_CLIENT_ID`.
///
/// We intentionally do NOT reuse `tinfoil-cli`'s client ID (which hardcodes
/// fixed port `49152` and shows "Tinfoil CLI" consent branding). Once Tinfoil
/// registers Maple Work's dedicated public client, setting this value lights up
/// 1-click "Sign in with Tinfoil" automatically.
pub fn configured_tinfoil_oauth_client_id() -> Option<String> {
    std::env::var(TINFOIL_OAUTH_CLIENT_ID_ENV)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// Optional fixed loopback callback port when required by an IdP registration
/// (defaults to `0` — dynamic ephemeral loopback port per RFC 8252).
pub fn configured_tinfoil_oauth_redirect_port() -> u16 {
    std::env::var(TINFOIL_OAUTH_REDIRECT_PORT_ENV)
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(0)
}

/// Static OAuth provider endpoints and client registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderOAuthConfig {
    pub issuer: String,
    pub client_id: String,
    pub scopes: String,
    pub resource: Option<String>,
    pub callback_path: String,
    pub fixed_port: u16,
}

impl ProviderOAuthConfig {
    pub fn tinfoil(client_id: impl Into<String>) -> Self {
        Self {
            issuer: TINFOIL_CLERK_ISSUER.to_owned(),
            client_id: client_id.into(),
            scopes: TINFOIL_OAUTH_SCOPES.to_owned(),
            resource: Some(TINFOIL_API_ORIGIN.to_owned()),
            callback_path: TINFOIL_OAUTH_CALLBACK_PATH.to_owned(),
            fixed_port: configured_tinfoil_oauth_redirect_port(),
        }
    }

    pub fn authorize_endpoint(&self) -> String {
        format!("{}/oauth/authorize", self.issuer.trim_end_matches('/'))
    }

    pub fn token_endpoint(&self) -> String {
        format!("{}/oauth/token", self.issuer.trim_end_matches('/'))
    }

    pub fn userinfo_endpoint(&self) -> String {
        format!("{}/oauth/userinfo", self.issuer.trim_end_matches('/'))
    }

    pub fn revoke_endpoint(&self) -> String {
        format!("{}/oauth/token/revoke", self.issuer.trim_end_matches('/'))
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

/// Non-secret user identity returned by `/oauth/userinfo`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthUserInfo {
    #[serde(default)]
    pub sub: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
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
        let mut url = reqwest::Url::parse(&config.authorize_endpoint())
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
        tokio::time::timeout(OAUTH_ATTEMPT_TIMEOUT, self.receive_loop())
            .await
            .map_err(|_| "Browser sign-in timed out. Start again in Maple Work.".to_owned())?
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
    serde_json::from_str::<OAuthTokenResponse>(&body)
        .map_err(|e| format!("Invalid Tinfoil OAuth token response: {e}"))
}

/// Refresh an OAuth access token using a stored refresh token.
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

/// Fetch non-secret user identity from `/oauth/userinfo`.
pub async fn fetch_userinfo(
    http: &reqwest::Client,
    config: &ProviderOAuthConfig,
    access_token: &str,
) -> Result<OAuthUserInfo, String> {
    let response = http
        .get(config.userinfo_endpoint())
        .bearer_auth(access_token)
        .send()
        .await
        .map_err(|e| format!("Could not fetch Tinfoil profile: {e}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| format!("Could not read Tinfoil profile response: {e}"))?;
    if !status.is_success() {
        return Err(format!(
            "Tinfoil profile lookup failed (HTTP {}).",
            status.as_u16()
        ));
    }
    serde_json::from_str::<OAuthUserInfo>(&body)
        .map_err(|e| format!("Invalid Tinfoil profile response: {e}"))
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

    #[tokio::test]
    async fn loopback_listener_and_token_exchange_round_trip() {
        let listener = LoopbackOAuthListener::bind("/oauth/callback", 0).unwrap();
        let pkce = PkcePair::generate().unwrap();
        let expected_verifier = pkce.verifier().to_owned();
        let redirect_uri = listener.redirect_uri();

        let mock_app = Router::new()
            .route(
                "/oauth/token",
                post(move |Form(form): Form<HashMap<String, String>>| {
                    let expected = expected_verifier.clone();
                    async move {
                        if form.get("grant_type").map(String::as_str) == Some("authorization_code")
                        {
                            assert_eq!(form.get("code").map(String::as_str), Some("test-code-42"));
                            assert_eq!(
                                form.get("code_verifier").map(String::as_str),
                                Some(expected.as_str())
                            );
                            Json(serde_json::json!({
                                "access_token": "tok_access_1",
                                "refresh_token": "tok_refresh_1",
                                "expires_in": 3600,
                                "token_type": "Bearer"
                            }))
                        } else {
                            assert_eq!(
                                form.get("refresh_token").map(String::as_str),
                                Some("tok_refresh_1")
                            );
                            Json(serde_json::json!({
                                "access_token": "tok_access_2",
                                "refresh_token": "tok_refresh_2",
                                "expires_in": 3600,
                                "token_type": "Bearer"
                            }))
                        }
                    }
                }),
            )
            .route(
                "/oauth/userinfo",
                get(|| async {
                    Json(serde_json::json!({
                        "sub": "user_123",
                        "email": "alice@maple.ai"
                    }))
                }),
            );
        let idp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let idp_addr = idp_listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(idp_listener, mock_app).await.unwrap();
        });

        let config = ProviderOAuthConfig {
            issuer: format!("http://{idp_addr}"),
            client_id: "maple-work-test".to_owned(),
            scopes: TINFOIL_OAUTH_SCOPES.to_owned(),
            resource: Some(TINFOIL_API_ORIGIN.to_owned()),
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
        assert_eq!(tokens.access_token, "tok_access_1");
        assert!(format!("{tokens:?}").contains("[REDACTED]"));
        assert!(!format!("{tokens:?}").contains("tok_access_1"));

        let info = fetch_userinfo(&http, &config, &tokens.access_token)
            .await
            .unwrap();
        assert_eq!(info.email.as_deref(), Some("alice@maple.ai"));

        let rotated = refresh_oauth_token(&http, &config, tokens.refresh_token.as_deref().unwrap())
            .await
            .unwrap();
        assert_eq!(rotated.access_token, "tok_access_2");
        assert_eq!(rotated.refresh_token.as_deref(), Some("tok_refresh_2"));
    }
}
