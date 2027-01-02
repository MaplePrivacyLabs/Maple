use crate::{
    error::{Error, Result},
    managed_host::{
        build_managed_host_logout_pop_message, build_managed_host_redeem_pop_message,
        build_managed_host_refresh_pop_message, validate_ed25519_point_strict,
        ManagedHostAuthResponse, ManagedHostGrantRequest, ManagedHostGrantResponse,
        ManagedHostHandoffGrant, ManagedHostListResponse, ManagedHostLogoutRequest,
        ManagedHostLogoutResponse, ManagedHostPoPSigner, ManagedHostRedeemRequest,
        ManagedHostRefreshRequest, ManagedHostRefreshResponse, RevokeManagedHostResponse,
        RevokeOtherSessionsRequest, RevokeOtherSessionsResponse, RevokeSessionResponse,
        SessionListResponse,
    },
    pcr::{Pcr0Environment, Pcr0TrustPolicy},
    release_verification::RELEASE_VERIFICATION_HEADER,
    session::{
        access_token_claims, CredentialFence, CredentialSnapshot, CredentialVersion,
        SessionManager, TokensUpdatedCallback, UserTokenCondition,
    },
    system_one::{SystemOneRequest, SystemOneResponse},
    transport_v2::{
        client::{ResponseEventStream, TransportV2Client, TransportV2Session},
        envelope::{CacheNamespaceRoot, Credential, CredentialKind, LogicalHeader, LogicalRequest},
        framing::ResponseEvent,
        TransportV2Error, ROUTING_KEY_HEADER,
    },
    types::*,
};
use base64::{
    engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD},
    Engine,
};
use bytes::{Bytes, BytesMut};
use futures_core::Stream;
use futures_util::{stream, StreamExt};
use http::{header, HeaderMap as HttpHeaderMap, Request as HttpRequest, Response as HttpResponse};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    fmt,
    pin::Pin,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc, Mutex as StdMutex, RwLock,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// A decrypted response body returned by [`OpenSecretClient::send_inference_request`].
///
/// Ordinary responses contain one or more raw chunks. Server-sent event
/// responses remain incremental and are forwarded without interpreting their
/// payloads as JSON.
pub type OpenSecretResponseBody = Pin<Box<dyn Stream<Item = Result<Bytes>> + Send + 'static>>;

/// A caller-owned request to an allowed OpenSecret inference endpoint.
pub type InferenceRequest = HttpRequest<Bytes>;

/// A decrypted HTTP response from an OpenSecret inference endpoint.
pub type InferenceResponse = HttpResponse<OpenSecretResponseBody>;

/// A cloneable, request-local ceiling on inference HTTP sends.
///
/// Attestation, token refresh, and other control-plane requests do not consume
/// this budget. A permit is reserved only immediately before an inference HTTP
/// request is sent.
#[derive(Clone, Debug)]
pub struct InferenceSendBudget {
    remaining: Arc<AtomicUsize>,
}

impl InferenceSendBudget {
    /// Creates a budget that permits at most `max_sends` inference HTTP sends.
    pub fn new(max_sends: usize) -> Result<Self> {
        if max_sends == 0 {
            return Err(Error::Configuration(
                "Inference send budget must allow at least one send".to_string(),
            ));
        }
        Ok(Self {
            remaining: Arc::new(AtomicUsize::new(max_sends)),
        })
    }

    /// Returns the number of inference HTTP sends still available.
    pub fn remaining(&self) -> usize {
        self.remaining.load(Ordering::Acquire)
    }

    /// Reserves one inference HTTP send, returning false when exhausted.
    pub fn try_reserve_send(&self) -> bool {
        let mut remaining = self.remaining.load(Ordering::Acquire);
        loop {
            let Some(next) = remaining.checked_sub(1) else {
                return false;
            };
            match self.remaining.compare_exchange_weak(
                remaining,
                next,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => remaining = actual,
            }
        }
    }
}

struct LogicalRequestOptions<'a> {
    include_cache_namespace: bool,
    inference_send_budget: Option<&'a InferenceSendBudget>,
}

type TransportSessionSlot = Arc<RwLock<Option<Arc<TransportV2Session>>>>;
type SessionRetirement = (TransportSessionSlot, Arc<TransportV2Session>);

const MAX_NATIVE_OAUTH_HANDOFF_GRANT_BYTES: usize = 4 * 1024;

/// One exact Transport V2 request reserved for native OAuth redemption.
///
/// This handle is intentionally opaque and non-Clone. Its advertised IDs are
/// public routing values; session keys and the prepared request capability
/// never leave the SDK.
pub struct PreparedNativeOAuthHandoff {
    session: Arc<TransportV2Session>,
    prepared_request: crate::transport_v2::client::PreparedRequestId,
    session_id: String,
    request_id: String,
    credential_generation: u64,
}

impl PreparedNativeOAuthHandoff {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    /// Compares the unverified routing hints carried by a handoff grant with
    /// this prepared request.
    ///
    /// This is only a local denial-of-service filter. The enclave remains the
    /// authority for the grant signature, expiry, principal, and target
    /// binding before it authenticates the session.
    pub fn matches_untrusted_grant_target(&self, grant: &NativeOAuthHandoffGrant) -> bool {
        grant.untrusted_target().is_some_and(|target| {
            target.session_id == self.session_id && target.request_id == self.request_id
        })
    }
}

impl fmt::Debug for PreparedNativeOAuthHandoff {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedNativeOAuthHandoff")
            .field("session_id", &self.session_id)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

/// A short-lived signed grant minted by the authenticated hosted browser.
pub struct NativeOAuthHandoffGrant(Zeroizing<String>);

#[derive(Deserialize)]
struct UntrustedNativeOAuthHandoffTarget {
    #[serde(rename = "sid")]
    session_id: String,
    #[serde(rename = "rid")]
    request_id: String,
}

impl NativeOAuthHandoffGrant {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.is_empty() || value.len() > MAX_NATIVE_OAUTH_HANDOFF_GRANT_BYTES {
            return Err(Error::Authentication(
                "Native OAuth handoff grant is invalid".to_string(),
            ));
        }
        let segments = value.split('.').collect::<Vec<_>>();
        if segments.len() != 3
            || segments.iter().any(|segment| {
                segment.is_empty()
                    || URL_SAFE_NO_PAD
                        .decode(segment)
                        .ok()
                        .is_none_or(|decoded| URL_SAFE_NO_PAD.encode(decoded) != *segment)
            })
        {
            return Err(Error::Authentication(
                "Native OAuth handoff grant is invalid".to_string(),
            ));
        }
        Ok(Self(Zeroizing::new(value)))
    }

    fn as_str(&self) -> &str {
        self.0.as_str()
    }

    fn untrusted_target(&self) -> Option<UntrustedNativeOAuthHandoffTarget> {
        let payload = self.0.split('.').nth(1)?;
        let decoded = Zeroizing::new(URL_SAFE_NO_PAD.decode(payload).ok()?);
        let target: UntrustedNativeOAuthHandoffTarget =
            serde_json::from_slice(decoded.as_slice()).ok()?;
        if !is_canonical_transport_id(&target.session_id)
            || !is_canonical_transport_id(&target.request_id)
        {
            return None;
        }
        Some(target)
    }
}

fn is_canonical_transport_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

impl fmt::Debug for NativeOAuthHandoffGrant {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("NativeOAuthHandoffGrant([REDACTED])")
    }
}

#[derive(Serialize)]
struct NativeOAuthHandoffRedeemRequest<'a> {
    grant: &'a str,
}

/// One exact Transport V2 request reserved for managed-host handoff redemption.
///
/// This handle is intentionally opaque and non-Clone. Its advertised IDs are
/// public routing values sent to the user's controller so the enclave can bind
/// its signed handoff grant to this exact request; session keys and the
/// prepared request capability never leave the SDK.
pub struct PreparedManagedHostHandoff {
    session: Arc<TransportV2Session>,
    prepared_request: crate::transport_v2::client::PreparedRequestId,
    session_id: String,
    request_id: String,
    credential_generation: u64,
}

impl PreparedManagedHostHandoff {
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }
}

impl fmt::Debug for PreparedManagedHostHandoff {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedManagedHostHandoff")
            .field("session_id", &self.session_id)
            .field("request_id", &self.request_id)
            .finish_non_exhaustive()
    }
}

/// Caller-persistable provider-cache namespace root for Transport V2.
///
/// Applications that need cache hits across restarts should generate this
/// once, persist it as a secret, and restore it when constructing the client.
#[derive(Clone, Eq, PartialEq, Zeroize, ZeroizeOnDrop)]
pub struct TransportV2CacheNamespaceRoot([u8; 32]);

impl TransportV2CacheNamespaceRoot {
    pub fn generate() -> Result<Self> {
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| Error::Encryption("Secure randomness was unavailable".to_string()))?;
        Ok(Self(bytes))
    }

    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub fn from_base64(encoded: &str) -> Result<Self> {
        let decoded = Zeroizing::new(BASE64.decode(encoded)?);
        if decoded.len() != 32 || BASE64.encode(decoded.as_slice()) != encoded {
            return Err(Error::Configuration(
                "Transport V2 cache namespace root must be canonical padded base64 for exactly 32 bytes"
                    .to_string(),
            ));
        }
        let mut bytes = [0_u8; 32];
        bytes.copy_from_slice(decoded.as_slice());
        Ok(Self(bytes))
    }

    pub fn to_base64(&self) -> String {
        BASE64.encode(self.0)
    }

    fn expose_bytes(&self) -> [u8; 32] {
        self.0
    }
}

impl std::fmt::Debug for TransportV2CacheNamespaceRoot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TransportV2CacheNamespaceRoot([REDACTED])")
    }
}

pub struct OpenSecretClient {
    session_manager: SessionManager,
    refresh_lock: Mutex<()>,
    session_gate: Mutex<()>,
    transport_session: TransportSessionSlot,
    passkey_ceremonies: StdMutex<PasskeyCeremonyRegistry>,
    transport_v2: TransportV2Client,
    cache_namespace_root: TransportV2CacheNamespaceRoot,
    client_app: Option<crate::ClientApp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ResolvedAuth {
    token: Option<String>,
    source: CredentialSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CredentialSource {
    Anonymous,
    Login(CredentialVersion),
    CredentialUpdate(CredentialVersion),
    StepUp {
        version: CredentialVersion,
        session_id: Uuid,
    },
    StoredAccessToken {
        generation: u64,
    },
    StoredApiKey {
        generation: u64,
    },
    StoredRefreshToken {
        generation: u64,
    },
    ExplicitApiKey,
}

impl CredentialSource {
    fn transport_failure(self, error: Error) -> Error {
        match self {
            Self::StepUp { .. } => Error::PasskeyRestartRequired,
            _ => error,
        }
    }

    fn version(self) -> Option<CredentialVersion> {
        match self {
            Self::Login(version)
            | Self::CredentialUpdate(version)
            | Self::StepUp { version, .. } => Some(version),
            _ => None,
        }
    }
}

impl Drop for ResolvedAuth {
    fn drop(&mut self) {
        if let Some(token) = &mut self.token {
            token.zeroize();
        }
    }
}

impl ResolvedAuth {
    fn credential_kind(&self) -> Option<CredentialKind> {
        match self.source {
            CredentialSource::Anonymous | CredentialSource::Login(_) => None,
            CredentialSource::StoredAccessToken { .. }
            | CredentialSource::CredentialUpdate(_)
            | CredentialSource::StepUp { .. } => Some(CredentialKind::Bearer),
            CredentialSource::StoredApiKey { .. } | CredentialSource::ExplicitApiKey => {
                Some(CredentialKind::ApiKey)
            }
            CredentialSource::StoredRefreshToken { .. } => Some(CredentialKind::Resumption),
        }
    }

    fn fence(&self) -> Option<CredentialFence<'_>> {
        match self.source {
            CredentialSource::Login(version)
            | CredentialSource::CredentialUpdate(version)
            | CredentialSource::StepUp { version, .. } => Some(CredentialFence::Version(version)),
            CredentialSource::Anonymous | CredentialSource::ExplicitApiKey => None,
            CredentialSource::StoredAccessToken { generation } => {
                Some(CredentialFence::AccessToken {
                    generation,
                    value: self.token.as_deref()?,
                })
            }
            CredentialSource::StoredApiKey { generation } => Some(CredentialFence::ApiKey {
                generation,
                value: self.token.as_deref()?,
            }),
            CredentialSource::StoredRefreshToken { generation } => {
                Some(CredentialFence::RefreshToken {
                    generation,
                    value: self.token.as_deref()?,
                })
            }
        }
    }
}

fn append_query_param(query: &mut Vec<String>, key: &str, value: impl ToString) {
    let encoded = utf8_percent_encode(&value.to_string(), NON_ALPHANUMERIC).to_string();
    query.push(format!("{}={}", key, encoded));
}

fn build_agent_items_endpoint(base: &str, params: Option<&AgentItemsListParams>) -> String {
    let mut endpoint = base.to_string();
    let mut query = Vec::new();

    if let Some(params) = params {
        if let Some(limit) = params.limit {
            append_query_param(&mut query, "limit", limit);
        }
        if let Some(after) = params.after {
            append_query_param(&mut query, "after", after);
        }
        if let Some(order) = &params.order {
            append_query_param(&mut query, "order", order);
        }
        if let Some(include) = &params.include {
            for include_value in include {
                append_query_param(&mut query, "include", include_value);
            }
        }
    }

    if !query.is_empty() {
        endpoint.push('?');
        endpoint.push_str(&query.join("&"));
    }

    endpoint
}

fn build_subagents_endpoint(params: Option<&ListSubagentsParams>) -> String {
    let mut endpoint = "/v1/agent/subagents".to_string();
    let mut query = Vec::new();

    if let Some(params) = params {
        if let Some(limit) = params.limit {
            append_query_param(&mut query, "limit", limit);
        }
        if let Some(after) = params.after {
            append_query_param(&mut query, "after", after);
        }
        if let Some(order) = &params.order {
            append_query_param(&mut query, "order", order);
        }
        if let Some(created_by) = &params.created_by {
            append_query_param(&mut query, "created_by", created_by);
        }
    }

    if !query.is_empty() {
        endpoint.push('?');
        endpoint.push_str(&query.join("&"));
    }

    endpoint
}

fn build_conversations_endpoint(params: Option<&ConversationsListParams>) -> String {
    let mut endpoint = "/v1/conversations".to_string();
    let mut query = Vec::new();

    if let Some(params) = params {
        if let Some(limit) = params.limit {
            append_query_param(&mut query, "limit", limit);
        }
        if let Some(after) = params.after {
            append_query_param(&mut query, "after", after);
        }
        if let Some(order) = &params.order {
            append_query_param(&mut query, "order", order);
        }
        if let Some(project_id) = params.project_id {
            append_query_param(&mut query, "project_id", project_id);
        }
        if let Some(unassigned_project) = params.unassigned_project {
            append_query_param(&mut query, "unassigned_project", unassigned_project);
        }
        if let Some(pinned) = params.pinned {
            append_query_param(&mut query, "pinned", pinned);
        }
    }

    if !query.is_empty() {
        endpoint.push('?');
        endpoint.push_str(&query.join("&"));
    }

    endpoint
}

fn build_conversation_projects_endpoint(params: Option<&ConversationProjectListParams>) -> String {
    let mut endpoint = "/v1/conversation-projects".to_string();
    let mut query = Vec::new();

    if let Some(params) = params {
        if let Some(limit) = params.limit {
            append_query_param(&mut query, "limit", limit);
        }
        if let Some(after) = params.after {
            append_query_param(&mut query, "after", after);
        }
        if let Some(order) = &params.order {
            append_query_param(&mut query, "order", order);
        }
    }

    if !query.is_empty() {
        endpoint.push('?');
        endpoint.push_str(&query.join("&"));
    }

    endpoint
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthHeaderMode {
    None,
    Jwt,
    ApiKeyOrJwt,
}

/// Builds a JSON inference request for the typed helpers.
pub(crate) fn json_inference_request<T: Serialize>(
    endpoint: &str,
    method: http::Method,
    data: Option<&T>,
) -> Result<InferenceRequest> {
    let body = match data {
        Some(data) => Bytes::from(serde_json::to_vec(data)?),
        None => Bytes::new(),
    };
    let mut builder = HttpRequest::builder().method(method).uri(endpoint);
    if !body.is_empty() {
        builder = builder.header(header::CONTENT_TYPE, "application/json");
    }
    builder.body(body).map_err(|error| {
        Error::Configuration(format!("Failed to build inference request: {error}"))
    })
}

/// Decodes a typed helper's response: a non-2xx status becomes [`Error::Api`]
/// with the backend's body, so its message and `error.code` survive.
async fn json_inference_response<U: DeserializeOwned>(response: InferenceResponse) -> Result<U> {
    let status = response.status();
    let body = collect_response_body(response.into_body()).await?;
    if !status.is_success() {
        return Err(Error::Api {
            status: status.as_u16(),
            message: String::from_utf8_lossy(&body).into_owned(),
        });
    }
    Ok(serde_json::from_slice(&body)?)
}

fn is_allowed_inference_endpoint(method: &http::Method, path: &str) -> bool {
    matches!(
        (method.as_str(), path),
        ("GET", "/v1/models")
            | ("GET", "/v1/models/catalog")
            | ("POST", "/v1/chat/completions")
            | ("POST", "/v1/embeddings")
            | ("POST", "/v1/systemone")
            | ("POST", "/v1/audio/speech")
            | ("POST", "/v1/audio/transcriptions")
    )
}

fn is_hop_by_hop_header(name: &http::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn sanitize_inference_request_headers(headers: &HttpHeaderMap) -> HttpHeaderMap {
    let connection_headers = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter_map(|value| http::HeaderName::from_bytes(value.as_bytes()).ok())
        .collect::<Vec<_>>();

    let mut sanitized = HttpHeaderMap::new();
    for (name, value) in headers {
        if !is_hop_by_hop_header(name)
            && !connection_headers.contains(name)
            && *name != header::HOST
            && *name != header::AUTHORIZATION
            && *name != header::COOKIE
            && *name != header::SET_COOKIE
            && name.as_str() != "x-session-id"
            && name.as_str() != ROUTING_KEY_HEADER
            && name.as_str() != RELEASE_VERIFICATION_HEADER
            && name.as_str() != "forwarded"
            && name.as_str() != "via"
            && name.as_str() != "x-forwarded-for"
            && name.as_str() != "x-forwarded-host"
            && name.as_str() != "x-forwarded-proto"
            && *name != header::CONTENT_LENGTH
            && *name != header::CONTENT_ENCODING
            && *name != header::ACCEPT_ENCODING
            && name.as_str() != "content-md5"
            && name.as_str() != "digest"
        {
            sanitized.append(name.clone(), value.clone());
        }
    }
    sanitized
}

fn sanitize_inference_response_headers(headers: &HttpHeaderMap) -> HttpHeaderMap {
    let connection_headers = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .filter_map(|value| http::HeaderName::from_bytes(value.as_bytes()).ok())
        .collect::<Vec<_>>();

    let mut sanitized = HttpHeaderMap::new();
    for (name, value) in headers {
        if !is_hop_by_hop_header(name)
            && !connection_headers.contains(name)
            && *name != header::CONTENT_LENGTH
            && *name != header::CONTENT_ENCODING
            && name.as_str() != "content-md5"
            && name.as_str() != "digest"
            && *name != header::ETAG
        {
            sanitized.append(name.clone(), value.clone());
        }
    }
    sanitized
}

/// A passkey ceremony's Step 1 must leave enough session lifetime for the
/// follow-up authenticator prompt: refresh the Transport V2 session first
/// when less than this much remains.
const PASSKEY_START_MIN_SESSION_REMAINING: Duration = Duration::from_secs(6 * 60);
/// Reserve five minutes for the challenge, two for spending the grant, and margin.
const STEP_UP_MIN_SESSION_REMAINING: Duration = Duration::from_secs(8 * 60);
/// Adding a second passkey chains two prompts on one transport: a 5-minute
/// step-up ceremony, a 2-minute grant, a 5-minute registration, and margin.
/// The step-up start therefore budgets both up front, because the grant it
/// returns is bound to the issuing transport session.
const PASSKEY_STEP_UP_REGISTER_MIN_SESSION_REMAINING: Duration = Duration::from_secs(14 * 60);
/// Bound on remembered ceremonies so abandoned challenges cannot accumulate.
const MAX_TRACKED_PASSKEY_CEREMONIES: usize = 64;

#[derive(Clone, Copy)]
struct PasskeyCeremony {
    session_id: Uuid,
    owner: CredentialSource,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StepUpGrant {
    token_hash: [u8; 32],
    action: PasskeyStepUpAction,
    version: CredentialVersion,
    session_id: Uuid,
    issued_at: Instant,
    lifetime: Duration,
}

/// In-progress passkey ceremonies. Each challenge is bound to the Transport V2
/// session that issued it, mirroring the enclave's own `SessionId` binding:
/// a finish request is only ever sent on the session that started it.
#[derive(Default)]
struct PasskeyCeremonyRegistry {
    challenge_order: VecDeque<String>,
    sessions: HashMap<String, PasskeyCeremony>,
    grants: VecDeque<StepUpGrant>,
}

impl PasskeyCeremonyRegistry {
    fn remember_grant(&mut self, grant: StepUpGrant) {
        if self.grants.len() == MAX_TRACKED_PASSKEY_CEREMONIES {
            self.grants.pop_front();
        }
        self.grants.push_back(grant);
    }

    fn grant(&self, token: &str, action: PasskeyStepUpAction) -> Result<StepUpGrant> {
        let token_hash: [u8; 32] = Sha256::digest(token).into();
        self.grants
            .iter()
            .find(|grant| grant.token_hash == token_hash && grant.action == action)
            .filter(|grant| grant.issued_at.elapsed() < grant.lifetime)
            .copied()
            .ok_or(Error::PasskeyRestartRequired)
    }

    // Consume before sending. A lost response leaves the server outcome unknown.
    fn take_grant(&mut self, grant: StepUpGrant) -> Result<()> {
        let index = self
            .grants
            .iter()
            .position(|pending| *pending == grant)
            .ok_or(Error::PasskeyRestartRequired)?;
        self.grants.remove(index);
        if grant.issued_at.elapsed() >= grant.lifetime {
            return Err(Error::PasskeyRestartRequired);
        }
        Ok(())
    }

    fn remember(&mut self, challenge_id: String, ceremony: PasskeyCeremony) {
        if self
            .sessions
            .insert(challenge_id.clone(), ceremony)
            .is_none()
        {
            self.challenge_order.push_back(challenge_id.clone());
            if self.challenge_order.len() > MAX_TRACKED_PASSKEY_CEREMONIES {
                if let Some(evicted) = self.challenge_order.pop_front() {
                    self.sessions.remove(&evicted);
                }
            }
        } else {
            // Refresh recency without growing the registry.
            if let Some(position) = self
                .challenge_order
                .iter()
                .position(|challenge| challenge == &challenge_id)
            {
                self.challenge_order.remove(position);
            }
            self.challenge_order.push_back(challenge_id);
        }
    }

    fn forget(&mut self, challenge_id: &str) {
        if self.sessions.remove(challenge_id).is_some() {
            self.challenge_order
                .retain(|challenge| challenge != challenge_id);
        }
    }

    fn get(&self, challenge_id: &str) -> Option<PasskeyCeremony> {
        self.sessions.get(challenge_id).copied()
    }
}

fn logical_target_path(target: &str) -> &str {
    target.split('?').next().unwrap_or(target)
}

/// Logical targets that start a passkey ceremony and therefore refresh the
/// transport session near expiry before sending.
fn is_passkey_start_target(target: &str) -> bool {
    matches!(
        logical_target_path(target),
        "/login/v2" | "/protected/passkeys/register/start" | "/protected/passkeys/step-up/start"
    )
}

/// Logical targets whose passkey challenge lives in enclave memory on the
/// transport session that issued it; they never handshake, refresh, or
/// recover a session on their own.
fn is_passkey_finish_target(target: &str) -> bool {
    matches!(
        logical_target_path(target),
        "/login/v2/passkey/finish"
            | "/protected/passkeys/register/finish"
            | "/protected/passkeys/step-up/finish"
    )
}

/// The fields the transport layer needs from passkey request bodies, without
/// modeling the whole request.
#[derive(Deserialize)]
struct PasskeyRequestHints<'a> {
    #[serde(borrow, default)]
    action: Option<&'a str>,
    #[serde(borrow, default)]
    challenge_id: Option<&'a str>,
}

/// Body of the three passkey finish endpoints: the challenge being completed
/// and the authenticator's credential in the server's WebAuthn JSON shape.
#[derive(Serialize)]
struct PasskeyCeremonyFinishRequest<'a> {
    challenge_id: &'a str,
    credential: &'a serde_json::Value,
}

#[derive(Serialize)]
struct PasskeyRegisterStartRequest<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    current_password: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    step_up_token: Option<&'a str>,
    label: &'a str,
}

#[derive(Serialize)]
struct PasskeyStepUpStartRequest<'a> {
    action: &'a PasskeyStepUpAction,
    current_password: &'a str,
}

#[derive(Serialize)]
struct PasskeyLabelRequest<'a> {
    label: &'a str,
}

#[derive(Serialize)]
struct PasskeyStepUpTokenRequest<'a> {
    step_up_token: &'a str,
}

#[derive(Serialize)]
struct StepUpChangePasswordRequest<'a> {
    step_up_token: &'a str,
    new_password: &'a str,
}

/// Read the optional account ID without changing the SDK's public response types.
#[derive(Deserialize)]
struct CredentialUpdate<T> {
    user_id: Option<Uuid>,
    #[serde(flatten)]
    response: T,
}

/// Wire form of the delete response, including the fresh password-only token
/// pair issued when the last passkey is removed.
#[derive(Deserialize)]
struct PasskeyDeleteResponse {
    deleted_id: Uuid,
    remaining_passkeys: usize,
    revoked_sessions: u64,
    #[serde(default)]
    current_session_revoked: Option<bool>,
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    refresh_token: Option<String>,
}

/// The minimum transport-session lifetime a passkey Step 1 call requires
/// before it is sent. Grant spends bypass proactive rotation entirely.
fn passkey_session_floor(target: &str, body: Option<&[u8]>) -> Duration {
    if !is_passkey_start_target(target) {
        return Duration::ZERO;
    }
    let hints = body.and_then(|body| serde_json::from_slice::<PasskeyRequestHints<'_>>(body).ok());
    match logical_target_path(target) {
        "/protected/passkeys/step-up/start"
            if hints
                .as_ref()
                .is_some_and(|hints| hints.action == Some("register_passkey")) =>
        {
            PASSKEY_STEP_UP_REGISTER_MIN_SESSION_REMAINING
        }
        "/protected/passkeys/step-up/start" => STEP_UP_MIN_SESSION_REMAINING,
        _ => PASSKEY_START_MIN_SESSION_REMAINING,
    }
}

/// The challenge a passkey finish request is completing, from its request
/// body. `None` on a finish target means the request cannot be bound to a
/// session and must be refused.
fn passkey_finish_challenge_id(target: &str, body: Option<&[u8]>) -> Option<String> {
    if !is_passkey_finish_target(target) {
        return None;
    }
    let hints =
        body.and_then(|body| serde_json::from_slice::<PasskeyRequestHints<'_>>(body).ok())?;
    hints
        .challenge_id
        .filter(|challenge_id| !challenge_id.is_empty())
        .map(str::to_owned)
}

/// The challenge a passkey Step 1 response started, from the response body.
/// `/login/v2` only binds a ceremony when the account actually requires a
/// passkey.
fn passkey_started_challenge_id(target: &str, body: &[u8]) -> Option<String> {
    if !is_passkey_start_target(target) {
        return None;
    }
    #[derive(Deserialize)]
    struct PasskeyStartResponse<'a> {
        #[serde(borrow, default)]
        status: Option<&'a str>,
        #[serde(borrow, default)]
        challenge_id: Option<&'a str>,
    }
    let response: PasskeyStartResponse<'_> = serde_json::from_slice(body).ok()?;
    if logical_target_path(target) == "/login/v2" && response.status != Some("passkey_required") {
        return None;
    }
    response
        .challenge_id
        .filter(|challenge_id| !challenge_id.is_empty())
        .map(str::to_owned)
}

fn permits_session_recovery(target: &str, source: CredentialSource) -> bool {
    // Password and step-up requests share routes. Only the latter spend a grant.
    if matches!(source, CredentialSource::StepUp { .. }) {
        return false;
    }
    !matches!(
        logical_target_path(target),
        "/auth/github/callback"
            | "/auth/google/callback"
            | "/auth/apple/callback"
            | "/auth/native-handoff/redeem"
            | "/auth/managed-host/redeem"
            | "/auth/managed-host/refresh"
            | "/auth/managed-host/logout"
            | "/login/v2/passkey/finish"
            | "/protected/passkeys/register/finish"
            | "/protected/passkeys/step-up/finish"
    )
}

fn is_passkey_reset_upgrade_required(error: &Error) -> bool {
    error.api_status() == Some(426)
        && error.api_error_code().as_deref() == Some("passkey_reset_upgrade_required")
}

fn map_passkey_2fa_required(error: Error) -> Error {
    if error.api_status() == Some(403)
        && error.api_error_code().as_deref() == Some("passkey_2fa_required")
    {
        Error::Passkey2faRequired
    } else {
        error
    }
}

// RUSTSEC-2026-0733: eventsource-stream 0.2.3 slices a leading UTF-8 BOM
// at byte one. Strip all consecutive leading markers so the parser never
// starts on another one. Leave the raw response body API untouched.
fn strip_sse_bom<E>(
    body: impl Stream<Item = std::result::Result<Bytes, E>> + Unpin,
) -> impl Stream<Item = std::result::Result<Bytes, E>> {
    const BOM: &[u8] = b"\xef\xbb\xbf";

    stream::unfold((body.peekable(), true), |(mut body, at_start)| async move {
        if at_start {
            let mut matched = 0;
            while let Some(Ok(chunk)) = Pin::new(&mut body).peek_mut().await {
                let remaining = &BOM[matched..];
                if chunk.starts_with(remaining) {
                    *chunk = chunk.slice(remaining.len()..);
                    matched = 0;
                } else if remaining.starts_with(chunk) {
                    // Only wait for more bytes if this can still be a BOM.
                    matched += chunk.len();
                    body.next().await;
                } else {
                    break;
                }
            }
            // A mismatch, error or EOF leaves any partial prefix intact.
            // The peeked chunk or error stays queued for the next poll.
            if matched != 0 {
                return Some((Ok(Bytes::from_static(&BOM[..matched])), (body, false)));
            }
        }
        let item = body.next().await?;
        let at_start = at_start && item.is_err();
        Some((item, (body, at_start)))
    })
}

async fn collect_response_body(mut body: OpenSecretResponseBody) -> Result<Bytes> {
    let mut collected = BytesMut::new();
    while let Some(chunk) = body.next().await {
        collected.extend_from_slice(&chunk?);
    }
    Ok(collected.freeze())
}

fn transport_error(error: TransportV2Error) -> Error {
    match error {
        TransportV2Error::InvalidConfiguration => {
            Error::Configuration("Transport V2 configuration is invalid".to_string())
        }
        TransportV2Error::AttestationRejected => Error::AttestationVerificationFailed(
            "Transport V2 attestation or PCR policy was rejected".to_string(),
        ),
        TransportV2Error::ReleaseVerificationFailed(reason) => {
            Error::AttestationVerificationFailed(format!(
                "Transport V2 release verification failed: {reason}"
            ))
        }
        TransportV2Error::SessionExpired => {
            Error::Session("Transport V2 session expired".to_string())
        }
        TransportV2Error::Http(error) => Error::Http(error),
        TransportV2Error::UntrustedOuterResponse | TransportV2Error::SessionRecoveryHint(_) => {
            Error::InvalidResponse(
                "Transport V2 returned an unauthenticated outer response".to_string(),
            )
        }
        TransportV2Error::Authentication
        | TransportV2Error::InvalidFrame
        | TransportV2Error::InvalidRecord
        | TransportV2Error::InvalidSequence
        | TransportV2Error::TruncatedResponse
        | TransportV2Error::PostTerminalData => Error::InvalidResponse(
            "Transport V2 response authentication or framing failed".to_string(),
        ),
        _ => Error::Encryption(error.to_string()),
    }
}

fn should_retire_transport_session(error: &TransportV2Error) -> bool {
    matches!(
        error,
        TransportV2Error::SessionExpired
            | TransportV2Error::Authentication
            | TransportV2Error::UntrustedOuterResponse
            | TransportV2Error::SessionRecoveryHint(_)
            | TransportV2Error::InvalidFrame
            | TransportV2Error::InvalidRecord
            | TransportV2Error::InvalidSequence
            | TransportV2Error::TruncatedResponse
            | TransportV2Error::PostTerminalData
    )
}

fn retire_transport_session_after_stream_failure(retirement: &Option<SessionRetirement>) {
    let Some((slot, expected)) = retirement else {
        return;
    };
    let Ok(mut current) = slot.write() else {
        return;
    };
    if current
        .as_ref()
        .is_some_and(|session| Arc::ptr_eq(session, expected))
    {
        *current = None;
    }
}

fn response_body_from_events(
    events: ResponseEventStream,
    retirement: Option<SessionRetirement>,
) -> OpenSecretResponseBody {
    Box::pin(stream::unfold(
        (events, retirement, false),
        |(mut events, retirement, done)| async move {
            if done {
                return None;
            }
            match events.next().await {
                Some(Ok(ResponseEvent::Chunk(bytes))) => {
                    Some((Ok(bytes), (events, retirement, false)))
                }
                Some(Ok(ResponseEvent::End)) => None,
                Some(Ok(ResponseEvent::Error { code })) => Some((
                    Err(Error::InvalidResponse(format!(
                        "Transport V2 response stream failed ({code})"
                    ))),
                    (events, retirement, true),
                )),
                Some(Ok(ResponseEvent::Start { .. })) => {
                    retire_transport_session_after_stream_failure(&retirement);
                    Some((
                        Err(Error::InvalidResponse(
                            "Transport V2 response contained more than one start record"
                                .to_string(),
                        )),
                        (events, retirement, true),
                    ))
                }
                Some(Err(error)) => {
                    if should_retire_transport_session(&error) {
                        retire_transport_session_after_stream_failure(&retirement);
                    }
                    Some((Err(transport_error(error)), (events, retirement, true)))
                }
                None => {
                    retire_transport_session_after_stream_failure(&retirement);
                    Some((
                        Err(Error::InvalidResponse(
                            "Transport V2 response ended without authenticated finality"
                                .to_string(),
                        )),
                        (events, retirement, true),
                    ))
                }
            }
        },
    ))
}

async fn response_from_events(
    mut events: ResponseEventStream,
    retirement: Option<SessionRetirement>,
) -> Result<InferenceResponse> {
    let Some(start) = events.next().await else {
        retire_transport_session_after_stream_failure(&retirement);
        return Err(Error::InvalidResponse(
            "Transport V2 response ended before its start record".to_string(),
        ));
    };
    let start = match start {
        Ok(start) => start,
        Err(error) => {
            if should_retire_transport_session(&error) {
                retire_transport_session_after_stream_failure(&retirement);
            }
            return Err(transport_error(error));
        }
    };
    let ResponseEvent::Start { status, headers } = start else {
        retire_transport_session_after_stream_failure(&retirement);
        return Err(Error::InvalidResponse(
            "Transport V2 response did not begin with a start record".to_string(),
        ));
    };
    let status = http::StatusCode::from_u16(status)
        .map_err(|_| Error::InvalidResponse("Transport V2 status was invalid".to_string()))?;
    let mut response_headers = HttpHeaderMap::new();
    for logical in headers {
        let name = http::HeaderName::from_bytes(logical.name().as_bytes()).map_err(|_| {
            Error::InvalidResponse("Transport V2 header name was invalid".to_string())
        })?;
        let value = http::HeaderValue::from_str(logical.value()).map_err(|_| {
            Error::InvalidResponse("Transport V2 header value was invalid".to_string())
        })?;
        response_headers.append(name, value);
    }
    let mut response = HttpResponse::new(response_body_from_events(events, retirement));
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;
    Ok(response)
}

#[derive(Deserialize)]
struct JwtTimingClaims {
    exp: u64,
}

fn access_token_needs_refresh(token: &str, now: u64) -> bool {
    access_token_claims::<JwtTimingClaims>(token)
        .is_some_and(|claims| claims.exp <= now.saturating_add(30))
}

fn build_chat_completion_stream_request(
    mut request: ChatCompletionRequest,
) -> Result<InferenceRequest> {
    request.stream = Some(true);
    request.stream_options = Some(StreamOptions {
        include_usage: true,
    });
    HttpRequest::builder()
        .method(http::Method::POST)
        .uri("/v1/chat/completions")
        .header(header::ACCEPT, "text/event-stream")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Bytes::from(serde_json::to_vec(&request)?))
        .map_err(|error| {
            Error::Configuration(format!("Failed to build inference request: {error}"))
        })
}

fn parse_agent_sse_event(event_type: &str, data: &str) -> Option<Result<AgentSseEvent>> {
    let parsed = match event_type {
        "agent.message" => serde_json::from_str(data).map(AgentSseEvent::Message),
        "agent.reaction" => serde_json::from_str(data).map(AgentSseEvent::Reaction),
        "agent.typing" => serde_json::from_str(data).map(AgentSseEvent::Typing),
        "agent.done" => serde_json::from_str(data).map(AgentSseEvent::Done),
        "agent.error" => serde_json::from_str(data).map(AgentSseEvent::Error),
        _ => return None,
    };
    Some(parsed.map_err(|error| Error::Api {
        status: 0,
        message: format!("Failed to parse {event_type}: {error}"),
    }))
}

impl OpenSecretClient {
    /// Construct a client using the official production PCR0 trust roots.
    pub fn new(base_url: impl Into<String>) -> Result<Self> {
        Self::new_with_pcr0_environment(base_url, Pcr0Environment::default())
    }

    /// Construct a client using one explicit official PCR0 environment.
    pub fn new_with_pcr0_environment(
        base_url: impl Into<String>,
        pcr0_environment: Pcr0Environment,
    ) -> Result<Self> {
        Self::new_with_pcr0_trust_policy(base_url, Pcr0TrustPolicy::official_for(pcr0_environment))
    }

    /// Construct a client with an explicit PCR0 trust policy.
    pub fn new_with_pcr0_trust_policy(
        base_url: impl Into<String>,
        pcr0_trust_policy: Pcr0TrustPolicy,
    ) -> Result<Self> {
        let transport_v2 =
            TransportV2Client::new(base_url.into(), pcr0_trust_policy).map_err(transport_error)?;
        Self::with_transport(SessionManager::new(), transport_v2)
    }

    /// Construct a client for the verifier's official environment that shares
    /// `release_verifier` with every other client given a clone of it.
    ///
    /// Use this when one application creates several clients for the same
    /// environment, so that a release verified by one is not fetched and
    /// verified again by the next.
    pub fn new_with_release_verifier(
        base_url: impl Into<String>,
        release_verifier: crate::ReleaseVerifier,
    ) -> Result<Self> {
        let pcr0_trust_policy = Pcr0TrustPolicy::official_for(release_verifier.environment());
        let transport_v2 = TransportV2Client::with_release_verifier(
            base_url.into(),
            pcr0_trust_policy,
            Some(release_verifier),
        )
        .map_err(transport_error)?;
        Self::with_transport(SessionManager::new(), transport_v2)
    }

    /// Construct an API-key client using the official production PCR0 trust roots.
    pub fn new_with_api_key(base_url: impl Into<String>, api_key: String) -> Result<Self> {
        Self::new_with_api_key_and_pcr0_environment(base_url, api_key, Pcr0Environment::default())
    }

    /// Construct an API-key client using one explicit official PCR0 environment.
    pub fn new_with_api_key_and_pcr0_environment(
        base_url: impl Into<String>,
        api_key: String,
        pcr0_environment: Pcr0Environment,
    ) -> Result<Self> {
        Self::new_with_api_key_and_pcr0_trust_policy(
            base_url,
            api_key,
            Pcr0TrustPolicy::official_for(pcr0_environment),
        )
    }

    /// Construct an API-key client with an explicit PCR0 trust policy.
    pub fn new_with_api_key_and_pcr0_trust_policy(
        base_url: impl Into<String>,
        api_key: String,
        pcr0_trust_policy: Pcr0TrustPolicy,
    ) -> Result<Self> {
        let transport_v2 =
            TransportV2Client::new(base_url.into(), pcr0_trust_policy).map_err(transport_error)?;
        Self::with_transport(SessionManager::new_with_api_key(api_key), transport_v2)
    }

    fn with_transport(
        session_manager: SessionManager,
        transport_v2: TransportV2Client,
    ) -> Result<Self> {
        Ok(Self {
            session_manager,
            refresh_lock: Mutex::new(()),
            session_gate: Mutex::new(()),
            transport_session: Arc::new(RwLock::new(None)),
            passkey_ceremonies: StdMutex::new(PasskeyCeremonyRegistry::default()),
            transport_v2,
            cache_namespace_root: TransportV2CacheNamespaceRoot::generate()?,
            client_app: None,
        })
    }

    /// Replace the random per-client provider-cache namespace root.
    ///
    /// The root must be generated independently from account identifiers and
    /// credentials. Persist it when cache continuity across restarts matters.
    #[must_use]
    pub fn with_cache_namespace_root(mut self, root: TransportV2CacheNamespaceRoot) -> Self {
        self.cache_namespace_root = root;
        self
    }

    /// Identify the application that owns this client, independently of its credentials.
    ///
    /// The value is client-reported metadata inside encrypted logical requests,
    /// never an outer HTTP header. It overrides any caller-supplied
    /// `x-maple-client-app` headers and does not affect authentication or pricing.
    #[must_use]
    pub fn with_client_app(mut self, client_app: crate::ClientApp) -> Self {
        self.client_app = Some(client_app);
        self.transport_v2.set_client_app(client_app);
        self
    }

    /// Return the configured application, or `None` for an unconfigured client.
    pub fn client_app(&self) -> Option<crate::ClientApp> {
        self.client_app
    }

    /// Require Sigstore release verification to pass before accepting a
    /// non-local Transport V2 session.
    ///
    /// Defaults to `false` (fallback): session establishment awaits the
    /// Sigstore release check, and when it fails the legacy signed PCR0
    /// check decides the session. The session then reports
    /// `outcome=fallback`; if the legacy check also fails, establishment
    /// fails. When `true`, session establishment awaits release verification
    /// before returning usable session keys and skips the legacy signed PCR0
    /// check while keeping Nitro attestation and exact-loopback mock
    /// boundaries mandatory.
    ///
    /// Returns [`Error::Configuration`] when `require` is `true` on a client
    /// configured with [`Pcr0TrustPolicy::from_static_allowlist`].
    pub fn with_require_release_verification(mut self, require: bool) -> Result<Self> {
        if require && self.transport_v2.release_verifier().is_none() {
            return Err(Error::Configuration(
                "Release verification cannot be required for a static PCR0 allowlist".to_string(),
            ));
        }
        self.transport_v2 = self
            .transport_v2
            .with_require_release_verification(require)
            .map_err(transport_error)?;
        Ok(self)
    }

    /// Return whether non-local sessions require Sigstore release verification
    /// to pass before session acceptance.
    #[must_use]
    pub fn requires_release_verification(&self) -> bool {
        self.transport_v2.requires_release_verification()
    }

    /// Register a persistence callback invoked whenever a new [`TokenPair`] is
    /// committed to this client (including silent proactive refreshes).
    ///
    /// The callback is always invoked after internal session locks are released
    /// so callers may safely inspect the client without deadlocking. Never log
    /// raw token values from this callback.
    #[must_use]
    pub fn with_on_tokens_updated(self, callback: TokensUpdatedCallback) -> Self {
        let _ = self.session_manager.set_on_tokens_updated(callback);
        self
    }

    /// Register or replace the persistence callback invoked whenever a new
    /// [`TokenPair`] is committed to this client (including silent proactive
    /// refreshes).
    ///
    /// The callback is always invoked after internal session locks are released
    /// so callers may safely inspect the client without deadlocking. Never log
    /// raw token values from this callback.
    pub fn set_on_tokens_updated(&self, callback: TokensUpdatedCallback) -> Result<()> {
        self.session_manager.set_on_tokens_updated(callback)
    }

    /// Remove any previously registered token-update callback.
    pub fn clear_on_tokens_updated(&self) -> Result<()> {
        self.session_manager.clear_on_tokens_updated()
    }

    /// Return the most recent completed release-verification observation.
    ///
    /// Each non-local session records its verification outcome before
    /// establishment returns; in fallback mode (the default) this is the
    /// Sigstore result even when the legacy check then decides the session,
    /// and when [`Self::with_require_release_verification`] is enabled it is
    /// the deciding result. `None` when no non-local session has run a
    /// release check yet. Mock attestation produces no observation. The
    /// returned snapshot is independent of the client's stored result.
    #[must_use]
    pub fn last_release_verification(&self) -> Option<crate::ReleaseVerificationResult> {
        self.transport_v2.last_release_verification()
    }

    /// Return the release verifier this client observes sessions with, or
    /// `None` for a custom allowlist, which has no official release to check.
    pub fn release_verifier(&self) -> Option<&crate::ReleaseVerifier> {
        self.transport_v2.release_verifier()
    }

    pub fn set_api_key(&self, api_key: String) -> Result<()> {
        self.session_manager.set_api_key(api_key)
    }

    pub fn clear_api_key(&self) -> Result<()> {
        self.session_manager.clear_api_key()
    }

    pub async fn perform_attestation_handshake(&self) -> Result<()> {
        let _gate = self.session_gate.lock().await;
        let session = Arc::new(
            self.transport_v2
                .establish_session()
                .await
                .map_err(transport_error)?,
        );
        let mut current = self
            .transport_session
            .write()
            .map_err(|_| Error::Session("Transport V2 session state is unavailable".to_string()))?;
        *current = Some(session);
        Ok(())
    }

    /// Reserve one exact anonymous request for a hosted native OAuth handoff.
    ///
    /// The returned IDs may be sent to the hosted browser so the enclave can
    /// bind its signed grant to this request. The handle itself must remain in
    /// the native process and is consumed exactly once by redemption.
    pub async fn prepare_native_oauth_handoff(&self) -> Result<PreparedNativeOAuthHandoff> {
        let credential_generation = self.session_manager.anonymous_generation()?;
        let session = self.ensure_transport_session().await?;
        let prepared_request = {
            let current = self.transport_session.read().map_err(|_| {
                Error::Session("Transport V2 session state is unavailable".to_string())
            })?;
            if !current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                return Err(Error::Session(
                    "Native OAuth transport session is no longer current".to_string(),
                ));
            }
            self.session_manager
                .admit_if_anonymous_generation_is_current(credential_generation, || {
                    session.prepare_request_id().map_err(transport_error)
                })?
        };
        let session_id = session.encoded_id();
        let request_id = prepared_request.encoded();
        Ok(PreparedNativeOAuthHandoff {
            session,
            prepared_request,
            session_id,
            request_id,
            credential_generation,
        })
    }

    /// Redeem a hosted handoff grant through the exact request prepared above.
    ///
    /// No credential or cache namespace root is attached. This method sends at
    /// most once and never allocates a replacement request ID.
    pub async fn redeem_native_oauth_handoff(
        &self,
        prepared: PreparedNativeOAuthHandoff,
        grant: NativeOAuthHandoffGrant,
    ) -> Result<LoginResponse> {
        // Hold the current-session read lock through sealing, and the
        // credential read lock inside it. A concurrent session replacement or
        // authentication change must linearize wholly before or after this
        // exact request becomes eligible for transmission.
        let sealed = {
            let current = self.transport_session.read().map_err(|_| {
                Error::Session("Transport V2 session state is unavailable".to_string())
            })?;
            let current = current.as_ref().ok_or_else(|| {
                Error::Session("Native OAuth transport session is no longer current".to_string())
            })?;
            if current.is_expired() || !Arc::ptr_eq(current, &prepared.session) {
                return Err(Error::Session(
                    "Native OAuth transport session is no longer current".to_string(),
                ));
            }
            self.session_manager
                .admit_if_anonymous_generation_is_current(prepared.credential_generation, || {
                    let body = Bytes::from(serde_json::to_vec(&NativeOAuthHandoffRedeemRequest {
                        grant: grant.as_str(),
                    })?);
                    let mut headers = vec![LogicalHeader::new(
                        header::CONTENT_TYPE.as_str().to_string(),
                        "application/json".to_string(),
                    )
                    .map_err(transport_error)?];
                    if let Some(client_app) = self.client_app {
                        headers.push(
                            LogicalHeader::new(
                                "x-maple-client-app".to_string(),
                                client_app.as_str().to_string(),
                            )
                            .map_err(transport_error)?,
                        );
                    }
                    let request = LogicalRequest::new(
                        None,
                        None,
                        http::Method::POST,
                        "/auth/native-handoff/redeem".to_string(),
                        headers,
                        Some(body),
                    )
                    .map_err(transport_error)?;
                    self.transport_v2
                        .seal_with_id(&prepared.session, prepared.prepared_request, request)
                        .map_err(transport_error)
                })?
        };
        drop(grant);

        let events = match self.transport_v2.send_sealed(sealed).await {
            Ok(events) => events,
            Err(error) => {
                // Delivery may have happened even when no authenticated
                // response arrived. The enclave may therefore have bound the
                // session while this client still appears anonymous.
                self.clear_transport_session_if(&prepared.session)?;
                return Err(transport_error(error));
            }
        };
        let response = match response_from_events(
            events,
            Some((
                Arc::clone(&self.transport_session),
                Arc::clone(&prepared.session),
            )),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => {
                self.clear_transport_session_if(&prepared.session)?;
                return Err(error);
            }
        };
        let status = response.status();
        let body = match collect_response_body(response.into_body()).await {
            Ok(body) => body,
            Err(error) => {
                self.clear_transport_session_if(&prepared.session)?;
                return Err(error);
            }
        };
        if !status.is_success() {
            self.clear_transport_session_if(&prepared.session)?;
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        let mut response: LoginResponse = match serde_json::from_slice(&body) {
            Ok(response) => response,
            Err(error) => {
                self.clear_transport_session_if(&prepared.session)?;
                return Err(error.into());
            }
        };
        let installed = {
            // The response belongs to the retained session. Do not install it
            // into a client whose session was replaced while redemption was
            // in flight, even if its credential generation is still anonymous.
            let current = self.transport_session.read().map_err(|_| {
                Error::Session("Transport V2 session state is unavailable".to_string())
            })?;
            if current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &prepared.session))
            {
                self.session_manager
                    .set_tokens_if_anonymous_generation_deferred(
                        prepared.credential_generation,
                        response.access_token.clone(),
                        response.refresh_token.clone(),
                    )?
            } else {
                false
            }
        };
        if installed {
            self.session_manager.drain_token_notifications();
        }
        if !installed {
            response.access_token.zeroize();
            response.refresh_token.zeroize();
            self.clear_transport_session_if(&prepared.session)?;
            return Err(Error::Authentication(
                "Authentication changed during native OAuth handoff".to_string(),
            ));
        }
        Ok(response)
    }

    /// Reserve one exact anonymous Transport V2 request for managed-host
    /// handoff redemption.
    ///
    /// The returned `session_id` and `request_id` are sent to the user's
    /// controller so OpenSecret can bind the 5-minute handoff grant to this
    /// exact Transport V2 request. The handle itself is non-Clone and consumed
    /// once by [`Self::redeem_managed_host_handoff`].
    pub async fn prepare_managed_host_handoff(&self) -> Result<PreparedManagedHostHandoff> {
        let credential_generation = self
            .session_manager
            .anonymous_generation_with_error("Managed-host handoff requires an anonymous client")?;
        let session = self.ensure_transport_session().await?;
        let prepared_request = {
            let current = self.transport_session.read().map_err(|_| {
                Error::Session("Transport V2 session state is unavailable".to_string())
            })?;
            if !current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                return Err(Error::Session(
                    "Managed-host transport session is no longer current".to_string(),
                ));
            }
            self.session_manager
                .admit_if_anonymous_generation_is_current_with_error(
                    credential_generation,
                    "Authentication changed during managed-host handoff",
                    || session.prepare_request_id().map_err(transport_error),
                )?
        };
        let session_id = session.encoded_id();
        let request_id = prepared_request.encoded();
        Ok(PreparedManagedHostHandoff {
            session,
            prepared_request,
            session_id,
            request_id,
            credential_generation,
        })
    }

    /// Redeem a 5-minute managed-host handoff grant through the exact
    /// Transport V2 request prepared by [`Self::prepare_managed_host_handoff`].
    ///
    /// Signs `maple.managed-host.redeem.v1` with `signer`, attaches no
    /// Transport V2 credential or cache namespace root, sends at most once,
    /// and atomically installs both the returned managed-host tokens and
    /// `signer` into this client so future refreshes automatically perform
    /// managed-host PoP refresh.
    pub async fn redeem_managed_host_handoff(
        &self,
        prepared: PreparedManagedHostHandoff,
        grant: ManagedHostHandoffGrant,
        signer: Arc<dyn ManagedHostPoPSigner>,
    ) -> Result<ManagedHostAuthResponse> {
        validate_ed25519_point_strict(&signer.public_key_bytes(), "host_public_key")?;
        let host_public_key = signer.host_public_key_hex();
        let pop_message = build_managed_host_redeem_pop_message(
            grant.as_str(),
            prepared.session_id(),
            prepared.request_id(),
            &host_public_key,
        )?;
        let signature = signer.sign_pop_hex(&pop_message)?;
        drop(pop_message);

        let sealed = {
            let current = self.transport_session.read().map_err(|_| {
                Error::Session("Transport V2 session state is unavailable".to_string())
            })?;
            let current = current.as_ref().ok_or_else(|| {
                Error::Session("Managed-host transport session is no longer current".to_string())
            })?;
            if current.is_expired() || !Arc::ptr_eq(current, &prepared.session) {
                return Err(Error::Session(
                    "Managed-host transport session is no longer current".to_string(),
                ));
            }
            self.session_manager
                .admit_if_anonymous_generation_is_current_with_error(
                    prepared.credential_generation,
                    "Authentication changed during managed-host handoff",
                    || {
                        let body = Bytes::from(serde_json::to_vec(&ManagedHostRedeemRequest {
                            grant: grant.as_str().to_string(),
                            signature,
                            proof_algorithm: signer.proof_algorithm(),
                        })?);
                        let request = LogicalRequest::new(
                            None,
                            None,
                            http::Method::POST,
                            "/auth/managed-host/redeem".to_string(),
                            vec![LogicalHeader::new(
                                header::CONTENT_TYPE.as_str().to_string(),
                                "application/json".to_string(),
                            )
                            .map_err(transport_error)?],
                            Some(body),
                        )
                        .map_err(transport_error)?;
                        self.transport_v2
                            .seal_with_id(&prepared.session, prepared.prepared_request, request)
                            .map_err(transport_error)
                    },
                )?
        };
        drop(grant);

        let events = match self.transport_v2.send_sealed(sealed).await {
            Ok(events) => events,
            Err(error) => {
                self.clear_transport_session_if(&prepared.session)?;
                return Err(transport_error(error));
            }
        };
        let response = match response_from_events(
            events,
            Some((
                Arc::clone(&self.transport_session),
                Arc::clone(&prepared.session),
            )),
        )
        .await
        {
            Ok(response) => response,
            Err(error) => {
                self.clear_transport_session_if(&prepared.session)?;
                return Err(error);
            }
        };
        let status = response.status();
        let body = match collect_response_body(response.into_body()).await {
            Ok(body) => body,
            Err(error) => {
                self.clear_transport_session_if(&prepared.session)?;
                return Err(error);
            }
        };
        if !status.is_success() {
            self.clear_transport_session_if(&prepared.session)?;
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        let mut response: ManagedHostAuthResponse = match serde_json::from_slice(&body) {
            Ok(response) => response,
            Err(error) => {
                self.clear_transport_session_if(&prepared.session)?;
                return Err(error.into());
            }
        };
        let installed = {
            let current = self.transport_session.read().map_err(|_| {
                Error::Session("Transport V2 session state is unavailable".to_string())
            })?;
            if current
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, &prepared.session))
            {
                self.session_manager
                    .set_managed_host_tokens_if_anonymous_generation_deferred(
                        prepared.credential_generation,
                        response.access_token.clone(),
                        response.refresh_token.clone(),
                        signer,
                    )?
            } else {
                false
            }
        };
        if installed {
            self.session_manager.drain_token_notifications();
        }
        if !installed {
            response.access_token.zeroize();
            response.refresh_token.zeroize();
            self.clear_transport_session_if(&prepared.session)?;
            return Err(Error::Authentication(
                "Authentication changed during managed-host handoff".to_string(),
            ));
        }
        Ok(response)
    }

    async fn ensure_transport_session(&self) -> Result<Arc<TransportV2Session>> {
        self.ensure_transport_session_with_floor(Duration::ZERO)
            .await
    }

    /// Returns the current transport session when more than `min_remaining`
    /// of its lifetime is left, and otherwise establishes a fresh one. Passkey
    /// Step 1 calls use this to keep a biometric prompt from outliving the
    /// session that issued its challenge.
    async fn ensure_transport_session_with_floor(
        &self,
        min_remaining: Duration,
    ) -> Result<Arc<TransportV2Session>> {
        if let Some(session) = self.current_transport_session()? {
            if session.remaining() > min_remaining {
                return Ok(session);
            }
            self.clear_transport_session_if(&session)?;
        }

        let _gate = self.session_gate.lock().await;
        if let Some(session) = self.current_transport_session()? {
            if session.remaining() > min_remaining {
                return Ok(session);
            }
            self.clear_transport_session_if(&session)?;
        }

        let session = Arc::new(
            self.transport_v2
                .establish_session()
                .await
                .map_err(transport_error)?,
        );
        let mut current = self
            .transport_session
            .write()
            .map_err(|_| Error::Session("Transport V2 session state is unavailable".to_string()))?;
        *current = Some(Arc::clone(&session));
        Ok(session)
    }

    fn ceremonies(&self) -> Result<std::sync::MutexGuard<'_, PasskeyCeremonyRegistry>> {
        self.passkey_ceremonies
            .lock()
            .map_err(|_| Error::Session("Passkey ceremony state is unavailable".to_string()))
    }

    fn forget_passkey_ceremony(&self, challenge_id: &str) -> Result<()> {
        self.ceremonies()?.forget(challenge_id);
        Ok(())
    }

    /// The transport session that started a passkey ceremony, without
    /// handshaking or refreshing anything. A missing challenge, a missing or
    /// replaced session, or an expired session all mean the enclave-side
    /// challenge is unrecoverable: the caller must start the ceremony again.
    fn require_passkey_ceremony_session(
        &self,
        challenge_id: Option<&str>,
    ) -> Result<Arc<TransportV2Session>> {
        let restart_required = Error::PasskeyRestartRequired;
        let Some(challenge_id) = challenge_id else {
            return Err(restart_required);
        };
        let Some(session) = self.current_transport_session()? else {
            self.forget_passkey_ceremony(challenge_id)?;
            return Err(restart_required);
        };
        let bound = self.ceremonies()?.get(challenge_id);
        if bound.is_some_and(|ceremony| ceremony.session_id == Uuid::from_bytes(session.id_bytes()))
            && !session.is_expired()
        {
            return Ok(session);
        }
        self.forget_passkey_ceremony(challenge_id)?;
        Err(restart_required)
    }

    /// Verifies up front that the transport session that started a passkey
    /// ceremony is still current, before an authenticated call can refresh
    /// an expiring access token and replace the session. The send itself
    /// re-checks the binding; this keeps the token refresh from being
    /// wasted on a ceremony that can no longer finish.
    fn assert_passkey_finish_session(&self, challenge_id: &str) -> Result<()> {
        self.require_passkey_ceremony_session(Some(challenge_id))
            .map(|_| ())
    }

    fn with_current_transport<T>(
        &self,
        session: &Arc<TransportV2Session>,
        apply: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let current = self
            .transport_session
            .read()
            .map_err(|_| Error::Session("Transport V2 session state is unavailable".to_string()))?;
        if session.is_expired()
            || current
                .as_ref()
                .is_none_or(|active| !Arc::ptr_eq(active, session))
        {
            return Err(Error::PasskeyRestartRequired);
        }
        apply()
    }

    fn install_credential_update(
        &self,
        condition: UserTokenCondition,
        session: &Arc<TransportV2Session>,
        access_token: Option<String>,
        refresh_token: Option<String>,
    ) -> Result<()> {
        let (access, refresh) = match (access_token, refresh_token) {
            (Some(access), Some(refresh)) => (access, refresh),
            (None, None) => return Ok(()),
            _ => {
                return Err(Error::InvalidResponse(
                    "Incomplete credential update".to_string(),
                ))
            }
        };
        let installed = self.with_current_transport(session, || {
            self.session_manager.set_user_tokens_if_current_deferred(
                condition,
                access,
                Some(refresh),
            )
        })?;
        if !installed {
            return Err(Error::Authentication(
                "Credentials changed during request".to_string(),
            ));
        }
        self.session_manager.drain_token_notifications();
        Ok(())
    }

    fn current_transport_session(&self) -> Result<Option<Arc<TransportV2Session>>> {
        self.transport_session
            .read()
            .map(|session| session.clone())
            .map_err(|_| Error::Session("Transport V2 session state is unavailable".to_string()))
    }

    fn clear_transport_session_if(&self, expected: &Arc<TransportV2Session>) -> Result<()> {
        let mut current = self
            .transport_session
            .write()
            .map_err(|_| Error::Session("Transport V2 session state is unavailable".to_string()))?;
        if current
            .as_ref()
            .is_some_and(|session| Arc::ptr_eq(session, expected))
        {
            *current = None;
        }
        Ok(())
    }

    pub fn get_session_id(&self) -> Result<Option<Uuid>> {
        let Some(session) = self.current_transport_session()? else {
            return Ok(None);
        };
        if session.is_expired() {
            self.clear_transport_session_if(&session)?;
            return Ok(None);
        }
        Ok(Some(Uuid::from_bytes(session.id_bytes())))
    }

    pub async fn test_connection(&self) -> Result<String> {
        let response = self
            .send_logical_request(
                http::Method::GET,
                "/health-check".to_string(),
                Vec::new(),
                None,
                ResolvedAuth {
                    token: None,
                    source: CredentialSource::Anonymous,
                },
                false,
            )
            .await?;
        let status = response.status();
        let body = collect_response_body(response.into_body()).await?;
        if !status.is_success() {
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        String::from_utf8(body.to_vec()).map_err(Into::into)
    }

    async fn encrypted_api_call<T: Serialize, U: DeserializeOwned>(
        &self,
        endpoint: &str,
        method: &str,
        data: Option<T>,
    ) -> Result<U> {
        let auth = self.resolve_auth(AuthHeaderMode::None)?;
        self.json_request(endpoint, method, data, auth).await
    }

    async fn authenticated_api_call<T: Serialize, U: DeserializeOwned>(
        &self,
        endpoint: &str,
        method: &str,
        data: Option<T>,
    ) -> Result<U> {
        let auth = self
            .resolve_auth_after_preflight(AuthHeaderMode::Jwt)
            .await?;
        self.json_request(endpoint, method, data, auth).await
    }

    async fn json_request<T: Serialize, U: DeserializeOwned>(
        &self,
        endpoint: &str,
        method: &str,
        data: Option<T>,
        auth: ResolvedAuth,
    ) -> Result<U> {
        self.json_request_with_session(endpoint, method, data, auth)
            .await
            .map(|(response, _)| response)
    }

    async fn json_request_with_session<T: Serialize, U: DeserializeOwned>(
        &self,
        endpoint: &str,
        method: &str,
        data: Option<T>,
        auth: ResolvedAuth,
    ) -> Result<(U, Arc<TransportV2Session>)> {
        let owner = auth.source;
        let method = http::Method::from_bytes(method.as_bytes()).map_err(|error| {
            Error::Configuration(format!("Invalid logical HTTP method: {error}"))
        })?;
        let body = data
            .map(|data| serde_json::to_vec(&data).map(Bytes::from))
            .transpose()?;
        let headers = if body.is_some() {
            vec![LogicalHeader::new(
                header::CONTENT_TYPE.as_str().to_string(),
                "application/json".to_string(),
            )
            .map_err(transport_error)?]
        } else {
            Vec::new()
        };
        let (response, session) = self
            .send_logical_request_with_session(
                method,
                endpoint.to_string(),
                headers,
                body,
                auth,
                LogicalRequestOptions {
                    include_cache_namespace: false,
                    inference_send_budget: None,
                },
            )
            .await?;
        let status = response.status();
        let body = collect_response_body(response.into_body())
            .await
            .map_err(|error| owner.transport_failure(error))?;
        if !status.is_success() {
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        if let Some(challenge_id) = passkey_started_challenge_id(endpoint, &body) {
            let ceremony = PasskeyCeremony {
                session_id: Uuid::from_bytes(session.id_bytes()),
                owner,
            };
            let fence = match owner {
                CredentialSource::Login(version) => Some(CredentialFence::Version(version)),
                CredentialSource::CredentialUpdate(version)
                | CredentialSource::StepUp { version, .. } => {
                    Some(CredentialFence::Registration(version))
                }
                _ => None,
            };
            self.with_current_transport(&session, || {
                self.session_manager
                    .admit_if_credential_is_current(fence, || {
                        self.ceremonies()?.remember(challenge_id, ceremony);
                        Ok(())
                    })
            })?;
        }
        Ok((serde_json::from_slice(&body)?, session))
    }

    async fn send_logical_request(
        &self,
        method: http::Method,
        target: String,
        headers: Vec<LogicalHeader>,
        body: Option<Bytes>,
        auth: ResolvedAuth,
        include_cache_namespace: bool,
    ) -> Result<InferenceResponse> {
        self.send_logical_request_with_options(
            method,
            target,
            headers,
            body,
            auth,
            LogicalRequestOptions {
                include_cache_namespace,
                inference_send_budget: None,
            },
        )
        .await
    }

    async fn send_logical_request_with_options(
        &self,
        method: http::Method,
        target: String,
        headers: Vec<LogicalHeader>,
        body: Option<Bytes>,
        auth: ResolvedAuth,
        options: LogicalRequestOptions<'_>,
    ) -> Result<InferenceResponse> {
        self.send_logical_request_with_session(method, target, headers, body, auth, options)
            .await
            .map(|(response, _session)| response)
    }

    async fn send_logical_request_with_session(
        &self,
        method: http::Method,
        target: String,
        mut headers: Vec<LogicalHeader>,
        body: Option<Bytes>,
        auth: ResolvedAuth,
        options: LogicalRequestOptions<'_>,
    ) -> Result<(InferenceResponse, Arc<TransportV2Session>)> {
        headers.retain(|header| {
            !header
                .name()
                .eq_ignore_ascii_case(RELEASE_VERIFICATION_HEADER)
        });
        if let Some(client_app) = self.client_app {
            headers.retain(|header| !header.name().eq_ignore_ascii_case("x-maple-client-app"));
            headers.push(
                LogicalHeader::new(
                    "x-maple-client-app".to_string(),
                    client_app.as_str().to_string(),
                )
                .map_err(transport_error)?,
            );
        }
        let source = auth.source;
        let step_up = matches!(source, CredentialSource::StepUp { .. });
        let permits_recovery = permits_session_recovery(&target, source);
        let passkey_finish = is_passkey_finish_target(&target);
        let login_finish = passkey_finish && matches!(auth.source, CredentialSource::Login(_));
        let finish_challenge_id = passkey_finish_challenge_id(&target, body.as_deref());
        let session_floor = passkey_session_floor(&target, body.as_deref());
        let anonymous_generation = matches!(auth.source, CredentialSource::Anonymous)
            .then(|| self.session_manager.credential_generation())
            .transpose()?;
        let credential = auth
            .credential_kind()
            .zip(auth.token.as_ref())
            .map(|(kind, token)| Credential::new(kind, token.clone()))
            .transpose()
            .map_err(transport_error)?;
        let cache_namespace_root = (options.include_cache_namespace && credential.is_some())
            .then(|| CacheNamespaceRoot::from_bytes(self.cache_namespace_root.expose_bytes()));
        // Capture once: public inference bodies are owned Bytes, and typed
        // request bodies have already been serialized. A recovery must not
        // select a new credential or reconstruct any part of the request.
        let request = LogicalRequest::new(
            credential,
            cache_namespace_root,
            method,
            target,
            headers,
            body,
        )
        .map_err(transport_error)?;

        let mut recovery_used = false;
        loop {
            // A challenge or grant can only be consumed on its issuing session.
            let session = if let CredentialSource::StepUp { session_id, .. } = auth.source {
                self.require_step_up_session(session_id)?
            } else if passkey_finish {
                self.require_passkey_ceremony_session(finish_challenge_id.as_deref())?
            } else {
                self.ensure_transport_session_with_floor(session_floor)
                    .await?
            };
            // Fence each admission after session/attestation awaits, then seal
            // under the same credential read lock. Explicit per-request API
            // keys are immutable and independent of managed defaults.
            let seal = || {
                self.session_manager.admit_if_credential_is_current(
                    auth.fence().or_else(|| {
                        anonymous_generation
                            .map(|generation| CredentialFence::Generation { generation })
                    }),
                    || {
                        // Login verification consumes the challenge even on a 401
                        // or lost response. Only one caller can admit this finish.
                        if login_finish {
                            let id = finish_challenge_id
                                .as_deref()
                                .ok_or(Error::PasskeyRestartRequired)?;
                            let mut ceremonies = self.ceremonies()?;
                            if ceremonies
                                .get(id)
                                .is_none_or(|bound| bound.owner != auth.source)
                            {
                                return Err(Error::PasskeyRestartRequired);
                            }
                            ceremonies.forget(id);
                        }
                        self.transport_v2
                            .seal_request(&session, &request)
                            .map_err(transport_error)
                    },
                )
            };
            let sealed = if step_up {
                self.with_current_transport(&session, seal)
            } else {
                seal()
            };
            let sealed = match sealed {
                Err(Error::Authentication(_) | Error::Session(_)) if step_up => {
                    return Err(Error::PasskeyRestartRequired)
                }
                Err(Error::Authentication(_)) if login_finish => {
                    if let Some(id) = finish_challenge_id.as_deref() {
                        self.forget_passkey_ceremony(id)?;
                    }
                    return Err(Error::PasskeyRestartRequired);
                }
                result => result?,
            };
            // Reserve only an actual inference HTTP send. Session recovery
            // must share this ceiling with the caller's outer retry layer.
            if let Some(send_budget) = options.inference_send_budget {
                if !send_budget.try_reserve_send() {
                    return Err(Error::Other(
                        "Inference request send budget exhausted".to_string(),
                    ));
                }
            }
            match self.transport_v2.send_sealed(sealed).await {
                Ok(events) => {
                    drop(auth);
                    drop(request);
                    // Once encrypted response processing begins, neither
                    // authentication/framing errors nor partial bodies replay.
                    let response = response_from_events(
                        events,
                        Some((Arc::clone(&self.transport_session), Arc::clone(&session))),
                    )
                    .await
                    .map_err(|error| source.transport_failure(error))?;
                    // Only protected finishes can retry after an authentication 401.
                    if passkey_finish && !login_finish && response.status().as_u16() != 401 {
                        if let Some(challenge_id) = finish_challenge_id.as_deref() {
                            self.forget_passkey_ceremony(challenge_id)?;
                        }
                    }
                    return Ok((response, session));
                }
                Err(error) => {
                    if should_retire_transport_session(&error) {
                        self.clear_transport_session_if(&session)?;
                    }
                    if step_up {
                        return Err(Error::PasskeyRestartRequired);
                    }
                    if passkey_finish && matches!(error, TransportV2Error::SessionRecoveryHint(_)) {
                        // The enclave no longer knows the session that issued
                        // the challenge, so the ceremony cannot continue on a
                        // replacement session; it must start over.
                        if let Some(challenge_id) = finish_challenge_id.as_deref() {
                            self.forget_passkey_ceremony(challenge_id)?;
                        }
                        return Err(Error::PasskeyRestartRequired);
                    }
                    if permits_recovery
                        && !recovery_used
                        && options
                            .inference_send_budget
                            .is_none_or(|send_budget| send_budget.remaining() > 0)
                        && matches!(error, TransportV2Error::SessionRecoveryHint(_))
                    {
                        recovery_used = true;
                        continue;
                    }
                    return Err(transport_error(error));
                }
            }
        }
    }

    async fn send_resumption_request(
        &self,
        endpoint: &str,
        auth: ResolvedAuth,
        body: Option<Bytes>,
    ) -> Result<InferenceResponse> {
        let headers = if body.is_some() {
            vec![LogicalHeader::new(
                header::CONTENT_TYPE.as_str().to_string(),
                "application/json".to_string(),
            )
            .map_err(transport_error)?]
        } else {
            Vec::new()
        };
        self.send_logical_request(
            http::Method::POST,
            endpoint.to_string(),
            headers,
            body,
            auth,
            true,
        )
        .await
    }

    // A credential mutation may use its own proactive refresh, but must
    // never pick up a different sign-in while waiting for the refresh lock.
    async fn credential_update_auth(
        &self,
        challenge_id: Option<&str>,
    ) -> Result<(ResolvedAuth, CredentialVersion)> {
        let snapshot = self.session_manager.get_credential_snapshot()?;
        let version = snapshot.version();
        if let Some(id) = challenge_id {
            self.assert_passkey_finish_session(id)?;
            if self
                .ceremonies()?
                .get(id)
                .and_then(|bound| bound.owner.version())
                .is_none_or(|started| !version.same_authority(started))
            {
                return Err(Error::PasskeyRestartRequired);
            }
        }
        self.preflight_credential_update(snapshot).await
    }

    async fn preflight_credential_update(
        &self,
        snapshot: CredentialSnapshot,
    ) -> Result<(ResolvedAuth, CredentialVersion)> {
        let mut version = snapshot.version();
        let auth = ResolvedAuth {
            token: snapshot.tokens.map(|pair| pair.access_token),
            source: CredentialSource::CredentialUpdate(version),
        };
        if auth.token.is_none() {
            return Err(Error::Authentication("Missing access token".to_string()));
        }
        if !self.auth_needs_preflight_refresh(&auth)? {
            return Ok((auth, version));
        }

        let changed = || Error::Authentication("Credentials changed during refresh".to_string());
        {
            let _guard = self.refresh_lock.lock().await;
            let credentials = self.session_manager.get_credential_snapshot()?;
            if credentials.version() != version || !self.refresh_token_inner(credentials).await? {
                return Err(changed());
            }
        }
        self.session_manager.drain_token_notifications();
        let refreshed = self.session_manager.get_credential_snapshot()?;
        version.token_generation = version.token_generation.wrapping_add(1);
        if refreshed.version() != version {
            return Err(changed());
        }
        Ok((
            ResolvedAuth {
                token: refreshed.tokens.map(|pair| pair.access_token),
                source: CredentialSource::CredentialUpdate(version),
            },
            version,
        ))
    }

    async fn step_up_auth(
        &self,
        token: &str,
        action: PasskeyStepUpAction,
    ) -> Result<(ResolvedAuth, CredentialVersion)> {
        let grant = self.ceremonies()?.grant(token, action)?;
        let snapshot = self.step_up_snapshot(&grant)?;

        // Refresh can yield to another spender. Only the caller that removes
        // the still-live grant may seal a request with the current bearer.
        let (mut auth, version) = match self.preflight_credential_update(snapshot).await {
            Ok(current) => current,
            Err(error) => {
                // A failed refresh can retire the issuing session or clear its owner.
                self.step_up_snapshot(&grant)?;
                return Err(error);
            }
        };
        self.ceremonies()?.take_grant(grant)?;
        auth.source = CredentialSource::StepUp {
            version,
            session_id: grant.session_id,
        };
        Ok((auth, version))
    }

    fn step_up_snapshot(&self, grant: &StepUpGrant) -> Result<CredentialSnapshot> {
        self.require_step_up_session(grant.session_id)?;
        let snapshot = self.session_manager.get_credential_snapshot()?;
        if !snapshot.version().same_authority(grant.version) {
            return Err(Error::PasskeyRestartRequired);
        }
        Ok(snapshot)
    }

    fn require_step_up_session(&self, session_id: Uuid) -> Result<Arc<TransportV2Session>> {
        self.current_transport_session()?
            .filter(|session| {
                Uuid::from_bytes(session.id_bytes()) == session_id && !session.is_expired()
            })
            .ok_or(Error::PasskeyRestartRequired)
    }

    async fn resolve_auth_after_preflight(
        &self,
        auth_mode: AuthHeaderMode,
    ) -> Result<ResolvedAuth> {
        let initial = self.resolve_auth(auth_mode)?;
        if matches!(
            initial.source,
            CredentialSource::StoredApiKey { .. } | CredentialSource::ExplicitApiKey
        ) || !self.auth_needs_preflight_refresh(&initial)?
        {
            return Ok(initial);
        }

        let (refreshed, resolved) = {
            let _refresh_guard = self.refresh_lock.lock().await;
            let current = self.resolve_auth(auth_mode)?;
            let mut refreshed = false;
            if current == initial && self.auth_needs_preflight_refresh(&current)? {
                self.refresh_token_inner(self.session_manager.get_credential_snapshot()?)
                    .await?;
                refreshed = true;
            }
            (refreshed, self.resolve_auth(auth_mode))
        };
        if refreshed {
            self.session_manager.drain_token_notifications();
        }
        resolved
    }

    fn auth_needs_preflight_refresh(&self, auth: &ResolvedAuth) -> Result<bool> {
        let Some(token) = auth.token.as_deref() else {
            return Ok(false);
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Authentication("System clock is before Unix epoch".to_string()))?
            .as_secs();
        Ok(access_token_needs_refresh(token, now))
    }

    /// Sends a lossless request to an allowed OpenSecret inference endpoint.
    ///
    /// The complete logical request, including its selected credential, is
    /// authenticated inside one Transport V2 envelope. No outer credential is
    /// emitted. One marked outer session-recovery error may re-establish the
    /// attested session and resend the captured request with a fresh request
    /// ID. No other failure triggers replay, and there is no V1 downgrade.
    pub async fn send_inference_request(
        &self,
        request: InferenceRequest,
    ) -> Result<InferenceResponse> {
        self.send_inference_request_with_budget(request, InferenceSendBudget::new(2)?)
            .await
    }

    /// Sends an inference request while sharing a caller-owned send budget.
    ///
    /// Only inference HTTP sends consume this request-local budget. Attestation
    /// and proactive token refresh do not consume it, and callers can share it
    /// across their own retry layers.
    pub async fn send_inference_request_with_budget(
        &self,
        request: InferenceRequest,
        send_budget: InferenceSendBudget,
    ) -> Result<InferenceResponse> {
        let auth = self
            .resolve_auth_after_preflight(AuthHeaderMode::ApiKeyOrJwt)
            .await?;
        self.send_inference_request_with_auth(request, auth, send_budget)
            .await
    }

    /// Sends one inference request with an explicit per-request API key.
    ///
    /// This is intended for multiplexing callers such as maple-proxy. The key
    /// is placed only inside the encrypted request and is not retained by the
    /// client or installed as its default credential.
    pub async fn send_inference_request_with_api_key(
        &self,
        request: InferenceRequest,
        api_key: String,
    ) -> Result<InferenceResponse> {
        let credential = ResolvedAuth {
            token: Some(api_key),
            source: CredentialSource::ExplicitApiKey,
        };
        self.send_inference_request_with_auth(request, credential, InferenceSendBudget::new(2)?)
            .await
    }

    async fn send_inference_request_with_auth(
        &self,
        request: InferenceRequest,
        auth: ResolvedAuth,
        send_budget: InferenceSendBudget,
    ) -> Result<InferenceResponse> {
        let (parts, body) = request.into_parts();
        if parts.uri.scheme().is_some() || parts.uri.authority().is_some() {
            return Err(Error::Configuration(
                "Inference request URI must be relative".to_string(),
            ));
        }
        if !is_allowed_inference_endpoint(&parts.method, parts.uri.path()) {
            return Err(Error::Configuration(format!(
                "Inference endpoint is not allowed: {} {}",
                parts.method,
                parts.uri.path()
            )));
        }
        let target = parts
            .uri
            .path_and_query()
            .ok_or_else(|| Error::Configuration("Inference request URI has no path".to_string()))?
            .as_str()
            .to_string();
        let headers = sanitize_inference_request_headers(&parts.headers)
            .iter()
            .map(|(name, value)| {
                let value = value.to_str().map_err(|_| {
                    Error::Configuration("Inference header value was not textual".to_string())
                })?;
                LogicalHeader::new(name.as_str().to_string(), value.to_string())
                    .map_err(transport_error)
            })
            .collect::<Result<Vec<_>>>()?;
        let body = if parts.method == http::Method::GET && body.is_empty() {
            None
        } else {
            Some(body)
        };
        let response = self
            .send_logical_request_with_options(
                parts.method,
                target,
                headers,
                body,
                auth,
                LogicalRequestOptions {
                    include_cache_namespace: true,
                    inference_send_budget: Some(&send_budget),
                },
            )
            .await?;
        let (mut parts, body) = response.into_parts();
        parts.headers = sanitize_inference_response_headers(&parts.headers);
        Ok(HttpResponse::from_parts(parts, body))
    }

    /// Typed compatibility wrapper over the lossless inference transport.
    async fn encrypted_openai_call<T: Serialize, U: DeserializeOwned>(
        &self,
        endpoint: &str,
        method: &str,
        data: Option<T>,
    ) -> Result<U> {
        let method = http::Method::from_bytes(method.as_bytes()).map_err(|error| {
            Error::Configuration(format!("Invalid inference HTTP method: {error}"))
        })?;
        let request = json_inference_request(endpoint, method, data.as_ref())?;
        let response = self.send_inference_request(request).await?;
        json_inference_response(response).await
    }

    async fn encrypted_stream_call<T: Serialize>(
        &self,
        endpoint: &str,
        method: &str,
        data: Option<T>,
        auth_mode: AuthHeaderMode,
    ) -> Result<InferenceResponse> {
        let method = http::Method::from_bytes(method.as_bytes()).map_err(|error| {
            Error::Configuration(format!("Invalid streaming HTTP method: {error}"))
        })?;
        let body = data
            .map(|data| serde_json::to_vec(&data).map(Bytes::from))
            .transpose()?;
        let mut headers = vec![LogicalHeader::new(
            header::ACCEPT.as_str().to_string(),
            "text/event-stream".to_string(),
        )
        .map_err(transport_error)?];
        if body.is_some() {
            headers.push(
                LogicalHeader::new(
                    header::CONTENT_TYPE.as_str().to_string(),
                    "application/json".to_string(),
                )
                .map_err(transport_error)?,
            );
        }
        let auth = self.resolve_auth_after_preflight(auth_mode).await?;
        self.send_logical_request(method, endpoint.to_string(), headers, body, auth, false)
            .await
    }

    fn resolve_auth(&self, auth_mode: AuthHeaderMode) -> Result<ResolvedAuth> {
        let credentials = self.session_manager.get_credential_snapshot()?;
        match auth_mode {
            AuthHeaderMode::None => Ok(ResolvedAuth {
                token: None,
                source: CredentialSource::Anonymous,
            }),
            AuthHeaderMode::Jwt => Ok(ResolvedAuth {
                token: credentials
                    .tokens
                    .as_ref()
                    .map(|tokens| tokens.access_token.clone()),
                source: CredentialSource::StoredAccessToken {
                    generation: credentials.token_generation,
                },
            }),
            AuthHeaderMode::ApiKeyOrJwt => {
                if let Some(api_key) = credentials.api_key {
                    Ok(ResolvedAuth {
                        token: Some(api_key),
                        source: CredentialSource::StoredApiKey {
                            generation: credentials.api_key_generation,
                        },
                    })
                } else {
                    Ok(ResolvedAuth {
                        token: credentials.tokens.map(|tokens| tokens.access_token),
                        source: CredentialSource::StoredAccessToken {
                            generation: credentials.token_generation,
                        },
                    })
                }
            }
        }
    }

    // Auth Methods
    pub async fn login(
        &self,
        email: String,
        password: String,
        client_id: Uuid,
    ) -> Result<LoginResponse> {
        let credentials = LoginCredentials {
            email: Some(email),
            id: None,
            password,
            client_id,
        };

        let response: LoginResponse = self
            .encrypted_api_call("/login", "POST", Some(credentials))
            .await
            .map_err(map_passkey_2fa_required)?;

        // Store the tokens
        self.session_manager.set_tokens(
            response.access_token.clone(),
            Some(response.refresh_token.clone()),
        )?;

        Ok(response)
    }

    pub async fn login_with_id(
        &self,
        id: Uuid,
        password: String,
        client_id: Uuid,
    ) -> Result<LoginResponse> {
        let credentials = LoginCredentials {
            email: None,
            id: Some(id),
            password,
            client_id,
        };

        let response: LoginResponse = self
            .encrypted_api_call("/login", "POST", Some(credentials))
            .await
            .map_err(map_passkey_2fa_required)?;

        // Store the tokens
        self.session_manager.set_tokens(
            response.access_token.clone(),
            Some(response.refresh_token.clone()),
        )?;

        Ok(response)
    }

    pub async fn register(
        &self,
        email: String,
        password: String,
        client_id: Uuid,
        name: Option<String>,
    ) -> Result<LoginResponse> {
        let credentials = RegisterCredentials {
            email: Some(email),
            name,
            password,
            client_id,
        };

        let response: LoginResponse = self
            .encrypted_api_call("/register", "POST", Some(credentials))
            .await?;

        // Store the tokens
        self.session_manager.set_tokens(
            response.access_token.clone(),
            Some(response.refresh_token.clone()),
        )?;

        Ok(response)
    }

    pub async fn register_guest(&self, password: String, client_id: Uuid) -> Result<LoginResponse> {
        let credentials = RegisterCredentials {
            email: None,
            name: None,
            password,
            client_id,
        };

        let response: LoginResponse = self
            .encrypted_api_call("/register", "POST", Some(credentials))
            .await?;

        // Store the tokens
        self.session_manager.set_tokens(
            response.access_token.clone(),
            Some(response.refresh_token.clone()),
        )?;

        Ok(response)
    }

    /// Password step of the two-step sign-in (`POST /login/v2`).
    ///
    /// Accounts without passkeys are signed in immediately and their tokens
    /// installed, exactly like [`Self::login`]. Accounts with passkey
    /// two-factor enabled get a passkey challenge instead; complete it with
    /// [`Self::finish_passkey_login`] on the same Transport V2 session.
    ///
    /// The transport session is refreshed up front when less than six
    /// minutes of its lifetime remain, so the follow-up authenticator prompt
    /// cannot outlive the session that issued the challenge.
    pub async fn login_v2(
        &self,
        email: String,
        password: String,
        client_id: Uuid,
    ) -> Result<LoginV2Response> {
        let credentials = LoginCredentials {
            email: Some(email),
            id: None,
            password,
            client_id,
        };

        let attempt = self.session_manager.begin_login()?;
        let auth = ResolvedAuth {
            token: None,
            source: CredentialSource::Login(attempt),
        };
        let (response, session): (LoginV2Response, _) = self
            .json_request_with_session("/login/v2", "POST", Some(credentials), auth)
            .await?;

        if let LoginV2Response::Authenticated(login) = &response {
            self.install_credential_update(
                UserTokenCondition::Login(attempt),
                &session,
                Some(login.access_token.clone()),
                Some(login.refresh_token.clone()),
            )?;
        }

        Ok(response)
    }

    /// Finishes the two-step sign-in with the WebAuthn assertion the
    /// authenticator produced (`POST /login/v2/passkey/finish`), and installs
    /// the durable passkey session it issues.
    ///
    /// `credential` is the authenticator's assertion in the server's
    /// `PublicKeyCredential` JSON shape. The challenge only resolves on the
    /// transport session that issued it; if that session ended, this returns
    /// [`Error::PasskeyRestartRequired`] and the sign-in must start over
    /// with [`Self::login_v2`].
    pub async fn finish_passkey_login(
        &self,
        challenge_id: String,
        credential: serde_json::Value,
    ) -> Result<LoginResponse> {
        let request = PasskeyCeremonyFinishRequest {
            challenge_id: &challenge_id,
            credential: &credential,
        };
        let owner = self
            .ceremonies()?
            .get(&challenge_id)
            .ok_or(Error::PasskeyRestartRequired)?
            .owner;
        let CredentialSource::Login(attempt) = owner else {
            return Err(Error::PasskeyRestartRequired);
        };
        let auth = ResolvedAuth {
            token: None,
            source: CredentialSource::Login(attempt),
        };
        let (response, session): (LoginResponse, _) = self
            .json_request_with_session("/login/v2/passkey/finish", "POST", Some(request), auth)
            .await?;

        self.install_credential_update(
            UserTokenCondition::Login(attempt),
            &session,
            Some(response.access_token.clone()),
            Some(response.refresh_token.clone()),
        )?;

        Ok(response)
    }

    // OAuth Methods

    pub async fn initiate_github_auth(
        &self,
        client_id: Uuid,
        invite_code: Option<String>,
    ) -> Result<GithubAuthResponse> {
        let request = OAuthInitRequest {
            client_id,
            invite_code,
        };
        self.encrypted_api_call("/auth/github", "POST", Some(request))
            .await
    }

    pub async fn handle_github_callback(
        &self,
        code: String,
        state: String,
        invite_code: String,
    ) -> Result<LoginResponse> {
        let request = OAuthCallbackRequest {
            code,
            state,
            invite_code,
        };

        let response: LoginResponse = self
            .encrypted_api_call("/auth/github/callback", "POST", Some(request))
            .await?;

        self.session_manager.set_tokens(
            response.access_token.clone(),
            Some(response.refresh_token.clone()),
        )?;

        Ok(response)
    }

    pub async fn initiate_google_auth(
        &self,
        client_id: Uuid,
        invite_code: Option<String>,
    ) -> Result<GoogleAuthResponse> {
        let request = OAuthInitRequest {
            client_id,
            invite_code,
        };
        self.encrypted_api_call("/auth/google", "POST", Some(request))
            .await
    }

    pub async fn handle_google_callback(
        &self,
        code: String,
        state: String,
        invite_code: String,
    ) -> Result<LoginResponse> {
        let request = OAuthCallbackRequest {
            code,
            state,
            invite_code,
        };

        let response: LoginResponse = self
            .encrypted_api_call("/auth/google/callback", "POST", Some(request))
            .await?;

        self.session_manager.set_tokens(
            response.access_token.clone(),
            Some(response.refresh_token.clone()),
        )?;

        Ok(response)
    }

    pub async fn initiate_apple_auth(
        &self,
        client_id: Uuid,
        invite_code: Option<String>,
    ) -> Result<AppleAuthResponse> {
        let request = OAuthInitRequest {
            client_id,
            invite_code,
        };
        self.encrypted_api_call("/auth/apple", "POST", Some(request))
            .await
    }

    pub async fn handle_apple_callback(
        &self,
        code: String,
        state: String,
        invite_code: String,
    ) -> Result<LoginResponse> {
        let request = OAuthCallbackRequest {
            code,
            state,
            invite_code,
        };

        let response: LoginResponse = self
            .encrypted_api_call("/auth/apple/callback", "POST", Some(request))
            .await?;

        self.session_manager.set_tokens(
            response.access_token.clone(),
            Some(response.refresh_token.clone()),
        )?;

        Ok(response)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn handle_apple_native_sign_in(
        &self,
        user_identifier: String,
        identity_token: String,
        client_id: Uuid,
        email: Option<String>,
        given_name: Option<String>,
        family_name: Option<String>,
        nonce: Option<String>,
        invite_code: Option<String>,
    ) -> Result<LoginResponse> {
        let request = AppleNativeSignInRequest {
            user_identifier,
            identity_token,
            client_id,
            email,
            given_name,
            family_name,
            nonce,
            invite_code,
        };

        let response: LoginResponse = self
            .encrypted_api_call("/auth/apple/native", "POST", Some(request))
            .await?;

        self.session_manager.set_tokens(
            response.access_token.clone(),
            Some(response.refresh_token.clone()),
        )?;

        Ok(response)
    }

    async fn refresh_token_inner(&self, credentials: CredentialSnapshot) -> Result<bool> {
        if credentials.managed_host_signer.is_some() {
            self.refresh_managed_host_token_inner(credentials).await?;
            return Ok(true);
        }
        let refresh_token = credentials
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.refresh_token.clone())
            .ok_or_else(|| Error::Authentication("No refresh token available".to_string()))?;

        // Refresh is authorized by the resumption credential inside the
        // encrypted envelope. Its logical body is deliberately absent.
        let token_generation = credentials.token_generation;
        let auth = ResolvedAuth {
            token: Some(refresh_token),
            source: CredentialSource::StoredRefreshToken {
                generation: token_generation,
            },
        };
        let response = self.send_resumption_request("/refresh", auth, None).await?;
        let status = response.status();
        let body = collect_response_body(response.into_body()).await?;
        self.apply_authenticated_refresh_response(token_generation, status, &body)
    }

    /// Refresh a managed-host token pair using a proof-of-possession signature
    /// bound to a pre-allocated Transport V2 `(session_id, request_id)` and
    /// `CredentialKind::Resumption` (`POST /auth/managed-host/refresh`).
    pub async fn refresh_managed_host_token(&self) -> Result<ManagedHostRefreshResponse> {
        let result = {
            let _refresh_guard = self.refresh_lock.lock().await;
            self.refresh_managed_host_token_inner(self.session_manager.get_credential_snapshot()?)
                .await
        };
        if result.is_ok() {
            self.session_manager.drain_token_notifications();
        }
        result
    }

    async fn refresh_managed_host_token_inner(
        &self,
        credentials: CredentialSnapshot,
    ) -> Result<ManagedHostRefreshResponse> {
        let signer = credentials.managed_host_signer.ok_or_else(|| {
            Error::Authentication("No managed-host signer configured".to_string())
        })?;
        let refresh_token = Zeroizing::new(
            credentials
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.refresh_token.clone())
                .ok_or_else(|| Error::Authentication("No refresh token available".to_string()))?,
        );
        let token_generation = credentials.token_generation;

        validate_ed25519_point_strict(&signer.public_key_bytes(), "host_public_key")?;
        let host_public_key = signer.host_public_key_hex();

        let session = self.ensure_transport_session().await?;
        let prepared_request = session.prepare_request_id().map_err(transport_error)?;
        let session_id = session.encoded_id();
        let request_id = prepared_request.encoded();
        let pop_message = build_managed_host_refresh_pop_message(
            refresh_token.as_str(),
            &session_id,
            &request_id,
            &host_public_key,
        )?;
        let signature = signer.sign_pop_hex(&pop_message)?;
        drop(pop_message);

        let sealed = {
            let current = self.transport_session.read().map_err(|_| {
                Error::Session("Transport V2 session state is unavailable".to_string())
            })?;
            let current = current.as_ref().ok_or_else(|| {
                Error::Session("Transport V2 session is no longer current".to_string())
            })?;
            if current.is_expired() || !Arc::ptr_eq(current, &session) {
                return Err(Error::Session(
                    "Transport V2 session is no longer current".to_string(),
                ));
            }
            self.session_manager.admit_if_credential_is_current(
                Some(CredentialFence::ManagedHostRefreshToken {
                    generation: token_generation,
                    value: refresh_token.as_str(),
                    host_public_key: &host_public_key,
                }),
                || {
                    let mut headers = vec![LogicalHeader::new(
                        header::CONTENT_TYPE.as_str().to_string(),
                        "application/json".to_string(),
                    )
                    .map_err(transport_error)?];
                    if let Some(client_app) = self.client_app {
                        headers.push(
                            LogicalHeader::new(
                                "x-maple-client-app".to_string(),
                                client_app.as_str().to_string(),
                            )
                            .map_err(transport_error)?,
                        );
                    }
                    let credential =
                        Credential::new(CredentialKind::Resumption, refresh_token.to_string())
                            .map_err(transport_error)?;
                    let body = Bytes::from(serde_json::to_vec(&ManagedHostRefreshRequest {
                        signature,
                        proof_algorithm: signer.proof_algorithm(),
                    })?);
                    let request = LogicalRequest::new(
                        Some(credential),
                        None,
                        http::Method::POST,
                        "/auth/managed-host/refresh".to_string(),
                        headers,
                        Some(body),
                    )
                    .map_err(transport_error)?;
                    self.transport_v2
                        .seal_with_id(&session, prepared_request, request)
                        .map_err(transport_error)
                },
            )?
        };
        drop(refresh_token);

        let events = match self.transport_v2.send_sealed(sealed).await {
            Ok(events) => events,
            Err(error) => {
                if should_retire_transport_session(&error) {
                    self.clear_transport_session_if(&session)?;
                }
                return Err(transport_error(error));
            }
        };
        let response =
            response_from_events(events, Some((Arc::clone(&self.transport_session), session)))
                .await?;
        let status = response.status();
        let body = collect_response_body(response.into_body()).await?;
        if !status.is_success() {
            if matches!(status.as_u16(), 401 | 403) {
                self.session_manager
                    .clear_rejected_refresh_if_generation(token_generation)?;
            }
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        let mut response: ManagedHostRefreshResponse = serde_json::from_slice(&body)?;
        if !self.session_manager.set_tokens_if_generation_deferred(
            token_generation,
            response.access_token.clone(),
            Some(response.refresh_token.clone()),
        )? {
            response.access_token.zeroize();
            response.refresh_token.zeroize();
            return Err(Error::Authentication(
                "Managed-host credentials changed during refresh".to_string(),
            ));
        }
        Ok(response)
    }

    fn apply_authenticated_refresh_response(
        &self,
        expected_token_generation: u64,
        status: http::StatusCode,
        body: &[u8],
    ) -> Result<bool> {
        if !status.is_success() {
            if matches!(status.as_u16(), 401 | 403) {
                self.session_manager
                    .clear_rejected_refresh_if_generation(expected_token_generation)?;
            }
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(body).into_owned(),
            });
        }
        let response: RefreshResponse = serde_json::from_slice(body)?;

        // A synchronous set_tokens or a logout/clear may have replaced these
        // credentials while the HTTP refresh was in flight. Drop this stale
        // response instead of reinstalling credentials the caller superseded.
        self.session_manager.set_tokens_if_generation_deferred(
            expected_token_generation,
            response.access_token,
            Some(response.refresh_token),
        )
    }

    pub async fn refresh_token(&self) -> Result<()> {
        let result = {
            let _refresh_guard = self.refresh_lock.lock().await;
            self.refresh_token_inner(self.session_manager.get_credential_snapshot()?)
                .await
                .map(|_| ())
        };
        if result.is_ok() {
            self.session_manager.drain_token_notifications();
        }
        result
    }

    async fn logout_inner(&self, push_device_id: Option<Uuid>) -> Result<()> {
        // Serialize logout with refresh so an internal token rotation cannot
        // race the clear. Application-supplied credentials remain lock-free
        // and win through the generation check below.
        let _refresh_guard = self.refresh_lock.lock().await;
        let credentials = self.session_manager.get_credential_snapshot()?;
        if credentials.managed_host_signer.is_some() {
            return self.logout_managed_host_inner(credentials).await;
        }
        let refresh_token = credentials
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.refresh_token.clone())
            .ok_or_else(|| Error::Authentication("No refresh token available".to_string()))?;

        let request = LogoutRequest {
            refresh_token: refresh_token.clone(),
            push_device_id,
        };
        let body = Bytes::from(serde_json::to_vec(&request)?);
        let auth = ResolvedAuth {
            token: Some(refresh_token),
            source: CredentialSource::StoredRefreshToken {
                generation: credentials.token_generation,
            },
        };
        let response = self
            .send_resumption_request("/logout", auth, Some(body))
            .await?;
        let status = response.status();
        let body = collect_response_body(response.into_body()).await?;
        if !status.is_success() {
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&body).into_owned(),
            });
        }

        // Do not clear credentials installed by the application while the
        // logout request was in flight (for example, a rapid account switch).
        self.session_manager
            .clear_all_if_generation(credentials.generation)?;

        Ok(())
    }

    async fn logout_managed_host_inner(&self, credentials: CredentialSnapshot) -> Result<()> {
        let generation = credentials.generation;
        let outcome = self.send_managed_host_logout(credentials).await;
        // Always clear local managed-host tokens and signer (unless superseded
        // by a concurrent credential change) so a managed host is never stuck
        // holding dead or revoked credentials.
        self.session_manager.clear_all_if_generation(generation)?;
        match outcome {
            Ok(()) => Ok(()),
            Err(Error::Api { status: 401, .. }) => Ok(()),
            Err(err) => Err(err),
        }
    }

    async fn send_managed_host_logout(&self, credentials: CredentialSnapshot) -> Result<()> {
        let signer = credentials.managed_host_signer.ok_or_else(|| {
            Error::Authentication("No managed-host signer configured".to_string())
        })?;
        let refresh_token = Zeroizing::new(
            credentials
                .tokens
                .as_ref()
                .and_then(|tokens| tokens.refresh_token.clone())
                .ok_or_else(|| Error::Authentication("No refresh token available".to_string()))?,
        );
        let token_generation = credentials.token_generation;

        validate_ed25519_point_strict(&signer.public_key_bytes(), "host_public_key")?;
        let host_public_key = signer.host_public_key_hex();

        let session = self.ensure_transport_session().await?;
        let prepared_request = session.prepare_request_id().map_err(transport_error)?;
        let session_id = session.encoded_id();
        let request_id = prepared_request.encoded();
        let pop_message = build_managed_host_logout_pop_message(
            refresh_token.as_str(),
            &session_id,
            &request_id,
            &host_public_key,
        )?;
        let signature = signer.sign_pop_hex(&pop_message)?;
        drop(pop_message);

        let sealed = {
            let current = self.transport_session.read().map_err(|_| {
                Error::Session("Transport V2 session state is unavailable".to_string())
            })?;
            let current = current.as_ref().ok_or_else(|| {
                Error::Session("Transport V2 session is no longer current".to_string())
            })?;
            if current.is_expired() || !Arc::ptr_eq(current, &session) {
                return Err(Error::Session(
                    "Transport V2 session is no longer current".to_string(),
                ));
            }
            self.session_manager.admit_if_credential_is_current(
                Some(CredentialFence::ManagedHostRefreshToken {
                    generation: token_generation,
                    value: refresh_token.as_str(),
                    host_public_key: &host_public_key,
                }),
                || {
                    let mut headers = vec![LogicalHeader::new(
                        header::CONTENT_TYPE.as_str().to_string(),
                        "application/json".to_string(),
                    )
                    .map_err(transport_error)?];
                    if let Some(client_app) = self.client_app {
                        headers.push(
                            LogicalHeader::new(
                                "x-maple-client-app".to_string(),
                                client_app.as_str().to_string(),
                            )
                            .map_err(transport_error)?,
                        );
                    }
                    let credential =
                        Credential::new(CredentialKind::Resumption, refresh_token.to_string())
                            .map_err(transport_error)?;
                    let body = Bytes::from(serde_json::to_vec(&ManagedHostLogoutRequest {
                        signature,
                        proof_algorithm: signer.proof_algorithm(),
                    })?);
                    let request = LogicalRequest::new(
                        Some(credential),
                        None,
                        http::Method::POST,
                        "/auth/managed-host/logout".to_string(),
                        headers,
                        Some(body),
                    )
                    .map_err(transport_error)?;
                    self.transport_v2
                        .seal_with_id(&session, prepared_request, request)
                        .map_err(transport_error)
                },
            )?
        };
        drop(refresh_token);

        let events = match self.transport_v2.send_sealed(sealed).await {
            Ok(events) => events,
            Err(error) => {
                if should_retire_transport_session(&error) {
                    self.clear_transport_session_if(&session)?;
                }
                return Err(transport_error(error));
            }
        };
        let response =
            response_from_events(events, Some((Arc::clone(&self.transport_session), session)))
                .await?;
        let status = response.status();
        let body = collect_response_body(response.into_body()).await?;
        if !status.is_success() {
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        let _: ManagedHostLogoutResponse = serde_json::from_slice(&body)?;
        Ok(())
    }

    pub async fn logout(&self) -> Result<()> {
        self.logout_inner(None).await
    }

    pub async fn logout_with_push_device_id(&self, push_device_id: Uuid) -> Result<()> {
        self.logout_inner(Some(push_device_id)).await
    }

    /// Clear locally stored JWT tokens and any active managed-host PoP signer
    /// without contacting the server.
    ///
    /// Serializes with in-flight token refreshes so a pending refresh cannot
    /// race the clear. Preserves any configured API key and the
    /// identity-neutral Transport V2 session.
    pub async fn clear_tokens(&self) -> Result<()> {
        let _refresh_guard = self.refresh_lock.lock().await;
        self.session_manager.clear_tokens()
    }

    pub fn get_access_token(&self) -> Result<Option<String>> {
        self.session_manager.get_access_token()
    }

    /// Return one coherent snapshot of the current JWT token pair.
    ///
    /// Prefer this over separate access- and refresh-token reads when the pair
    /// will be persisted or copied into another client: an automatic refresh
    /// can replace both values between two independent lock acquisitions.
    pub fn get_tokens(&self) -> Result<Option<TokenPair>> {
        self.session_manager.get_tokens()
    }

    pub fn get_refresh_token(&self) -> Result<Option<String>> {
        self.session_manager.get_refresh_token()
    }

    pub fn set_tokens(&self, access_token: String, refresh_token: Option<String>) -> Result<()> {
        self.session_manager.set_tokens(access_token, refresh_token)
    }

    /// Install a persisted managed-host token pair together with its Ed25519
    /// PoP signer so proactive and explicit token refreshes use
    /// `POST /auth/managed-host/refresh`.
    pub fn set_managed_host_tokens(
        &self,
        access_token: String,
        refresh_token: Option<String>,
        signer: Arc<dyn ManagedHostPoPSigner>,
    ) -> Result<()> {
        validate_ed25519_point_strict(&signer.public_key_bytes(), "host_public_key")?;
        self.session_manager
            .set_managed_host_tokens(access_token, refresh_token, signer)
    }

    /// Returns `true` when this client currently holds a managed-host session.
    pub fn is_managed_host_session(&self) -> Result<bool> {
        self.session_manager.is_managed_host_session()
    }

    /// Returns the active managed-host Ed25519 public key (64-char lowercase
    /// hex), if this client is in managed-host mode.
    pub fn managed_host_public_key(&self) -> Result<Option<String>> {
        self.session_manager.managed_host_public_key()
    }

    /// Mint a 5-minute single-use managed-host handoff grant for a guest VM
    /// (`POST /auth/managed-host/grant`, controller user session only).
    pub async fn create_managed_host_grant(
        &self,
        request: ManagedHostGrantRequest,
    ) -> Result<ManagedHostGrantResponse> {
        request.validate()?;
        self.authenticated_api_call("/auth/managed-host/grant", "POST", Some(request))
            .await
    }

    /// List managed-host grants belonging to the authenticated user
    /// (`GET /v1/managed-hosts`, controller user session only).
    pub async fn list_managed_hosts(&self) -> Result<ManagedHostListResponse> {
        self.authenticated_api_call("/v1/managed-hosts", "GET", None::<()>)
            .await
    }

    /// Revoke a managed-host grant and its active relay lease
    /// (`POST /v1/managed-hosts/:session_id/revoke`, controller user session only).
    pub async fn revoke_managed_host(&self, session_id: Uuid) -> Result<RevokeManagedHostResponse> {
        self.authenticated_api_call(
            &format!("/v1/managed-hosts/{}/revoke", session_id),
            "POST",
            None::<()>,
        )
        .await
    }

    /// List all durable user and managed-host sessions for the authenticated user
    /// (`GET /v1/sessions`, controller user session only).
    pub async fn list_sessions(&self) -> Result<SessionListResponse> {
        self.authenticated_api_call("/v1/sessions", "GET", None::<()>)
            .await
    }

    /// Revoke a single user or managed-host session by ID
    /// (`POST /v1/sessions/:session_id/revoke`, controller user session only).
    pub async fn revoke_session(&self, session_id: Uuid) -> Result<RevokeSessionResponse> {
        self.authenticated_api_call(
            &format!("/v1/sessions/{}/revoke", session_id),
            "POST",
            None::<()>,
        )
        .await
    }

    /// Revoke all other active user sessions (preserving the caller's current
    /// session), and optionally all active managed-host grants as well
    /// (`POST /v1/sessions/revoke-others`, controller user session only).
    pub async fn revoke_other_sessions(
        &self,
        include_managed_hosts: bool,
    ) -> Result<RevokeOtherSessionsResponse> {
        self.authenticated_api_call(
            "/v1/sessions/revoke-others",
            "POST",
            Some(RevokeOtherSessionsRequest {
                include_managed_hosts,
            }),
        )
        .await
    }

    // User Profile API
    pub async fn get_user(&self) -> Result<UserResponse> {
        self.authenticated_api_call("/protected/user", "GET", None::<()>)
            .await
    }

    pub async fn register_remote_device(
        &self,
        request: crate::remote::RegisterRemoteDevice,
    ) -> Result<crate::remote::RemoteDevice> {
        self.authenticated_api_call("/v1/remote/devices", "POST", Some(request))
            .await
    }

    pub async fn list_remote_devices(&self) -> Result<crate::remote::RemoteDeviceList> {
        self.authenticated_api_call("/v1/remote/devices", "GET", None::<()>)
            .await
    }

    pub async fn request_remote_admission(
        &self,
        request: crate::remote::RemoteAdmissionRequest,
    ) -> Result<crate::remote::RemoteAdmission> {
        self.authenticated_api_call("/v1/remote/admissions", "POST", Some(request))
            .await
    }

    pub async fn check_remote_admission(
        &self,
        request: crate::remote::CheckRemoteAdmission,
    ) -> Result<crate::remote::RemoteAdmissionCheck> {
        self.authenticated_api_call("/v1/remote/admissions/check", "POST", Some(request))
            .await
    }

    pub async fn register_push_device(
        &self,
        request: RegisterPushDeviceRequest,
    ) -> Result<PushDevice> {
        self.authenticated_api_call("/v1/push/devices", "POST", Some(request))
            .await
    }

    pub async fn list_push_devices(&self) -> Result<PushDeviceListResponse> {
        self.authenticated_api_call("/v1/push/devices", "GET", None::<()>)
            .await
    }

    pub async fn revoke_push_device(&self, id: Uuid) -> Result<DeletedPushDeviceResponse> {
        self.authenticated_api_call(&format!("/v1/push/devices/{}", id), "DELETE", None::<()>)
            .await
    }

    // API Key Management
    pub async fn create_api_key(&self, name: String) -> Result<ApiKeyCreateResponse> {
        let request = ApiKeyCreateRequest { name };
        self.authenticated_api_call("/protected/api-keys", "POST", Some(request))
            .await
    }

    pub async fn list_api_keys(&self) -> Result<Vec<ApiKey>> {
        self.list_api_keys_filtered(false).await
    }

    pub async fn list_api_keys_with_revoked(&self) -> Result<Vec<ApiKey>> {
        self.list_api_keys_filtered(true).await
    }

    async fn list_api_keys_filtered(&self, include_revoked: bool) -> Result<Vec<ApiKey>> {
        let path = if include_revoked {
            "/protected/api-keys?include_revoked=true"
        } else {
            "/protected/api-keys"
        };
        let response: ApiKeyListResponse =
            self.authenticated_api_call(path, "GET", None::<()>).await?;

        // Sort by created_at descending (newest first)
        let mut keys = response.keys;
        keys.sort_by_key(|key| std::cmp::Reverse(key.created_at));

        Ok(keys)
    }

    pub async fn delete_api_key(&self, name: &str) -> Result<()> {
        // URL-encode the name to handle special characters
        let encoded_name = utf8_percent_encode(name, NON_ALPHANUMERIC).to_string();
        let url = format!("/protected/api-keys/{}", encoded_name);
        let _: serde_json::Value = self
            .authenticated_api_call(&url, "DELETE", None::<()>)
            .await?;
        Ok(())
    }

    // Third Party Token API
    pub async fn generate_third_party_token(
        &self,
        audience: Option<String>,
    ) -> Result<ThirdPartyTokenResponse> {
        let request = ThirdPartyTokenRequest { audience };
        self.authenticated_api_call("/protected/third_party_token", "POST", Some(request))
            .await
    }

    // Account Management APIs

    /// Changes the password for the currently authenticated user
    pub async fn change_password(
        &self,
        current_password: String,
        new_password: String,
    ) -> Result<()> {
        let request = ChangePasswordRequest {
            current_password,
            new_password,
        };
        let (auth, expected) = self.credential_update_auth(None).await?;
        self.update_password(request, auth, expected).await
    }

    /// Changes the password using a single-use step-up token from
    /// [`Self::finish_passkey_step_up`] with the `change_password` action
    /// instead of the current password, as required on a passkey two-factor
    /// account. The new tokens the server issues for the calling session are
    /// installed.
    pub async fn change_password_with_step_up(
        &self,
        step_up_token: String,
        new_password: String,
    ) -> Result<()> {
        let request = StepUpChangePasswordRequest {
            step_up_token: &step_up_token,
            new_password: &new_password,
        };
        let (auth, expected) = self
            .step_up_auth(&step_up_token, PasskeyStepUpAction::ChangePassword)
            .await?;
        self.update_password(request, auth, expected).await
    }

    async fn update_password(
        &self,
        request: impl Serialize,
        auth: ResolvedAuth,
        expected: CredentialVersion,
    ) -> Result<()> {
        let step_up = matches!(auth.source, CredentialSource::StepUp { .. });
        let (update, session): (CredentialUpdate<CredentialUpdateResponse>, _) = self
            .json_request_with_session("/protected/change_password", "POST", Some(request), auth)
            .await
            .map_err(map_passkey_2fa_required)?;
        let response = update.response;
        self.install_credential_update(
            UserTokenCondition::Replacement {
                expected,
                user_id: update.user_id,
            },
            &session,
            response.access_token,
            response.refresh_token,
        )
        .map_err(|error| match error {
            Error::PasskeyRestartRequired if !step_up => {
                Error::Session("Transport changed during password change".into())
            }
            other => other,
        })
    }

    /// Requests a password reset for the given email
    /// Note: This does not require authentication but still uses encryption
    pub async fn request_password_reset(
        &self,
        email: String,
        hashed_secret: String,
        client_id: Uuid,
    ) -> Result<()> {
        let request = PasswordResetRequest {
            email,
            hashed_secret,
            client_id,
        };
        let _: serde_json::Value = self
            .encrypted_api_call("/password-reset/request", "POST", Some(request))
            .await?;
        Ok(())
    }

    /// Confirms a password reset with the code from email
    /// Note: This does not require authentication but still uses encryption
    ///
    /// This legacy reset is always destructive: the account receives a fresh
    /// seed and loses its encrypted data. Use
    /// [`get_password_reset_options`](Self::get_password_reset_options) and
    /// [`complete_password_reset`](Self::complete_password_reset) to offer a
    /// seed-preserving reset when a recovery code is enrolled.
    pub async fn confirm_password_reset(
        &self,
        email: String,
        alphanumeric_code: String,
        plaintext_secret: String,
        new_password: String,
        client_id: Uuid,
    ) -> Result<()> {
        let request = PasswordResetConfirmRequest {
            email,
            alphanumeric_code,
            plaintext_secret,
            new_password,
            client_id,
        };
        let _: serde_json::Value = self
            .encrypted_api_call("/password-reset/confirm", "POST", Some(request))
            .await?;
        Ok(())
    }

    /// Reports which completions a pending password reset supports.
    ///
    /// The server verifies the emailed code and client secret before revealing
    /// whether the account has an enrolled recovery code, and does not consume
    /// the reset request. Every proof failure returns the same generic error.
    pub async fn get_password_reset_options(
        &self,
        email: String,
        alphanumeric_code: String,
        plaintext_secret: String,
        client_id: Uuid,
    ) -> Result<PasswordResetOptions> {
        let request = PasswordResetOptionsRequest {
            proof: PasswordResetProof {
                email,
                alphanumeric_code,
                plaintext_secret,
                client_id,
            },
        };
        self.encrypted_api_call("/password-reset/v2/options", "POST", Some(request))
            .await
    }

    /// Completes a password reset. A reset that yields a password-only account
    /// signs the user in with the new password. A reset of a passkey-protected
    /// account (a preserving reset that kept the passkeys, or a
    /// [`PasswordResetCompletion::RecoverPasskeys`] reset) issues no tokens;
    /// every session was revoked server-side, so the local sign-in is cleared
    /// as well when it belongs to the reset account and the user signs in
    /// again with the new password. A different account or a newer sign-in
    /// stays signed in.
    ///
    /// Pass the `options` from
    /// [`get_password_reset_options`](Self::get_password_reset_options) so a
    /// reset of a passkey account goes out in one request. Without them, or
    /// when a passkey was enrolled after they were read, the server refuses
    /// the tokenless completion without spending the proof, and the reset is
    /// retried once if the local sign-in is unchanged. Otherwise it fails with
    /// [`Error::Authentication`] and the proof stays usable.
    ///
    /// A [`PasswordResetCompletion::Preserve`] completion with a well-formed
    /// but wrong recovery code consumes the reset request, so the user must
    /// request a new reset email before trying again. A malformed code leaves
    /// the request active. The server returns the same generic error for every
    /// rejection.
    #[allow(clippy::too_many_arguments)]
    pub async fn complete_password_reset(
        &self,
        email: String,
        alphanumeric_code: String,
        plaintext_secret: String,
        new_password: String,
        client_id: Uuid,
        mode: PasswordResetCompletion,
        options: Option<&PasswordResetOptions>,
    ) -> Result<CompletePasswordResetResponse> {
        const ENDPOINT: &str = "/password-reset/v2/complete";
        // Servers predating passkey two-factor reject unknown fields, so the
        // flag is sent only when a tokenless outcome is expected.
        let expects_tokenless = options.is_some_and(|options| options.passkeys_enrolled)
            || matches!(mode, PasswordResetCompletion::RecoverPasskeys { .. });
        let mut request = CompletePasswordResetRequest {
            proof: PasswordResetProof {
                email,
                alphanumeric_code,
                plaintext_secret,
                client_id,
            },
            new_password,
            mode,
            allow_tokenless_completion: expects_tokenless,
        };
        // The sign-in this reset started from: its outcome may replace or
        // clear only that session.
        let started = self.session_manager.get_credential_snapshot()?.version();
        let mut response: CompletePasswordResetResponse = match self
            .encrypted_api_call(ENDPOINT, "POST", Some(&request))
            .await
        {
            Err(error) if !expects_tokenless && is_passkey_reset_upgrade_required(&error) => {
                // The proof is still unspent. Spend it only for the sign-in
                // this reset started from; the fence refuses to send otherwise.
                request.allow_tokenless_completion = true;
                let auth = ResolvedAuth {
                    token: None,
                    source: CredentialSource::Login(started),
                };
                self.json_request(ENDPOINT, "POST", Some(&request), auth)
                    .await?
            }
            response => response?,
        };

        let applied = match (
            response.access_token.clone(),
            response.refresh_token.clone(),
        ) {
            (Some(access_token), Some(refresh_token)) => {
                let installed = self.session_manager.set_user_tokens_if_current_deferred(
                    UserTokenCondition::Replacement {
                        expected: started,
                        user_id: response.user_id,
                    },
                    access_token,
                    Some(refresh_token),
                )?;
                if installed {
                    self.session_manager.drain_token_notifications();
                }
                installed
            }
            (None, None) => {
                if let Some(user_id) = response.user_id {
                    self.session_manager
                        .clear_session_if_owned_by(started, user_id)?;
                }
                true
            }
            (Some(_), None) | (None, Some(_)) => {
                response.access_token.zeroize();
                response.refresh_token.zeroize();
                return Err(Error::InvalidResponse(
                    "Password reset returned an incomplete token pair".to_string(),
                ));
            }
        };
        if !applied {
            response.access_token.zeroize();
            response.refresh_token.zeroize();
            return Err(Error::Authentication(
                "Authentication changed during password reset; the new password is set".to_string(),
            ));
        }

        Ok(response)
    }

    /// Fetches the recovery-code enrollment status for the signed-in user.
    pub async fn get_recovery_code_status(&self) -> Result<RecoveryCodeStatus> {
        self.authenticated_api_call("/protected/recovery-code", "GET", None::<()>)
            .await
    }

    /// Enrolls a recovery code that can preserve encrypted data across a
    /// password reset. Only email-and-password accounts can enroll, and the
    /// server returns the code only once. Fails with status 409 when a code is
    /// already enrolled.
    pub async fn enroll_recovery_code(
        &self,
        current_password: String,
    ) -> Result<RecoveryCodeResponse> {
        let request = RecoveryCodePasswordRequest { current_password };
        self.authenticated_api_call("/protected/recovery-code/enroll", "POST", Some(request))
            .await
            .map_err(map_passkey_2fa_required)
    }

    /// Enrolls a recovery code using a single-use step-up token from
    /// [`Self::finish_passkey_step_up`] with the `recovery_enroll` action
    /// instead of the current password, as required on a passkey two-factor
    /// account.
    pub async fn enroll_recovery_code_with_step_up(
        &self,
        step_up_token: String,
    ) -> Result<RecoveryCodeResponse> {
        self.recovery_code_step_up(
            "/protected/recovery-code/enroll",
            "POST",
            PasskeyStepUpAction::RecoveryEnroll,
            &step_up_token,
        )
        .await
    }

    /// Replaces the enrolled recovery code; the previous code stops working.
    /// The server returns the replacement code only once.
    pub async fn rotate_recovery_code(
        &self,
        current_password: String,
    ) -> Result<RecoveryCodeResponse> {
        let request = RecoveryCodePasswordRequest { current_password };
        self.authenticated_api_call("/protected/recovery-code/rotate", "POST", Some(request))
            .await
            .map_err(map_passkey_2fa_required)
    }

    /// Replaces the enrolled recovery code using a single-use step-up token
    /// from [`Self::finish_passkey_step_up`] with the `recovery_rotate`
    /// action instead of the current password, as required on a passkey
    /// two-factor account.
    pub async fn rotate_recovery_code_with_step_up(
        &self,
        step_up_token: String,
    ) -> Result<RecoveryCodeResponse> {
        self.recovery_code_step_up(
            "/protected/recovery-code/rotate",
            "POST",
            PasskeyStepUpAction::RecoveryRotate,
            &step_up_token,
        )
        .await
    }

    /// Removes the enrolled recovery code, so later password resets are
    /// destructive. Succeeds when no code is enrolled.
    pub async fn disable_recovery_code(&self, current_password: String) -> Result<()> {
        let request = RecoveryCodePasswordRequest { current_password };
        let _: serde_json::Value = self
            .authenticated_api_call("/protected/recovery-code", "DELETE", Some(request))
            .await
            .map_err(map_passkey_2fa_required)?;
        Ok(())
    }

    /// Removes the enrolled recovery code using a single-use step-up token
    /// from [`Self::finish_passkey_step_up`] with the `recovery_disable`
    /// action instead of the current password, as required on a passkey
    /// two-factor account.
    pub async fn disable_recovery_code_with_step_up(&self, step_up_token: String) -> Result<()> {
        let _: serde_json::Value = self
            .recovery_code_step_up(
                "/protected/recovery-code",
                "DELETE",
                PasskeyStepUpAction::RecoveryDisable,
                &step_up_token,
            )
            .await?;
        Ok(())
    }

    async fn recovery_code_step_up<T: DeserializeOwned>(
        &self,
        endpoint: &str,
        method: &str,
        action: PasskeyStepUpAction,
        step_up_token: &str,
    ) -> Result<T> {
        let (auth, _) = self.step_up_auth(step_up_token, action).await?;
        let request = PasskeyStepUpTokenRequest { step_up_token };
        self.json_request(endpoint, method, Some(request), auth)
            .await
            .map_err(map_passkey_2fa_required)
    }

    // Passkey Two-Factor APIs

    /// Lists the passkeys enrolled on the signed-in account.
    pub async fn list_passkeys(&self) -> Result<PasskeyListResponse> {
        self.authenticated_api_call("/protected/passkeys", "GET", None::<()>)
            .await
    }

    /// Starts a step-up ceremony for a sensitive action on a passkey
    /// two-factor account (`POST /protected/passkeys/step-up/start`).
    ///
    /// The current password confirms the signed-in user; the returned
    /// challenge is bound to this transport session and to `action`, and
    /// completes with [`Self::finish_passkey_step_up`]. A `register_passkey`
    /// step-up budgets enough session lifetime for the follow-on
    /// registration, because the grant it returns is only valid on the
    /// transport session that issued it.
    pub async fn start_passkey_step_up(
        &self,
        action: PasskeyStepUpAction,
        current_password: String,
    ) -> Result<PasskeyChallenge> {
        let request = PasskeyStepUpStartRequest {
            action: &action,
            current_password: &current_password,
        };
        self.authenticated_api_call("/protected/passkeys/step-up/start", "POST", Some(request))
            .await
    }

    /// Finishes a step-up ceremony with the WebAuthn assertion the
    /// authenticator produced (`POST /protected/passkeys/step-up/finish`),
    /// yielding a single-use grant scoped to the ceremony's action. Spend it
    /// on this client while the same sign-in and transport session are active.
    /// Refreshing the same session preserves approval. Once sent, a spend
    /// requires a fresh approval even if the response was lost.
    ///
    /// The challenge only resolves on the transport session that issued it;
    /// if that session ended, this returns [`Error::PasskeyRestartRequired`]
    /// and the ceremony must start over.
    pub async fn finish_passkey_step_up(
        &self,
        challenge_id: String,
        credential: serde_json::Value,
    ) -> Result<PasskeyStepUpResult> {
        self.assert_passkey_finish_session(&challenge_id)?;
        let request = PasskeyCeremonyFinishRequest {
            challenge_id: &challenge_id,
            credential: &credential,
        };
        let (auth, version) = self.credential_update_auth(None).await?;
        // Start the local lifetime before sending so response delays count against it.
        let issued_at = Instant::now();
        let (result, session): (PasskeyStepUpResult, _) = self
            .json_request_with_session(
                "/protected/passkeys/step-up/finish",
                "POST",
                Some(request),
                auth,
            )
            .await?;
        let grant = StepUpGrant {
            token_hash: Sha256::digest(&result.step_up_token).into(),
            action: result.action,
            version,
            session_id: Uuid::from_bytes(session.id_bytes()),
            issued_at,
            lifetime: Duration::from_secs(result.expires_in_seconds),
        };
        self.with_current_transport(&session, || {
            self.session_manager.admit_if_credential_is_current(
                Some(CredentialFence::Registration(version)),
                || {
                    self.ceremonies()?.remember_grant(grant);
                    Ok(())
                },
            )
        })?;
        Ok(result)
    }

    /// Starts enrolling a passkey (`POST /protected/passkeys/register/start`).
    ///
    /// - First passkey: [`PasskeyRegistrationAuthorization::CurrentPassword`]
    ///   confirms the signed-in user.
    /// - Additional passkeys on a two-factor account:
    ///   [`PasskeyRegistrationAuthorization::StepUpToken`] from a completed
    ///   `register_passkey` step-up authorizes the enrollment instead.
    pub async fn start_passkey_registration(
        &self,
        authorization: PasskeyRegistrationAuthorization,
        label: String,
    ) -> Result<PasskeyChallenge> {
        let (current_password, step_up_token) = match authorization {
            PasskeyRegistrationAuthorization::CurrentPassword(current_password) => {
                (Some(current_password), None)
            }
            PasskeyRegistrationAuthorization::StepUpToken(step_up_token) => {
                (None, Some(step_up_token))
            }
        };
        let request = PasskeyRegisterStartRequest {
            current_password: current_password.as_deref(),
            step_up_token: step_up_token.as_deref(),
            label: &label,
        };
        let (auth, _) = match step_up_token.as_deref() {
            Some(token) => {
                self.step_up_auth(token, PasskeyStepUpAction::RegisterPasskey)
                    .await?
            }
            None => self.credential_update_auth(None).await?,
        };
        self.json_request(
            "/protected/passkeys/register/start",
            "POST",
            Some(request),
            auth,
        )
        .await
    }

    /// Finishes enrollment with the WebAuthn attestation the authenticator
    /// produced (`POST /protected/passkeys/register/finish`).
    ///
    /// Enrolling the first passkey signs out every other session and issues
    /// fresh credentials for this one, which are installed; additional
    /// enrollments keep the current session. The challenge only resolves on
    /// the transport session that issued it; if that session ended, this
    /// returns [`Error::PasskeyRestartRequired`] and the enrollment must
    /// start over.
    pub async fn finish_passkey_registration(
        &self,
        challenge_id: String,
        credential: serde_json::Value,
    ) -> Result<PasskeyRegistrationResult> {
        let request = PasskeyCeremonyFinishRequest {
            challenge_id: &challenge_id,
            credential: &credential,
        };
        let (auth, expected) = self.credential_update_auth(Some(&challenge_id)).await?;
        let (update, session): (CredentialUpdate<PasskeyRegistrationResult>, _) = self
            .json_request_with_session(
                "/protected/passkeys/register/finish",
                "POST",
                Some(request),
                auth,
            )
            .await?;
        let response = update.response;
        self.install_credential_update(
            UserTokenCondition::Replacement {
                expected,
                user_id: update.user_id,
            },
            &session,
            response.access_token.clone(),
            response.refresh_token.clone(),
        )?;
        Ok(response)
    }

    /// Renames an enrolled passkey (`PATCH /protected/passkeys/:id`).
    pub async fn rename_passkey(&self, passkey_id: Uuid, label: String) -> Result<PasskeyMetadata> {
        #[derive(Deserialize)]
        struct RenamedPasskey {
            passkey: PasskeyMetadata,
        }
        let request = PasskeyLabelRequest { label: &label };
        let response: RenamedPasskey = self
            .authenticated_api_call(
                &format!("/protected/passkeys/{passkey_id}"),
                "PATCH",
                Some(request),
            )
            .await?;
        Ok(response.passkey)
    }

    /// Deletes a passkey (`DELETE /protected/passkeys/:id`), authorized by a
    /// single-use step-up token from [`Self::finish_passkey_step_up`] with
    /// the `delete_passkey` action.
    ///
    /// Deleting the last passkey turns the account back into a password-only
    /// account; the server re-issues credentials for the calling session,
    /// which are installed. Deleting the key this session signed in with
    /// signs this client out.
    ///
    /// When [`PasskeyDeleteResult::current_session_revoked`] is `true` and no
    /// replacement was issued, the stored session is cleared without calling
    /// the `on_tokens_updated` callback, as with logout and a tokenless
    /// password reset. A host that persists tokens should delete its saved
    /// copy.
    pub async fn delete_passkey(
        &self,
        passkey_id: Uuid,
        step_up_token: String,
    ) -> Result<PasskeyDeleteResult> {
        let request = PasskeyStepUpTokenRequest {
            step_up_token: &step_up_token,
        };
        let (auth, expected) = self
            .step_up_auth(&step_up_token, PasskeyStepUpAction::DeletePasskey)
            .await?;
        let (update, session): (CredentialUpdate<PasskeyDeleteResponse>, _) = self
            .json_request_with_session(
                &format!("/protected/passkeys/{passkey_id}"),
                "DELETE",
                Some(request),
                auth,
            )
            .await?;
        let response = update.response;
        let current_session_revoked = response.current_session_revoked.unwrap_or(true);
        if response.access_token.is_none() && response.refresh_token.is_none() {
            if current_session_revoked {
                // Still this sign-in, even after a refresh: the server revoked it.
                if let Some(user_id) = expected.principal_id() {
                    self.session_manager
                        .clear_session_if_owned_by(expected, user_id)?;
                }
            }
        } else {
            self.install_credential_update(
                UserTokenCondition::Replacement {
                    expected,
                    user_id: update.user_id,
                },
                &session,
                response.access_token,
                response.refresh_token,
            )?;
        }
        Ok(PasskeyDeleteResult {
            deleted_id: response.deleted_id,
            remaining_passkeys: response.remaining_passkeys,
            revoked_sessions: response.revoked_sessions,
            current_session_revoked,
        })
    }

    /// Verifies an email address with the code from the verification email
    /// Note: This does not require authentication but still uses encryption
    pub async fn verify_email(&self, code: String) -> Result<()> {
        let _: serde_json::Value = self
            .encrypted_api_call(&format!("/verify-email/{}", code), "GET", None::<()>)
            .await?;
        Ok(())
    }

    /// Requests a new email verification code
    pub async fn request_new_verification_code(&self) -> Result<()> {
        let _: serde_json::Value = self
            .authenticated_api_call("/protected/request_verification", "POST", None::<()>)
            .await?;
        Ok(())
    }

    /// Initiates the account deletion process
    pub async fn request_account_deletion(&self, hashed_secret: String) -> Result<()> {
        let request = InitiateAccountDeletionRequest { hashed_secret };
        let _: serde_json::Value = self
            .authenticated_api_call("/protected/delete-account/request", "POST", Some(request))
            .await?;
        Ok(())
    }

    /// Confirms account deletion with the code from email
    pub async fn confirm_account_deletion(
        &self,
        confirmation_code: String,
        plaintext_secret: String,
    ) -> Result<()> {
        let request = ConfirmAccountDeletionRequest {
            confirmation_code,
            plaintext_secret,
        };
        let _: serde_json::Value = self
            .authenticated_api_call("/protected/delete-account/confirm", "POST", Some(request))
            .await?;
        Ok(())
    }

    // AI/OpenAI API Methods

    /// Creates a new conversation.
    pub async fn create_conversation(
        &self,
        request: ConversationCreateRequest,
    ) -> Result<Conversation> {
        self.authenticated_api_call("/v1/conversations", "POST", Some(request))
            .await
    }

    /// Lists conversations with optional filters and pagination.
    pub async fn list_conversations(
        &self,
        params: Option<ConversationsListParams>,
    ) -> Result<ConversationsListResponse> {
        let endpoint = build_conversations_endpoint(params.as_ref());
        self.authenticated_api_call(&endpoint, "GET", None::<()>)
            .await
    }

    /// Fetches a single conversation by UUID.
    pub async fn get_conversation(&self, conversation_id: Uuid) -> Result<Conversation> {
        self.authenticated_api_call(
            &format!("/v1/conversations/{}", conversation_id),
            "GET",
            None::<()>,
        )
        .await
    }

    /// Partially updates a conversation.
    pub async fn update_conversation(
        &self,
        conversation_id: Uuid,
        request: ConversationUpdateRequest,
    ) -> Result<Conversation> {
        if request.is_empty() {
            return Err(Error::Configuration(
                "Conversation update request must include at least one field".to_string(),
            ));
        }

        self.authenticated_api_call(
            &format!("/v1/conversations/{}", conversation_id),
            "POST",
            Some(request),
        )
        .await
    }

    /// Deletes a single conversation by UUID.
    pub async fn delete_conversation(
        &self,
        conversation_id: Uuid,
    ) -> Result<DeletedObjectResponse> {
        self.authenticated_api_call(
            &format!("/v1/conversations/{}", conversation_id),
            "DELETE",
            None::<()>,
        )
        .await
    }

    /// Lists items in a conversation.
    pub async fn list_conversation_items(
        &self,
        conversation_id: Uuid,
        params: Option<AgentItemsListParams>,
    ) -> Result<ConversationItemsResponse> {
        let endpoint = build_agent_items_endpoint(
            &format!("/v1/conversations/{}/items", conversation_id),
            params.as_ref(),
        );
        self.authenticated_api_call(&endpoint, "GET", None::<()>)
            .await
    }

    /// Fetches a single item from a conversation.
    pub async fn get_conversation_item(
        &self,
        conversation_id: Uuid,
        item_id: Uuid,
    ) -> Result<ConversationItem> {
        self.authenticated_api_call(
            &format!("/v1/conversations/{}/items/{}", conversation_id, item_id),
            "GET",
            None::<()>,
        )
        .await
    }

    /// Deletes all conversations
    pub async fn delete_conversations(&self) -> Result<ConversationsDeleteResponse> {
        self.authenticated_api_call("/v1/conversations", "DELETE", None::<()>)
            .await
    }

    /// Batch deletes multiple conversations by their IDs
    pub async fn batch_delete_conversations(
        &self,
        ids: Vec<String>,
    ) -> Result<BatchDeleteConversationsResponse> {
        let request = BatchDeleteConversationsRequest { ids };
        self.authenticated_api_call("/v1/conversations/batch-delete", "POST", Some(request))
            .await
    }

    /// Batch updates conversation project assignments. Use `None` to clear the project.
    pub async fn batch_update_conversation_project(
        &self,
        ids: Vec<Uuid>,
        project_id: Option<Uuid>,
    ) -> Result<BatchUpdateConversationProjectResponse> {
        let request = BatchUpdateConversationProjectRequest { ids, project_id };
        self.authenticated_api_call(
            "/v1/conversations/batch-update-project",
            "POST",
            Some(request),
        )
        .await
    }

    /// Creates a new conversation project.
    pub async fn create_conversation_project(
        &self,
        request: ConversationProjectCreateRequest,
    ) -> Result<ConversationProject> {
        self.authenticated_api_call("/v1/conversation-projects", "POST", Some(request))
            .await
    }

    /// Lists conversation projects with pagination.
    pub async fn list_conversation_projects(
        &self,
        params: Option<ConversationProjectListParams>,
    ) -> Result<ConversationProjectsListResponse> {
        let endpoint = build_conversation_projects_endpoint(params.as_ref());
        self.authenticated_api_call(&endpoint, "GET", None::<()>)
            .await
    }

    /// Fetches a single conversation project by UUID.
    pub async fn get_conversation_project(&self, project_id: Uuid) -> Result<ConversationProject> {
        self.authenticated_api_call(
            &format!("/v1/conversation-projects/{}", project_id),
            "GET",
            None::<()>,
        )
        .await
    }

    /// Updates a conversation project and/or its project instructions.
    pub async fn update_conversation_project(
        &self,
        project_id: Uuid,
        request: ConversationProjectUpdateRequest,
    ) -> Result<ConversationProject> {
        if request.is_empty() {
            return Err(Error::Configuration(
                "Conversation project update request must include at least one field".to_string(),
            ));
        }

        self.authenticated_api_call(
            &format!("/v1/conversation-projects/{}", project_id),
            "POST",
            Some(request),
        )
        .await
    }

    /// Deletes a conversation project by UUID.
    pub async fn delete_conversation_project(
        &self,
        project_id: Uuid,
    ) -> Result<DeletedObjectResponse> {
        self.authenticated_api_call(
            &format!("/v1/conversation-projects/{}", project_id),
            "DELETE",
            None::<()>,
        )
        .await
    }

    /// Fetches available AI models
    pub async fn get_models(&self) -> Result<ModelsResponse> {
        self.encrypted_openai_call("/v1/models", "GET", None::<()>)
            .await
    }

    /// Fetches the full model catalog with context windows and capabilities.
    pub async fn get_model_catalog(&self) -> Result<ModelCatalogResponse> {
        self.encrypted_openai_call("/v1/models/catalog", "GET", None::<()>)
            .await
    }

    /// Creates embeddings for the given input text(s)
    ///
    /// # Example
    /// ```ignore
    /// let request = EmbeddingRequest {
    ///     input: "Hello, world!".into(),
    ///     model: "qwen-embed-text".to_string(),
    ///     encoding_format: None,
    ///     dimensions: None,
    ///     user: None,
    /// };
    /// let response = client.create_embeddings(request).await?;
    /// ```
    pub async fn create_embeddings(&self, request: EmbeddingRequest) -> Result<EmbeddingResponse> {
        self.encrypted_openai_call("/v1/embeddings", "POST", Some(request))
            .await
    }

    /// Answers typed System One questions about a state with calibrated
    /// probabilities (`POST /v1/systemone`); see [`crate::system_one`].
    ///
    /// Uses the client's configured credential: an API key when one is set,
    /// otherwise the signed-in session. A rejected request is [`Error::Api`]
    /// with the backend's status (422 for schema problems, 413 for size limits,
    /// chat's statuses for quota and capacity) and body;
    /// [`Error::api_error_code`] reads its `system_one_*` code.
    pub async fn system_one(&self, request: SystemOneRequest) -> Result<SystemOneResponse> {
        self.encrypted_openai_call("/v1/systemone", "POST", Some(request))
            .await
    }

    /// [`Self::system_one`] with an explicit per-request API key, encrypted
    /// inside this one request and not retained by the client.
    pub async fn system_one_with_api_key(
        &self,
        request: SystemOneRequest,
        api_key: String,
    ) -> Result<SystemOneResponse> {
        let request = json_inference_request("/v1/systemone", http::Method::POST, Some(&request))?;
        let response = self
            .send_inference_request_with_api_key(request, api_key)
            .await?;
        json_inference_response(response).await
    }

    /// Creates a chat completion (non-streaming)
    pub async fn create_chat_completion(
        &self,
        mut request: ChatCompletionRequest,
    ) -> Result<ChatCompletionResponse> {
        request.stream = Some(false);
        self.encrypted_openai_call("/v1/chat/completions", "POST", Some(request))
            .await
    }

    /// Creates a streaming chat completion
    pub async fn create_chat_completion_stream(
        &self,
        request: ChatCompletionRequest,
    ) -> Result<std::pin::Pin<Box<dyn Stream<Item = Result<ChatCompletionChunk>> + Send>>> {
        use eventsource_stream::Eventsource;

        let request = build_chat_completion_stream_request(request)?;
        let response = self.send_inference_request(request).await?;
        let status = response.status();
        if !status.is_success() {
            let body = collect_response_body(response.into_body()).await?;
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&body).into_owned(),
            });
        }

        let stream =
            strip_sse_bom(response.into_body()).map(|result| result.map_err(std::io::Error::other));

        let event_stream = stream.eventsource().filter_map(move |event| {
            async move {
                match event {
                    Ok(event) => {
                        // Check if this is the [DONE] event
                        if event.data == "[DONE]" {
                            return None;
                        }

                        match serde_json::from_str::<ChatCompletionChunk>(&event.data) {
                            Ok(chunk) => Some(Ok(chunk)),
                            Err(error) => Some(Err(Error::Api {
                                status: 0,
                                message: format!("Failed to parse chunk: {error}"),
                            })),
                        }
                    }
                    Err(error) => Some(Err(Error::Api {
                        status: 0,
                        message: format!("SSE error: {error}"),
                    })),
                }
            }
        });

        Ok(Box::pin(event_stream))
    }

    // Web API Methods

    /// Searches the public web through OpenSecret's configured search provider.
    pub async fn web_search(&self, request: WebSearchRequest) -> Result<WebSearchResponse> {
        self.authenticated_api_call("/v1/web/search", "POST", Some(request))
            .await
    }

    /// Extracts sanitized Markdown from public URLs through OpenSecret's configured provider.
    pub async fn web_extract(&self, request: WebExtractRequest) -> Result<WebExtractResponse> {
        self.authenticated_api_call("/v1/web/extract", "POST", Some(request))
            .await
    }

    /// Searches the public web through OpenSecret's Web Search V2 endpoint (`POST /v2/web/search`).
    pub async fn web_search_v2(&self, request: WebSearchV2Request) -> Result<WebSearchV2Response> {
        self.authenticated_api_call("/v2/web/search", "POST", Some(request))
            .await
    }

    /// Fetches sanitized text/Markdown for public HTTPS URLs through OpenSecret's Web Contents V2 endpoint (`POST /v2/web/contents`).
    pub async fn web_contents_v2(
        &self,
        request: WebContentsV2Request,
    ) -> Result<WebContentsV2Response> {
        self.authenticated_api_call("/v2/web/contents", "POST", Some(request))
            .await
    }

    async fn agent_chat_stream(
        &self,
        endpoint: String,
        input: &str,
    ) -> Result<std::pin::Pin<Box<dyn Stream<Item = Result<AgentSseEvent>> + Send>>> {
        use eventsource_stream::Eventsource;

        let request = AgentChatRequest {
            input: input.to_string(),
        };

        let response = self
            .encrypted_stream_call(&endpoint, "POST", Some(request), AuthHeaderMode::Jwt)
            .await?;
        let status = response.status();
        if !status.is_success() {
            let body = collect_response_body(response.into_body()).await?;
            return Err(Error::Api {
                status: status.as_u16(),
                message: String::from_utf8_lossy(&body).into_owned(),
            });
        }

        let stream =
            strip_sse_bom(response.into_body()).map(|result| result.map_err(std::io::Error::other));

        let event_stream = stream.eventsource().filter_map(|event| async move {
            let event = match event {
                Ok(event) => event,
                Err(error) => {
                    return Some(Err(Error::Api {
                        status: 0,
                        message: format!("SSE error: {error}"),
                    }));
                }
            };
            if event.data == "[DONE]" {
                return None;
            }

            parse_agent_sse_event(&event.event, &event.data)
        });

        Ok(Box::pin(event_stream))
    }

    // Agent API Methods

    /// Fetches the current user's main agent.
    pub async fn get_main_agent(&self) -> Result<MainAgentResponse> {
        self.authenticated_api_call("/v1/agent", "GET", None::<()>)
            .await
    }

    /// Explicitly initializes the current user's main agent.
    pub async fn init_main_agent(
        &self,
        request: InitMainAgentRequest,
    ) -> Result<InitMainAgentResponse> {
        self.authenticated_api_call("/v1/agent/init", "POST", Some(request))
            .await
    }

    /// Deletes the current user's main agent and resets shared agent state.
    pub async fn delete_main_agent(&self) -> Result<DeletedObjectResponse> {
        self.authenticated_api_call("/v1/agent", "DELETE", None::<()>)
            .await
    }

    /// Lists items in the main agent conversation.
    pub async fn list_main_agent_items(
        &self,
        params: Option<AgentItemsListParams>,
    ) -> Result<AgentItemsListResponse> {
        let endpoint = build_agent_items_endpoint("/v1/agent/items", params.as_ref());
        self.authenticated_api_call(&endpoint, "GET", None::<()>)
            .await
    }

    /// Fetches a single item from the main agent conversation.
    pub async fn get_main_agent_item(&self, item_id: Uuid) -> Result<ConversationItem> {
        self.authenticated_api_call(&format!("/v1/agent/items/{}", item_id), "GET", None::<()>)
            .await
    }

    /// Sets or replaces the current user's reaction on a main-agent assistant message item.
    pub async fn set_main_agent_item_reaction(
        &self,
        item_id: Uuid,
        emoji: impl Into<String>,
    ) -> Result<ConversationItem> {
        self.authenticated_api_call(
            &format!("/v1/agent/items/{}/reaction", item_id),
            "POST",
            Some(SetMessageReactionRequest {
                emoji: emoji.into(),
            }),
        )
        .await
    }

    /// Clears the current user's reaction on a main-agent assistant message item.
    pub async fn clear_main_agent_item_reaction(&self, item_id: Uuid) -> Result<ConversationItem> {
        self.authenticated_api_call(
            &format!("/v1/agent/items/{}/reaction", item_id),
            "DELETE",
            None::<()>,
        )
        .await
    }

    /// Sends a message to the main agent and returns a stream of SSE events.
    pub async fn agent_chat(
        &self,
        input: &str,
    ) -> Result<std::pin::Pin<Box<dyn Stream<Item = Result<AgentSseEvent>> + Send>>> {
        self.agent_chat_stream("/v1/agent/chat".to_string(), input)
            .await
    }

    /// Creates a new subagent for the current user.
    pub async fn create_subagent(
        &self,
        request: CreateSubagentRequest,
    ) -> Result<SubagentResponse> {
        self.authenticated_api_call("/v1/agent/subagents", "POST", Some(request))
            .await
    }

    /// Lists subagents for the current user with pagination and filtering.
    pub async fn list_subagents(
        &self,
        params: Option<ListSubagentsParams>,
    ) -> Result<SubagentListResponse> {
        let endpoint = build_subagents_endpoint(params.as_ref());
        self.authenticated_api_call(&endpoint, "GET", None::<()>)
            .await
    }

    /// Fetches a single subagent by UUID.
    pub async fn get_subagent(&self, id: Uuid) -> Result<SubagentResponse> {
        self.authenticated_api_call(&format!("/v1/agent/subagents/{}", id), "GET", None::<()>)
            .await
    }

    /// Sends a message to a specific subagent and returns a stream of SSE events.
    pub async fn subagent_chat(
        &self,
        id: Uuid,
        input: &str,
    ) -> Result<std::pin::Pin<Box<dyn Stream<Item = Result<AgentSseEvent>> + Send>>> {
        self.agent_chat_stream(format!("/v1/agent/subagents/{}/chat", id), input)
            .await
    }

    /// Lists items in a subagent conversation.
    pub async fn list_subagent_items(
        &self,
        id: Uuid,
        params: Option<AgentItemsListParams>,
    ) -> Result<AgentItemsListResponse> {
        let endpoint = build_agent_items_endpoint(
            &format!("/v1/agent/subagents/{}/items", id),
            params.as_ref(),
        );
        self.authenticated_api_call(&endpoint, "GET", None::<()>)
            .await
    }

    /// Fetches a single item from a subagent conversation.
    pub async fn get_subagent_item(&self, id: Uuid, item_id: Uuid) -> Result<ConversationItem> {
        self.authenticated_api_call(
            &format!("/v1/agent/subagents/{}/items/{}", id, item_id),
            "GET",
            None::<()>,
        )
        .await
    }

    /// Sets or replaces the current user's reaction on a subagent assistant message item.
    pub async fn set_subagent_item_reaction(
        &self,
        id: Uuid,
        item_id: Uuid,
        emoji: impl Into<String>,
    ) -> Result<ConversationItem> {
        self.authenticated_api_call(
            &format!("/v1/agent/subagents/{}/items/{}/reaction", id, item_id),
            "POST",
            Some(SetMessageReactionRequest {
                emoji: emoji.into(),
            }),
        )
        .await
    }

    /// Clears the current user's reaction on a subagent assistant message item.
    pub async fn clear_subagent_item_reaction(
        &self,
        id: Uuid,
        item_id: Uuid,
    ) -> Result<ConversationItem> {
        self.authenticated_api_call(
            &format!("/v1/agent/subagents/{}/items/{}/reaction", id, item_id),
            "DELETE",
            None::<()>,
        )
        .await
    }

    /// Deletes a subagent by UUID.
    pub async fn delete_subagent(&self, id: Uuid) -> Result<DeletedObjectResponse> {
        self.authenticated_api_call(&format!("/v1/agent/subagents/{}", id), "DELETE", None::<()>)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transport_v2::client::{SessionResponder, TestV2ServerState};
    use wiremock::{
        matchers::{method, path},
        Mock, MockServer, ResponseTemplate,
    };

    #[tokio::test]
    async fn sse_bom_split_across_chunks_reaches_parser_as_data() {
        use eventsource_stream::Eventsource;

        for chunks in [
            vec!["\u{feff}data: hello\n\n".as_bytes()],
            vec![b"\xef", b"\xbb", b"\xbfdata: hello\n\n"],
            vec![b"\xef\xbb", b"", b"\xbf", b"data: hello\n\n"],
            vec![b"\xef", b"\xbb\xbf\xef\xbb\xbfdata: hello\n\n"],
        ] {
            let body = stream::iter(
                chunks
                    .into_iter()
                    .map(|b| Ok::<_, std::io::Error>(Bytes::from_static(b))),
            );
            let events = strip_sse_bom(body).eventsource().collect::<Vec<_>>().await;
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].as_ref().unwrap().data, "hello");
        }
    }

    #[tokio::test]
    async fn sse_bom_preserves_normal_chunks_and_interior_markers() {
        let chunks = [
            Ok::<_, ()>(Bytes::from_static(b"data: ")),
            Ok(Bytes::from_static(b"\xef\xbb\xbfvalue\n\n")),
        ];
        assert_eq!(
            strip_sse_bom(stream::iter(chunks.clone()))
                .collect::<Vec<_>>()
                .await,
            chunks
        );
    }

    #[tokio::test]
    async fn sse_bom_forwards_short_non_prefix_without_waiting() {
        use futures_util::FutureExt;

        let first = Ok::<_, ()>(Bytes::from_static(b"d"));
        let body = stream::iter([first.clone()]).chain(stream::pending());
        let mut filtered = std::pin::pin!(strip_sse_bom(body));
        assert_eq!(filtered.next().now_or_never(), Some(Some(first)));
    }

    #[tokio::test]
    async fn sse_bom_preserves_partial_prefix_on_mismatch_eof_or_error() {
        let prefix = Ok(Bytes::from_static(b"\xef\xbb"));
        for chunks in [
            vec![prefix.clone(), Ok(Bytes::from_static(b"\xbe"))],
            vec![prefix.clone()],
            vec![prefix, Err("stream error")],
        ] {
            assert_eq!(
                strip_sse_bom(stream::iter(chunks.clone()))
                    .collect::<Vec<_>>()
                    .await,
                chunks
            );
        }
    }

    #[tokio::test]
    async fn sse_bom_empty_or_marker_only_stream_yields_nothing() {
        for chunks in [
            vec![],
            vec![Bytes::new(), Bytes::from_static(b"\xef\xbb\xbf")],
        ] {
            let body = stream::iter(chunks.into_iter().map(Ok::<_, ()>));
            assert!(strip_sse_bom(body).collect::<Vec<_>>().await.is_empty());
        }
    }

    fn encoded_timing_token(exp: u64) -> String {
        let payload = URL_SAFE_NO_PAD.encode(serde_json::json!({ "exp": exp }).to_string());
        format!("header.{payload}.signature")
    }

    fn untrusted_handoff_grant(session_id: &str, request_id: &str) -> NativeOAuthHandoffGrant {
        let payload = URL_SAFE_NO_PAD
            .encode(serde_json::json!({ "sid": session_id, "rid": request_id }).to_string());
        NativeOAuthHandoffGrant::new(format!("e30.{payload}.c2ln")).unwrap()
    }

    fn response_events(
        events: Vec<std::result::Result<ResponseEvent, TransportV2Error>>,
    ) -> ResponseEventStream {
        Box::pin(stream::iter(events))
    }

    async fn mount_delayed_session_with_no_request(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: Some(std::time::Duration::from_millis(500)),
            })
            .expect(1)
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(server)
            .await;
    }

    async fn wait_until_session_establishment_is_in_flight(server: &MockServer) {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if server.received_requests().await.is_some_and(|requests| {
                    requests
                        .iter()
                        .any(|request| request.url.path() == "/v3/session")
                }) {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("session establishment request was not observed");
    }

    #[test]
    fn cache_namespace_root_round_trips_without_debug_disclosure() {
        let root = TransportV2CacheNamespaceRoot::from_bytes([42; 32]);
        let encoded = root.to_base64();

        assert_eq!(
            TransportV2CacheNamespaceRoot::from_base64(&encoded).unwrap(),
            root
        );
        assert_eq!(
            format!("{root:?}"),
            "TransportV2CacheNamespaceRoot([REDACTED])"
        );
        assert!(!format!("{root:?}").contains(&encoded));
    }

    #[test]
    fn cache_namespace_root_rejects_noncanonical_or_wrong_length_base64() {
        let canonical = BASE64.encode([42; 32]);

        assert!(
            TransportV2CacheNamespaceRoot::from_base64(canonical.trim_end_matches('=')).is_err()
        );
        assert!(TransportV2CacheNamespaceRoot::from_base64(&BASE64.encode([42; 31])).is_err());
    }

    #[test]
    fn native_handoff_grant_is_canonical_bounded_and_redacted() {
        let grant = NativeOAuthHandoffGrant::new("e30.e30.c2ln").unwrap();
        assert_eq!(format!("{grant:?}"), "NativeOAuthHandoffGrant([REDACTED])");
        for invalid in [
            "",
            "one.two",
            "one.two.three.four",
            "e30=.e30.c2ln",
            "e30.e30.bad+alphabet",
        ] {
            assert!(NativeOAuthHandoffGrant::new(invalid).is_err(), "{invalid}");
        }
        assert!(NativeOAuthHandoffGrant::new(format!(
            "{}.e30.c2ln",
            "a".repeat(MAX_NATIVE_OAUTH_HANDOFF_GRANT_BYTES)
        ))
        .is_err());
    }

    #[tokio::test]
    async fn prepared_handoff_filters_mismatched_untrusted_grant_targets_locally() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;

        let client = OpenSecretClient::new(server.uri()).unwrap();
        let first = client.prepare_native_oauth_handoff().await.unwrap();
        let second = client.prepare_native_oauth_handoff().await.unwrap();
        let stale_first_grant = untrusted_handoff_grant(first.session_id(), first.request_id());

        assert!(first.matches_untrusted_grant_target(&stale_first_grant));
        assert!(
            !second.matches_untrusted_grant_target(&stale_first_grant),
            "an A callback must not consume a newer B request"
        );
        assert!(
            second.matches_untrusted_grant_target(&untrusted_handoff_grant(
                second.session_id(),
                second.request_id()
            ))
        );
        assert!(!second.matches_untrusted_grant_target(
            &NativeOAuthHandoffGrant::new("e30.e30.c2ln").unwrap()
        ));
    }

    #[tokio::test]
    async fn native_handoff_redeems_the_advertised_request_once_without_outer_secrets() {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        let user_id = Uuid::new_v4();
        state.queue_json_response(
            200,
            serde_json::json!({
                "id": user_id,
                "email": "native@example.com",
                "access_token": "native-access",
                "refresh_token": "native-refresh",
            }),
        );
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(state.request_responder())
            .expect(1)
            .mount(&server)
            .await;

        let client = OpenSecretClient::new(server.uri()).unwrap();
        let prepared = client.prepare_native_oauth_handoff().await.unwrap();
        let advertised_session_id = prepared.session_id().to_string();
        let advertised_request_id = prepared.request_id().to_string();
        for id in [&advertised_session_id, &advertised_request_id] {
            assert_eq!(id.len(), 32);
            assert!(id
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f')));
        }

        let response = client
            .redeem_native_oauth_handoff(
                prepared,
                NativeOAuthHandoffGrant::new("e30.e30.c2ln").unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.id, user_id);
        let tokens = client.get_tokens().unwrap().unwrap();
        assert_eq!(tokens.access_token, "native-access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("native-refresh"));

        let logical = state.captured_requests();
        assert_eq!(logical.len(), 1);
        assert_eq!(logical[0]["version"], 2);
        assert_eq!(logical[0]["credential"], serde_json::Value::Null);
        assert_eq!(logical[0]["cache_namespace_root"], serde_json::Value::Null);
        assert_eq!(logical[0]["method"], "POST");
        assert_eq!(logical[0]["target"], "/auth/native-handoff/redeem");
        assert_eq!(logical[0]["body_present"], true);
        assert_eq!(logical[0]["headers"].as_array().unwrap().len(), 1);
        assert_eq!(logical[0]["headers"][0]["name"], "content-type");
        assert_eq!(logical[0]["headers"][0]["value"], "application/json");
        assert_eq!(state.captured_request_ids(), vec![advertised_request_id]);
        let bodies = state.captured_request_bodies();
        assert_eq!(bodies.len(), 1);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bodies[0]).unwrap(),
            serde_json::json!({ "grant": "e30.e30.c2ln" })
        );

        let outer = server.received_requests().await.unwrap();
        assert_eq!(outer.len(), 2);
        assert_eq!(outer[1].url.path(), "/v2/request");
        assert_eq!(
            outer[1].headers.get("x-session-id").unwrap(),
            advertised_session_id.as_str()
        );
        assert!(!outer[1].headers.contains_key(header::AUTHORIZATION));
        assert!(!outer[1].headers.contains_key(header::COOKIE));
        for secret in ["e30.e30.c2ln", "native-access", "native-refresh"] {
            assert!(!outer[1]
                .body
                .windows(secret.len())
                .any(|window| window == secret.as_bytes()));
        }
    }

    #[tokio::test]
    async fn native_handoff_rejects_stale_anonymous_generation_before_network_use() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;

        let client = OpenSecretClient::new(server.uri()).unwrap();
        let prepared = client.prepare_native_oauth_handoff().await.unwrap();
        client
            .set_tokens("new-access".to_string(), Some("new-refresh".to_string()))
            .unwrap();
        assert!(matches!(
            client
                .redeem_native_oauth_handoff(
                    prepared,
                    NativeOAuthHandoffGrant::new("e30.e30.c2ln").unwrap(),
                )
                .await,
            Err(Error::Authentication(message))
                if message == "Authentication changed during native OAuth handoff"
        ));
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn native_handoff_rejects_a_replaced_transport_session_before_network_use() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: None,
            })
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&server)
            .await;

        let client = OpenSecretClient::new(server.uri()).unwrap();
        let prepared = client.prepare_native_oauth_handoff().await.unwrap();
        client.perform_attestation_handshake().await.unwrap();
        assert!(matches!(
            client
                .redeem_native_oauth_handoff(
                    prepared,
                    NativeOAuthHandoffGrant::new("e30.e30.c2ln").unwrap(),
                )
                .await,
            Err(Error::Session(message))
                if message == "Native OAuth transport session is no longer current"
        ));
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn native_handoff_response_cannot_overwrite_credentials_changed_in_flight() {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_delayed_json_response(
            200,
            serde_json::json!({
                "id": Uuid::new_v4(),
                "email": "stale@example.com",
                "access_token": "stale-access",
                "refresh_token": "stale-refresh",
            }),
            std::time::Duration::from_millis(500),
        );
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(state.request_responder())
            .expect(1)
            .mount(&server)
            .await;

        let client = Arc::new(OpenSecretClient::new(server.uri()).unwrap());
        let prepared = client.prepare_native_oauth_handoff().await.unwrap();
        let pending = {
            let client = Arc::clone(&client);
            tokio::spawn(async move {
                client
                    .redeem_native_oauth_handoff(
                        prepared,
                        NativeOAuthHandoffGrant::new("e30.e30.c2ln").unwrap(),
                    )
                    .await
            })
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                if state.captured_requests().len() == 1 {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("native handoff request was not observed");
        client
            .set_tokens("new-access".to_string(), Some("new-refresh".to_string()))
            .unwrap();

        assert!(matches!(
            pending.await.unwrap(),
            Err(Error::Authentication(message))
                if message == "Authentication changed during native OAuth handoff"
        ));
        let tokens = client.get_tokens().unwrap().unwrap();
        assert_eq!(tokens.access_token, "new-access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("new-refresh"));
        assert!(client.current_transport_session().unwrap().is_none());
        assert_eq!(server.received_requests().await.unwrap().len(), 2);
    }

    #[tokio::test]
    async fn failed_native_handoff_is_not_retried_and_retires_ambiguous_session() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;

        let client = OpenSecretClient::new(server.uri()).unwrap();
        let prepared = client.prepare_native_oauth_handoff().await.unwrap();
        assert!(client
            .redeem_native_oauth_handoff(
                prepared,
                NativeOAuthHandoffGrant::new("e30.e30.c2ln").unwrap(),
            )
            .await
            .is_err());
        assert!(client.current_transport_session().unwrap().is_none());
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].url.path(), "/v3/session");
        assert_eq!(requests[1].url.path(), "/v2/request");
    }

    #[tokio::test]
    async fn native_handoff_requires_a_dedicated_anonymous_client() {
        let client =
            OpenSecretClient::new_with_api_key("http://127.0.0.1:1", "api-key".to_string())
                .unwrap();
        assert!(matches!(
            client.prepare_native_oauth_handoff().await,
            Err(Error::Authentication(message))
                if message == "Native OAuth handoff requires an anonymous client"
        ));
    }

    #[derive(Serialize)]
    struct NativeHandoffGrantIntegrationRequest<'a> {
        native_session_id: &'a str,
        native_request_id: &'a str,
    }

    #[derive(Deserialize)]
    struct NativeHandoffGrantIntegrationResponse {
        grant: String,
    }

    #[tokio::test]
    #[ignore = "Requires the disposable OpenSecret SDK integration backend"]
    async fn native_handoff_full_stack_round_trip() -> Result<()> {
        let base_url = std::env::var("VITE_OPEN_SECRET_API_URL")
            .expect("VITE_OPEN_SECRET_API_URL must identify the disposable backend");
        let client_id = std::env::var("VITE_TEST_CLIENT_ID")
            .ok()
            .and_then(|value| Uuid::parse_str(&value).ok())
            .expect("VITE_TEST_CLIENT_ID must be a UUID");

        let browser = OpenSecretClient::new(base_url.clone())?;
        let registered = browser
            .register_guest(
                format!("native_handoff_full_stack_{}", Uuid::new_v4()),
                client_id,
            )
            .await?;

        let native_a = OpenSecretClient::new(base_url.clone())?;
        let native_b = OpenSecretClient::new(base_url)?;
        let prepared_a = native_a.prepare_native_oauth_handoff().await?;
        let prepared_b = native_b.prepare_native_oauth_handoff().await?;

        let minted: NativeHandoffGrantIntegrationResponse = browser
            .authenticated_api_call(
                "/auth/native-handoff/grant",
                "POST",
                Some(NativeHandoffGrantIntegrationRequest {
                    native_session_id: prepared_a.session_id(),
                    native_request_id: prepared_a.request_id(),
                }),
            )
            .await?;

        let transplanted = native_b
            .redeem_native_oauth_handoff(
                prepared_b,
                NativeOAuthHandoffGrant::new(minted.grant.clone())?,
            )
            .await;
        assert!(
            matches!(transplanted, Err(Error::Api { status: 401, .. })),
            "a grant must not authenticate a different native session/request: {transplanted:?}"
        );
        assert!(native_b.get_tokens()?.is_none());

        let redeemed = native_a
            .redeem_native_oauth_handoff(prepared_a, NativeOAuthHandoffGrant::new(minted.grant)?)
            .await?;
        assert_eq!(redeemed.id, registered.id);
        let native_user = native_a.get_user().await?;
        assert_eq!(native_user.user.id, registered.id);
        assert!(native_a.get_tokens()?.is_some());

        Ok(())
    }

    #[test]
    fn access_token_expiry_is_only_a_conservative_timing_hint() {
        assert!(access_token_needs_refresh(&encoded_timing_token(130), 100));
        assert!(access_token_needs_refresh(&encoded_timing_token(129), 100));
        assert!(!access_token_needs_refresh(&encoded_timing_token(131), 100));
        assert!(!access_token_needs_refresh("not-a-jwt", 100));
        assert!(!access_token_needs_refresh("a.invalid-json.c", 100));
    }

    #[test]
    fn typed_stream_request_keeps_sse_and_json_headers_and_v2_stream_flags() {
        let request = ChatCompletionRequest {
            reasoning_effort: None,
            model: "test-model".to_string(),
            messages: vec![ChatMessage {
                reasoning: None,
                role: "user".to_string(),
                content: serde_json::json!("hello"),
                tool_calls: None,
                reasoning_content: None,
            }],
            temperature: None,
            max_tokens: None,
            stream: Some(false),
            stream_options: None,
            tools: None,
            tool_choice: None,
        };
        let encoded = build_chat_completion_stream_request(request).unwrap();
        assert_eq!(encoded.method(), http::Method::POST);
        assert_eq!(encoded.uri(), "/v1/chat/completions");
        assert_eq!(encoded.headers()[header::ACCEPT], "text/event-stream");
        assert_eq!(encoded.headers()[header::CONTENT_TYPE], "application/json");
        let body: serde_json::Value = serde_json::from_slice(encoded.body()).unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
    }

    #[test]
    fn release_verification_reader_starts_empty() {
        let client = OpenSecretClient::new("http://127.0.0.1:1").unwrap();
        assert!(client.last_release_verification().is_none());
    }

    #[test]
    fn clients_given_one_release_verifier_share_it() {
        let verifier = crate::ReleaseVerifier::new(Pcr0Environment::Development).unwrap();
        let first =
            OpenSecretClient::new_with_release_verifier("http://127.0.0.1:1", verifier.clone())
                .unwrap();
        let second =
            OpenSecretClient::new_with_release_verifier("http://127.0.0.1:1", verifier.clone())
                .unwrap();
        assert!(first
            .release_verifier()
            .unwrap()
            .shares_state_with(&verifier));
        assert!(second
            .release_verifier()
            .unwrap()
            .shares_state_with(&verifier));

        let independent = OpenSecretClient::new_with_pcr0_environment(
            "http://127.0.0.1:1",
            Pcr0Environment::Development,
        )
        .unwrap();
        let independent_verifier = independent.release_verifier().unwrap();
        assert_eq!(
            independent_verifier.environment(),
            Pcr0Environment::Development
        );
        assert!(!independent_verifier.shares_state_with(&verifier));
    }

    #[tokio::test]
    async fn transport_network_failures_preserve_the_public_http_error_class() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let client = OpenSecretClient::new(format!("http://{address}")).unwrap();

        assert!(matches!(
            client.perform_attestation_handshake().await,
            Err(Error::Http(_))
        ));
    }

    #[test]
    fn transient_or_malformed_refresh_response_preserves_credentials() {
        let client = OpenSecretClient::new("http://127.0.0.1:1").unwrap();
        client
            .set_tokens("access".to_string(), Some("refresh".to_string()))
            .unwrap();
        let generation = client
            .session_manager
            .get_credential_snapshot()
            .unwrap()
            .token_generation;

        assert!(client
            .apply_authenticated_refresh_response(
                generation,
                http::StatusCode::SERVICE_UNAVAILABLE,
                b"temporarily unavailable",
            )
            .is_err());
        assert_eq!(
            client.get_access_token().unwrap().as_deref(),
            Some("access")
        );
        assert!(client
            .apply_authenticated_refresh_response(generation, http::StatusCode::OK, b"not-json",)
            .is_err());
        assert_eq!(
            client.get_access_token().unwrap().as_deref(),
            Some("access")
        );
    }

    #[test]
    fn authenticated_refresh_rejection_clears_only_the_rejected_generation() {
        let client = OpenSecretClient::new("http://127.0.0.1:1").unwrap();
        client
            .set_tokens("old-access".to_string(), Some("old-refresh".to_string()))
            .unwrap();
        let old_generation = client
            .session_manager
            .get_credential_snapshot()
            .unwrap()
            .token_generation;
        client
            .set_tokens("new-access".to_string(), Some("new-refresh".to_string()))
            .unwrap();

        assert!(client
            .apply_authenticated_refresh_response(
                old_generation,
                http::StatusCode::UNAUTHORIZED,
                b"rejected",
            )
            .is_err());
        assert_eq!(
            client.get_access_token().unwrap().as_deref(),
            Some("new-access")
        );

        let current_generation = client
            .session_manager
            .get_credential_snapshot()
            .unwrap()
            .token_generation;
        assert!(client
            .apply_authenticated_refresh_response(
                current_generation,
                http::StatusCode::FORBIDDEN,
                b"rejected",
            )
            .is_err());
        assert!(client.get_tokens().unwrap().is_none());
    }

    #[test]
    fn successful_refresh_updates_only_the_generation_that_was_sent() {
        let client = OpenSecretClient::new("http://127.0.0.1:1").unwrap();
        client
            .set_tokens("old-access".to_string(), Some("old-refresh".to_string()))
            .unwrap();
        let generation = client
            .session_manager
            .get_credential_snapshot()
            .unwrap()
            .token_generation;
        let body = br#"{"access_token":"rotated-access","refresh_token":"rotated-refresh"}"#;

        client
            .apply_authenticated_refresh_response(generation, http::StatusCode::OK, body)
            .unwrap();
        let tokens = client.get_tokens().unwrap().unwrap();
        assert_eq!(tokens.access_token, "rotated-access");
        assert_eq!(tokens.refresh_token.as_deref(), Some("rotated-refresh"));
    }

    #[test]
    fn inference_allowlist_is_method_and_path_exact() {
        assert!(is_allowed_inference_endpoint(
            &http::Method::POST,
            "/v1/chat/completions"
        ));
        assert!(is_allowed_inference_endpoint(
            &http::Method::GET,
            "/v1/models"
        ));
        assert!(is_allowed_inference_endpoint(
            &http::Method::POST,
            "/v1/systemone"
        ));
        assert!(!is_allowed_inference_endpoint(
            &http::Method::GET,
            "/v1/systemone"
        ));
        assert!(!is_allowed_inference_endpoint(
            &http::Method::POST,
            "/v1/models"
        ));
        assert!(!is_allowed_inference_endpoint(
            &http::Method::GET,
            "/protected/private_key"
        ));
        assert!(!is_allowed_inference_endpoint(
            &http::Method::POST,
            "/v1/chat/completions/extra"
        ));
    }

    #[tokio::test]
    async fn inference_budget_excludes_preflight_and_blocks_a_later_send() {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_json_response(
            200,
            serde_json::json!({
                "access_token": "fresh-access",
                "refresh_token": "fresh-refresh",
            }),
        );
        state.queue_json_response(200, serde_json::json!({ "object": "list", "data": [] }));
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(state.request_responder())
            .expect(2)
            .mount(&server)
            .await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        client
            .set_tokens(encoded_timing_token(0), Some("refresh-secret".to_string()))
            .unwrap();
        let send_budget = InferenceSendBudget::new(1).unwrap();
        let request = HttpRequest::get("/v1/models").body(Bytes::new()).unwrap();
        let response = client
            .send_inference_request_with_budget(request, send_budget.clone())
            .await
            .unwrap();
        assert_eq!(response.status(), http::StatusCode::OK);
        collect_response_body(response.into_body()).await.unwrap();
        assert_eq!(send_budget.remaining(), 0);

        let request = HttpRequest::get("/v1/models").body(Bytes::new()).unwrap();
        assert!(matches!(
            client
                .send_inference_request_with_budget(request, send_budget)
                .await,
            Err(Error::Other(message)) if message == "Inference request send budget exhausted"
        ));
        let logical = state.captured_requests();
        assert_eq!(logical.len(), 2);
        assert_eq!(logical[0]["target"], "/refresh");
        assert_eq!(logical[1]["target"], "/v1/models");
        assert_eq!(logical[1]["credential"]["value"], "fresh-access");
        server.verify().await;
    }

    #[tokio::test]
    async fn inference_transport_does_not_follow_redirects_outside_the_send_budget() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(ResponseTemplate::new(307).insert_header("location", "/redirected"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/redirected"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&server)
            .await;
        let client =
            OpenSecretClient::new_with_api_key(server.uri(), "api-key".to_string()).unwrap();
        let send_budget = InferenceSendBudget::new(2).unwrap();
        let request = HttpRequest::get("/v1/models").body(Bytes::new()).unwrap();
        assert!(matches!(
            client
                .send_inference_request_with_budget(request, send_budget.clone())
                .await,
            Err(Error::InvalidResponse(_))
        ));
        assert_eq!(send_budget.remaining(), 1);
        server.verify().await;
    }

    #[tokio::test]
    async fn explicit_inference_api_key_is_never_installed_as_client_state() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: None,
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(ResponseTemplate::new(503))
            .expect(1)
            .mount(&server)
            .await;
        let client = OpenSecretClient::new(server.uri()).unwrap();
        let request = HttpRequest::get("/v1/models").body(Bytes::new()).unwrap();

        assert!(client
            .send_inference_request_with_api_key(request, "per-request-secret".to_string())
            .await
            .is_err());
        assert!(client.session_manager.get_api_key().unwrap().is_none());
        let received = server.received_requests().await.unwrap();
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].url.path(), "/v3/session");
        assert_eq!(received[1].url.path(), "/v2/request");
        assert!(!received[1].headers.contains_key(header::AUTHORIZATION));
        assert!(!received[1].headers.contains_key(header::COOKIE));
        assert!(received[1].headers.contains_key("x-session-id"));
        assert!(!received[1]
            .body
            .windows(b"per-request-secret".len())
            .any(|window| window == b"per-request-secret"));
    }

    #[tokio::test]
    async fn superseded_bearer_during_session_establishment_is_never_sent() {
        let server = MockServer::start().await;
        mount_delayed_session_with_no_request(&server).await;
        let client = Arc::new(OpenSecretClient::new(server.uri()).unwrap());
        client
            .set_tokens("old-access".to_string(), Some("old-refresh".to_string()))
            .unwrap();

        let pending = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.get_user().await })
        };
        wait_until_session_establishment_is_in_flight(&server).await;
        client
            .set_tokens("new-access".to_string(), Some("new-refresh".to_string()))
            .unwrap();

        assert!(matches!(
            pending.await.unwrap(),
            Err(Error::Authentication(message))
                if message == "Credential changed before Transport V2 request admission"
        ));
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url.path(), "/v3/session");
    }

    #[tokio::test]
    async fn superseded_stored_api_key_during_session_establishment_is_never_sent() {
        let server = MockServer::start().await;
        mount_delayed_session_with_no_request(&server).await;
        let client = Arc::new(
            OpenSecretClient::new_with_api_key(server.uri(), "old-api-key".to_string()).unwrap(),
        );

        let pending = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.get_models().await })
        };
        wait_until_session_establishment_is_in_flight(&server).await;
        client.set_api_key("new-api-key".to_string()).unwrap();

        assert!(matches!(
            pending.await.unwrap(),
            Err(Error::Authentication(message))
                if message == "Credential changed before Transport V2 request admission"
        ));
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url.path(), "/v3/session");
    }

    #[tokio::test]
    async fn cleared_resumption_during_session_establishment_is_never_sent() {
        let server = MockServer::start().await;
        mount_delayed_session_with_no_request(&server).await;
        let client = Arc::new(OpenSecretClient::new(server.uri()).unwrap());
        client
            .set_tokens("old-access".to_string(), Some("old-refresh".to_string()))
            .unwrap();

        let pending = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.refresh_token().await })
        };
        wait_until_session_establishment_is_in_flight(&server).await;
        client.session_manager.clear_tokens().unwrap();

        assert!(matches!(
            pending.await.unwrap(),
            Err(Error::Authentication(message))
                if message == "Credential changed before Transport V2 request admission"
        ));
        let requests = server.received_requests().await.unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].url.path(), "/v3/session");
    }

    #[tokio::test]
    async fn concurrent_preflight_refreshes_once_before_sending_each_original_request_once() {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_json_response(
            200,
            serde_json::json!({
                "access_token": "fresh-access",
                "refresh_token": "fresh-refresh",
            }),
        );
        for _ in 0..2 {
            state.queue_json_response(
                200,
                serde_json::json!({
                    "object": "list",
                    "data": [],
                }),
            );
        }
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(state.request_responder())
            .expect(3)
            .mount(&server)
            .await;

        let client = OpenSecretClient::new(server.uri()).unwrap();
        client
            .set_tokens(encoded_timing_token(0), Some("refresh-secret".to_string()))
            .unwrap();
        let (first, second) = tokio::join!(client.get_models(), client.get_models());
        assert!(first.is_ok());
        assert!(second.is_ok());

        let logical = state.captured_requests();
        assert_eq!(logical.len(), 3);
        assert_eq!(logical[0]["target"], "/refresh");
        assert_eq!(logical[0]["credential"]["kind"], "resumption");
        assert_eq!(logical[0]["credential"]["value"], "refresh-secret");
        for request in &logical[1..] {
            assert_eq!(request["target"], "/v1/models");
            assert_eq!(request["credential"]["kind"], "bearer");
            assert_eq!(request["credential"]["value"], "fresh-access");
        }
        let outer = server.received_requests().await.unwrap();
        assert_eq!(outer.len(), 4);
        assert!(outer
            .iter()
            .all(|request| !request.headers.contains_key(header::AUTHORIZATION)));
        assert_eq!(
            client.get_access_token().unwrap().as_deref(),
            Some("fresh-access")
        );
    }

    #[tokio::test]
    async fn authenticated_post_send_failure_is_not_retried_or_repaired() {
        let server = MockServer::start().await;
        let state = TestV2ServerState::new();
        state.queue_json_response(401, serde_json::json!({ "error": "rejected" }));
        Mock::given(method("POST"))
            .and(path("/v3/session"))
            .respond_with(SessionResponder {
                state: Some(state.clone()),
                delay: None,
            })
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v2/request"))
            .respond_with(state.request_responder())
            .expect(1)
            .mount(&server)
            .await;

        let client =
            OpenSecretClient::new_with_api_key(server.uri(), "api-key".to_string()).unwrap();
        assert!(matches!(
            client.get_models().await,
            Err(Error::Api { status: 401, .. })
        ));
        assert_eq!(state.captured_requests().len(), 1);
        let outer = server.received_requests().await.unwrap();
        assert_eq!(outer.len(), 2);
        assert_eq!(outer[0].url.path(), "/v3/session");
        assert_eq!(outer[1].url.path(), "/v2/request");
    }

    #[test]
    fn inference_request_headers_preserve_logical_content_type_but_strip_outer_authority() {
        let mut headers = HttpHeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            "Bearer outer-secret".parse().unwrap(),
        );
        headers.insert(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=test".parse().unwrap(),
        );
        headers.insert(header::CONTENT_LENGTH, "123".parse().unwrap());
        headers.insert(header::CONTENT_ENCODING, "gzip".parse().unwrap());
        headers.insert(header::COOKIE, "session=outer-secret".parse().unwrap());
        headers.insert("forwarded", "for=192.0.2.1".parse().unwrap());
        headers.insert("via", "1.1 outer-proxy".parse().unwrap());
        headers.insert("x-forwarded-for", "192.0.2.1".parse().unwrap());
        headers.insert("x-forwarded-host", "outer.example".parse().unwrap());
        headers.insert("x-forwarded-proto", "https".parse().unwrap());
        headers.insert("x-session-id", "outer-session".parse().unwrap());
        headers.insert(ROUTING_KEY_HEADER, "outer-routing-key".parse().unwrap());
        headers.insert("x-client-metadata", "kept".parse().unwrap());
        headers.append("x-client-metadata", "also-kept".parse().unwrap());

        let sanitized = sanitize_inference_request_headers(&headers);

        assert_eq!(
            sanitized.get(header::CONTENT_TYPE).unwrap(),
            "multipart/form-data; boundary=test"
        );
        assert_eq!(
            sanitized
                .get_all("x-client-metadata")
                .iter()
                .map(|value| value.to_str().unwrap())
                .collect::<Vec<_>>(),
            ["kept", "also-kept"]
        );
        assert!(!sanitized.contains_key(header::AUTHORIZATION));
        assert!(!sanitized.contains_key(header::CONTENT_LENGTH));
        assert!(!sanitized.contains_key(header::CONTENT_ENCODING));
        assert!(!sanitized.contains_key(header::COOKIE));
        assert!(!sanitized.contains_key("forwarded"));
        assert!(!sanitized.contains_key("via"));
        assert!(!sanitized.contains_key("x-forwarded-for"));
        assert!(!sanitized.contains_key("x-forwarded-host"));
        assert!(!sanitized.contains_key("x-forwarded-proto"));
        assert!(!sanitized.contains_key("x-session-id"));
        assert!(!sanitized.contains_key(ROUTING_KEY_HEADER));
    }

    #[tokio::test]
    async fn response_events_reconstruct_status_headers_and_incremental_body() {
        let events = response_events(vec![
            Ok(ResponseEvent::Start {
                status: 206,
                headers: vec![LogicalHeader::new(
                    "content-type".to_string(),
                    "audio/mpeg".to_string(),
                )
                .unwrap()],
            }),
            Ok(ResponseEvent::Chunk(Bytes::from_static(b"abc"))),
            Ok(ResponseEvent::Chunk(Bytes::from_static(b"def"))),
            Ok(ResponseEvent::End),
        ]);

        let response = response_from_events(events, None).await.unwrap();
        assert_eq!(response.status(), http::StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE).unwrap(),
            "audio/mpeg"
        );
        assert_eq!(
            collect_response_body(response.into_body()).await.unwrap(),
            Bytes::from_static(b"abcdef")
        );
    }

    #[tokio::test]
    async fn response_error_record_is_not_mistaken_for_clean_eof() {
        let events = response_events(vec![
            Ok(ResponseEvent::Start {
                status: 200,
                headers: Vec::new(),
            }),
            Ok(ResponseEvent::Chunk(Bytes::from_static(b"partial"))),
            Ok(ResponseEvent::Error {
                code: "provider_failed".to_string(),
            }),
        ]);

        let response = response_from_events(events, None).await.unwrap();
        let error = collect_response_body(response.into_body())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("provider_failed"));
    }

    #[tokio::test]
    async fn response_without_authenticated_terminal_is_rejected() {
        let events = response_events(vec![
            Ok(ResponseEvent::Start {
                status: 200,
                headers: Vec::new(),
            }),
            Ok(ResponseEvent::Chunk(Bytes::from_static(b"partial"))),
        ]);

        let response = response_from_events(events, None).await.unwrap();
        let error = collect_response_body(response.into_body())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("authenticated finality"));
    }

    #[test]
    fn endpoint_builders_encode_query_values() {
        let params = ConversationsListParams {
            limit: Some(25),
            after: Some(Uuid::nil()),
            order: Some("desc".to_string()),
            project_id: None,
            unassigned_project: Some(true),
            pinned: Some(false),
        };
        let endpoint = build_conversations_endpoint(Some(&params));

        assert!(endpoint.starts_with("/v1/conversations?"));
        assert!(endpoint.contains("limit=25"));
        assert!(endpoint.contains("after=00000000%2D0000%2D0000%2D0000%2D000000000000"));
        assert!(endpoint.contains("order=desc"));
        assert!(endpoint.contains("unassigned_project=true"));
        assert!(endpoint.contains("pinned=false"));
    }

    #[tokio::test]
    async fn empty_conversation_updates_still_fail_before_network_use() {
        let client = OpenSecretClient::new("http://127.0.0.1:1").unwrap();

        assert!(matches!(
            client
                .update_conversation(Uuid::nil(), ConversationUpdateRequest::default())
                .await,
            Err(Error::Configuration(message))
                if message.contains("at least one field")
        ));
        assert!(matches!(
            client
                .update_conversation_project(
                    Uuid::nil(),
                    ConversationProjectUpdateRequest::default(),
                )
                .await,
            Err(Error::Configuration(message))
                if message.contains("at least one field")
        ));
    }

    #[test]
    fn agent_sse_parser_preserves_typed_message_and_reaction_ids() {
        let message_id = Uuid::new_v4();
        let message = format!(r#"{{"message_id":"{message_id}","message":"hello"}}"#);
        match parse_agent_sse_event("agent.message", &message)
            .unwrap()
            .unwrap()
        {
            AgentSseEvent::Message(event) => {
                assert_eq!(event.message_id, message_id);
                assert_eq!(event.message, "hello");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        let item_id = Uuid::new_v4();
        let reaction = format!(r#"{{"item_id":"{item_id}","emoji":"👍"}}"#);
        match parse_agent_sse_event("agent.reaction", &reaction)
            .unwrap()
            .unwrap()
        {
            AgentSseEvent::Reaction(event) => {
                assert_eq!(event.item_id, item_id);
                assert_eq!(event.emoji, "👍");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        assert!(parse_agent_sse_event("unknown", "{}").is_none());
    }
}

#[cfg(test)]
mod recovery_tests;

#[cfg(test)]
mod passkey_tests;

#[cfg(test)]
mod client_app_tests;

#[cfg(test)]
mod managed_host_tests;

#[cfg(test)]
mod release_verification_tests;
