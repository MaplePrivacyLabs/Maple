use std::{
    convert::Infallible,
    future::poll_fn,
    io,
    num::NonZeroUsize,
    pin::Pin,
    str::FromStr,
    sync::Arc,
    time::{Duration, Instant},
};

use async_stream::try_stream;
use aws_nitro_enclaves_nsm_api::api::Request as NsmRequest;
use axum::{
    body::{to_bytes, Body, Bytes, HttpBody},
    extract::State,
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::post,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_bytes::ByteBuf;
use tower::ServiceExt;
use x25519_dalek::{EphemeralSecret, PublicKey};

use crate::{
    web::{
        attestation_routes::{generate_attestation_document, NsmLane},
        encryption_middleware::TransportSession,
    },
    ApiError, AppState,
};

use super::{
    crypto::{
        attestation_user_data, derive_server_session, CryptoError, HandshakeTranscript, SessionId,
        SessionSecrets, HANDSHAKE_CHALLENGE_BYTES, MIN_REQUEST_RECORD_BYTES, RECORD_TAG_BYTES,
        X25519_PUBLIC_KEY_BYTES,
    },
    diagnostics::{
        Diagnostics, DispatchGuard, Outcome, ReleaseVerificationReport, RequestDiagnostics, Stage,
        TerminalGuard, RELEASE_VERIFICATION_HEADER,
    },
    envelope::{
        EnvelopeError, LogicalHeader, RequestEnvelope, RequestId, MAX_ENCODED_REQUEST_BYTES,
        REQUEST_ID_BYTES, VERSION,
    },
    framing::{
        frame_ciphertext, FramingError, ResponseRecord, ResponseStart, MAX_RESPONSE_CHUNK_BYTES,
    },
    handshake_v3::{self, answer_client_hello, HandshakeAnswer, HandshakeError},
    session::{ReplayBudget, ReplayError, Session, SessionError, SessionStore, SessionStoreError},
};

const SESSION_LIFETIME: Duration = Duration::from_secs(60 * 60);
const SESSION_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(60);
const MAX_SESSION_REQUEST_BYTES: usize = 4 * 1024;
// An X25519MLKEM768 client hello is about 1.8 KiB; the cap leaves room for
// more key shares in the same list.
const MAX_V3_SESSION_REQUEST_BYTES: usize = 16 * 1024;
const MAX_SESSIONS: usize = 2_097_152;
const MAX_REPLAY_IDS_PER_SESSION: usize = 1_048_576;
const MAX_REPLAY_IDS_PROCESS_WIDE: usize = 16_777_216;
const MAX_REQUEST_RECORD_BYTES: usize =
    REQUEST_ID_BYTES + MAX_ENCODED_REQUEST_BYTES + RECORD_TAG_BYTES;

const SESSION_ID_HEADER: HeaderName = HeaderName::from_static("x-session-id");
const ROUTING_KEY_HEADER: HeaderName = HeaderName::from_static("x-opensecret-routing-key");
const RELEASE_VERIFICATION_HEADER_NAME: HeaderName =
    HeaderName::from_static(RELEASE_VERIFICATION_HEADER);
const OUTER_CONTENT_TYPE: HeaderValue = HeaderValue::from_static("application/octet-stream");

#[derive(Clone)]
pub(crate) struct TransportV2Gateway {
    sessions: Arc<SessionStore>,
    session_state: Arc<SessionGatewayState>,
    request_state: Arc<RequestGatewayState>,
}

struct SessionGatewayState {
    app_state: Arc<AppState>,
    sessions: Arc<SessionStore>,
    replay_budget: Arc<ReplayBudget>,
}

struct RequestGatewayState {
    application: Router<()>,
    sessions: Arc<SessionStore>,
    diagnostics: Arc<Diagnostics>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct CreateSessionRequest {
    version: u8,
    challenge: String,
    client_public_key: String,
}

#[derive(Debug, Serialize)]
struct CreateSessionResponse {
    version: u8,
    session_id: String,
    attestation_document: String,
    expires_in_seconds: u64,
}

#[derive(Debug, Serialize)]
struct CreateSessionV3Response {
    version: u8,
    server_hello: String,
    session_id: String,
    attestation_document: String,
    expires_in_seconds: u64,
}

impl CreateSessionV3Response {
    fn new(server_hello: &[u8], session_id: SessionId, attestation_document: &[u8]) -> Self {
        Self {
            version: handshake_v3::VERSION,
            server_hello: STANDARD.encode(server_hello),
            session_id: session_id.to_string(),
            attestation_document: STANDARD.encode(attestation_document),
            expires_in_seconds: SESSION_LIFETIME.as_secs(),
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum OuterError {
    BadRequest,
    SessionNotFound,
    RequestDecryptionFailed,
    PayloadTooLarge,
    UnsupportedMediaType,
    Unavailable,
    ResponseStartFailed,
}

impl OuterError {
    const fn status(self) -> StatusCode {
        match self {
            Self::BadRequest | Self::SessionNotFound | Self::RequestDecryptionFailed => {
                StatusCode::BAD_REQUEST
            }
            Self::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Self::UnsupportedMediaType => StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Self::Unavailable | Self::ResponseStartFailed => StatusCode::SERVICE_UNAVAILABLE,
        }
    }

    const fn stage(self) -> Stage {
        match self {
            Self::RequestDecryptionFailed => Stage::EnvelopeDecode,
            Self::ResponseStartFailed => Stage::EncryptedResponse,
            _ => Stage::Admission,
        }
    }

    const fn diagnostic_reason(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::SessionNotFound => "session_not_found",
            Self::RequestDecryptionFailed => "request_decryption_failed",
            Self::PayloadTooLarge => "payload_too_large",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::Unavailable => "unavailable",
            Self::ResponseStartFailed => "response_start_failed",
        }
    }
}

impl IntoResponse for OuterError {
    fn into_response(self) -> Response {
        let status = self.status();
        let mut response = (status, "transport request rejected").into_response();
        let recovery_code = match self {
            Self::SessionNotFound => Some(crate::SESSION_NOT_FOUND_ERROR_CODE),
            Self::RequestDecryptionFailed => Some("request_decryption_failed"),
            _ => None,
        };
        if let Some(code) = recovery_code {
            response.headers_mut().insert(
                crate::ERROR_CONTRACT_HEADER,
                HeaderValue::from_static(crate::ERROR_CONTRACT_VERSION),
            );
            response
                .headers_mut()
                .insert(crate::ERROR_CODE_HEADER, HeaderValue::from_static(code));
        }
        response
    }
}

impl TransportV2Gateway {
    pub(crate) fn new(app_state: Arc<AppState>, application: Router<()>) -> Self {
        let replay_budget = Arc::new(ReplayBudget::new(
            NonZeroUsize::new(MAX_REPLAY_IDS_PROCESS_WIDE)
                .expect("transport-v2 replay capacity must be non-zero"),
        ));
        let sessions = Arc::new(SessionStore::new(
            NonZeroUsize::new(MAX_SESSIONS)
                .expect("transport-v2 session capacity must be non-zero"),
        ));
        Self {
            sessions: Arc::clone(&sessions),
            session_state: Arc::new(SessionGatewayState {
                app_state,
                sessions: Arc::clone(&sessions),
                replay_budget,
            }),
            request_state: Arc::new(RequestGatewayState {
                application,
                sessions,
                diagnostics: Arc::new(Diagnostics::from_env()),
            }),
        }
    }

    pub(crate) fn router(&self) -> Router<()> {
        Router::new()
            .merge(
                Router::new()
                    .route("/v2/session", post(create_session))
                    .route("/v3/session", post(create_session_v3))
                    .with_state(Arc::clone(&self.session_state)),
            )
            .merge(
                Router::new()
                    .route("/v2/request", post(dispatch_request))
                    .with_state(Arc::clone(&self.request_state)),
            )
    }

    pub(crate) async fn run_maintenance(&self) -> Infallible {
        let mut interval = tokio::time::interval(SESSION_MAINTENANCE_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            purge_expired_sessions(&self.sessions, Instant::now());
            self.request_state.diagnostics.emit_aggregate();
        }
    }
}

fn purge_expired_sessions(sessions: &SessionStore, now: Instant) {
    match sessions.purge_expired(now) {
        Ok(removed) if removed > 0 => {
            tracing::info!(removed, "purged expired transport-v2 sessions");
        }
        Ok(_) => {}
        Err(error) => {
            tracing::error!(?error, "failed to purge expired transport-v2 sessions");
        }
    }
}

async fn create_session(
    State(state): State<Arc<SessionGatewayState>>,
    request: Request<Body>,
) -> Result<Json<CreateSessionResponse>, OuterError> {
    let SessionRequest { routing_key, body } =
        read_session_request(request, MAX_SESSION_REQUEST_BYTES).await?;
    let payload: CreateSessionRequest =
        serde_json::from_slice(&body).map_err(|_| OuterError::BadRequest)?;
    if payload.version != VERSION {
        return Err(OuterError::BadRequest);
    }

    let challenge = decode_canonical_fixed::<HANDSHAKE_CHALLENGE_BYTES>(&payload.challenge)?;
    if challenge != routing_key {
        return Err(OuterError::BadRequest);
    }
    let client_public_key =
        decode_canonical_fixed::<X25519_PUBLIC_KEY_BYTES>(&payload.client_public_key)?;

    // Reject full-store handshakes before burning X25519/NSM work.
    if !state
        .sessions
        .has_capacity()
        .map_err(map_session_insert_error)?
    {
        return Err(OuterError::Unavailable);
    }

    let server_secret = EphemeralSecret::random();
    let server_public_key = PublicKey::from(&server_secret).to_bytes();
    let transcript = HandshakeTranscript::new(challenge, client_public_key, server_public_key);
    let secrets =
        derive_server_session(server_secret, &transcript).map_err(|_| OuterError::BadRequest)?;
    let session_id = secrets.session_id();

    let attestation_document = generate_attestation_document(
        Arc::clone(&state.app_state),
        NsmLane::SessionHandshake,
        NsmRequest::Attestation {
            user_data: Some(ByteBuf::from(attestation_user_data(&client_public_key))),
            public_key: Some(ByteBuf::from(server_public_key.to_vec())),
            nonce: Some(ByteBuf::from(challenge.to_vec())),
        },
    )
    .await
    .map_err(|_| OuterError::Unavailable)?;

    store_session(&state.sessions, &state.replay_budget, secrets, challenge)?;

    Ok(Json(CreateSessionResponse {
        version: VERSION,
        session_id: session_id.to_string(),
        attestation_document: STANDARD.encode(attestation_document),
        expires_in_seconds: SESSION_LIFETIME.as_secs(),
    }))
}

async fn create_session_v3(
    State(state): State<Arc<SessionGatewayState>>,
    request: Request<Body>,
) -> Result<Json<CreateSessionV3Response>, OuterError> {
    let answer = accept_v3_client_hello(request).await?;
    let session_id = answer.secrets.session_id();

    // Reject full-store handshakes before burning NSM work.
    if !state
        .sessions
        .has_capacity()
        .map_err(map_session_insert_error)?
    {
        return Err(OuterError::Unavailable);
    }

    let attestation_document = generate_attestation_document(
        Arc::clone(&state.app_state),
        NsmLane::SessionHandshake,
        v3_attestation_request(&answer),
    )
    .await
    .map_err(|_| OuterError::Unavailable)?;

    store_session(
        &state.sessions,
        &state.replay_budget,
        answer.secrets,
        answer.challenge,
    )?;

    Ok(Json(CreateSessionV3Response::new(
        &answer.server_hello,
        session_id,
        &attestation_document,
    )))
}

/// The `/v3/session` steps before the attestation document: the outer checks
/// and the handshake itself, which matches the challenge to the routing key.
async fn accept_v3_client_hello(request: Request<Body>) -> Result<HandshakeAnswer, OuterError> {
    let SessionRequest { routing_key, body } =
        read_session_request(request, MAX_V3_SESSION_REQUEST_BYTES).await?;
    // The handshake hashes `body` exactly as read; it must never be re-encoded.
    answer_client_hello(&body, &routing_key).map_err(map_handshake_error)
}

/// A V3 attestation binds the handshake through `user_data` alone. The enclave
/// has no single public key to attest, so `public_key` stays unset and the
/// document carries it as CBOR null.
fn v3_attestation_request(answer: &HandshakeAnswer) -> NsmRequest {
    NsmRequest::Attestation {
        user_data: Some(ByteBuf::from(answer.attestation_user_data.clone())),
        public_key: None,
        nonce: Some(ByteBuf::from(answer.challenge.to_vec())),
    }
}

struct SessionRequest {
    routing_key: [u8; HANDSHAKE_CHALLENGE_BYTES],
    body: Bytes,
}

/// The outer checks every session handshake makes before it parses a body,
/// followed by a body read capped at `maximum` bytes.
async fn read_session_request(
    request: Request<Body>,
    maximum: usize,
) -> Result<SessionRequest, OuterError> {
    require_content_type(request.headers(), "application/json")?;
    reject_forbidden_outer_headers(request.headers())?;
    if request.uri().query().is_some() {
        return Err(OuterError::BadRequest);
    }
    let routing_key = parse_outer_routing_key(request.headers())?;
    reject_declared_oversize(request.headers(), maximum)?;
    let body = read_bounded_body(request.into_body(), maximum).await?;
    Ok(SessionRequest { routing_key, body })
}

fn store_session(
    sessions: &SessionStore,
    replay_budget: &Arc<ReplayBudget>,
    secrets: SessionSecrets,
    challenge: [u8; HANDSHAKE_CHALLENGE_BYTES],
) -> Result<(), OuterError> {
    let session = Arc::new(
        Session::new(
            secrets,
            challenge,
            SESSION_LIFETIME,
            NonZeroUsize::new(MAX_REPLAY_IDS_PER_SESSION)
                .expect("transport-v2 per-session replay capacity must be non-zero"),
            Arc::clone(replay_budget),
        )
        .map_err(|_| OuterError::Unavailable)?,
    );
    sessions.insert(session).map_err(map_session_insert_error)
}

async fn dispatch_request(
    State(state): State<Arc<RequestGatewayState>>,
    request: Request<Body>,
) -> Result<Response, OuterError> {
    let result = dispatch_request_inner(&state, request).await;
    // A failed response start is already recorded with its route by
    // `encrypted_response`; recording it again here would double-count it under
    // `route=unknown`.
    if let Some(error) = result
        .as_ref()
        .err()
        .filter(|error| !matches!(error, OuterError::ResponseStartFailed))
    {
        state.diagnostics.record(
            error.stage(),
            RequestDiagnostics::unknown(),
            Outcome::Rejected,
            Some(error.diagnostic_reason()),
            Some(error.status().as_u16()),
        );
    }
    result
}

async fn dispatch_request_inner(
    state: &RequestGatewayState,
    request: Request<Body>,
) -> Result<Response, OuterError> {
    require_content_type(request.headers(), "application/octet-stream")?;
    reject_forbidden_outer_headers(request.headers())?;
    if request.uri().query().is_some() {
        return Err(OuterError::BadRequest);
    }
    let session_id = parse_outer_session_id(request.headers())?;
    let routing_key = parse_outer_routing_key(request.headers())?;
    reject_declared_oversize(request.headers(), MAX_REQUEST_RECORD_BYTES)?;

    // Reject arbitrary session IDs before accepting a potentially large upload.
    // Drop this short-lived reference immediately so a slow or abandoned body
    // cannot pin the session. Admission still performs an authoritative lookup
    // after the body is collected, since the session may expire or disappear in
    // the meantime.
    drop(get_routed_session(
        &state.sessions,
        session_id,
        &routing_key,
    )?);
    let record = read_bounded_body(request.into_body(), MAX_REQUEST_RECORD_BYTES).await?;
    if record.len() < MIN_REQUEST_RECORD_BYTES {
        return Err(OuterError::BadRequest);
    }

    // The body arrives before the session is retained. A slow or abandoned
    // upload therefore cannot pin session state.
    let session = get_routed_session(&state.sessions, session_id, &routing_key)?;
    let (admitted, plaintext) = session
        .open_and_admit(&record)
        .map_err(map_admission_error)?;
    drop(record);
    state.diagnostics.record(
        Stage::Admission,
        RequestDiagnostics::unknown(),
        Outcome::Admitted,
        None,
        None,
    );

    let envelope = match RequestEnvelope::decode_owned(admitted.request_id(), plaintext) {
        Ok(envelope) => envelope,
        Err(_) => {
            state.diagnostics.record(
                Stage::EnvelopeDecode,
                RequestDiagnostics::unknown(),
                Outcome::Rejected,
                Some("invalid_envelope"),
                None,
            );
            return encrypted_response(
                admitted,
                ApiError::BadRequest.into_response(),
                Arc::clone(&state.diagnostics),
                RequestDiagnostics::unknown(),
            );
        }
    };
    let request_diagnostics =
        RequestDiagnostics::from_envelope(envelope.method(), envelope.target());
    state.diagnostics.record(
        Stage::EnvelopeDecode,
        request_diagnostics,
        Outcome::Decoded,
        None,
        None,
    );
    let mut application_request =
        match build_application_request(envelope, admitted.session_id(), admitted.request_id()) {
            Ok(request) => request,
            Err(_) => {
                state.diagnostics.record(
                    Stage::EnvelopeDecode,
                    request_diagnostics,
                    Outcome::Rejected,
                    Some("invalid_logical_request"),
                    None,
                );
                return encrypted_response(
                    admitted,
                    ApiError::BadRequest.into_response(),
                    Arc::clone(&state.diagnostics),
                    request_diagnostics,
                );
            }
        };
    if let Some(report) = take_release_verification_report(application_request.headers_mut()) {
        if admitted.claim_release_verification_report() {
            state.diagnostics.record_release_verification(&report);
        }
    }

    state.diagnostics.record(
        Stage::InnerDispatch,
        request_diagnostics,
        Outcome::Dispatched,
        None,
        None,
    );
    let in_flight = DispatchGuard::new(
        Arc::clone(&state.diagnostics),
        request_diagnostics,
        application_request.extensions_mut(),
    );
    let response = state
        .application
        .clone()
        .oneshot(application_request)
        .await
        .expect("Axum Router has an infallible service error");
    let inner_status = response.status().as_u16();
    in_flight.complete(inner_status, response.headers());
    let outcome = Outcome::from_inner_status(inner_status);
    let request_diagnostics = request_diagnostics.with_inner_status(inner_status);
    state.diagnostics.record(
        Stage::LogicalResponse,
        request_diagnostics,
        outcome,
        None,
        None,
    );
    encrypted_response(
        admitted,
        response,
        Arc::clone(&state.diagnostics),
        request_diagnostics,
    )
}

fn build_application_request(
    envelope: RequestEnvelope,
    session_id: SessionId,
    request_id: RequestId,
) -> Result<Request<Body>, EnvelopeError> {
    let parts = envelope.into_parts();
    let method =
        Method::from_bytes(parts.method.as_bytes()).map_err(|_| EnvelopeError::InvalidMethod)?;
    let uri = Uri::from_str(&parts.target).map_err(|_| EnvelopeError::InvalidTarget)?;
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .body(parts.body.map_or_else(Body::empty, Body::from))
        .map_err(|_| EnvelopeError::InvalidTarget)?;
    for logical_header in parts.headers {
        let name = HeaderName::from_bytes(logical_header.name().as_bytes())
            .map_err(|_| EnvelopeError::InvalidHeaderName)?;
        let value = HeaderValue::from_str(logical_header.value())
            .map_err(|_| EnvelopeError::InvalidHeaderValue)?;
        request.headers_mut().append(name, value);
    }
    request
        .extensions_mut()
        .insert(TransportSession::new(session_id));
    request.extensions_mut().insert(request_id);
    if let Some(credential) = parts.credential {
        request.extensions_mut().insert(credential);
    }
    if let Some(cache_namespace_root) = parts.cache_namespace_root {
        request.extensions_mut().insert(cache_namespace_root);
    }
    Ok(request)
}

/// Extract and strip all `x-maple-release-verification` logical headers before
/// inner dispatch. Multiple headers or non-UTF-8 bytes collapse to `other`.
fn take_release_verification_report(headers: &mut HeaderMap) -> Option<ReleaseVerificationReport> {
    let mut values = headers.get_all(&RELEASE_VERIFICATION_HEADER_NAME).iter();
    let first = values.next()?;
    let has_multiple = values.next().is_some();
    let report = if has_multiple {
        ReleaseVerificationReport::other()
    } else {
        match first.to_str() {
            Ok(raw) => ReleaseVerificationReport::parse(raw),
            Err(_) => ReleaseVerificationReport::other(),
        }
    };
    headers.remove(&RELEASE_VERIFICATION_HEADER_NAME);
    Some(report)
}

fn encrypted_response(
    admitted: super::session::AdmittedRequest,
    mut response: Response,
    diagnostics: Arc<Diagnostics>,
    request: RequestDiagnostics,
) -> Result<Response, OuterError> {
    let response_start = ResponseStart::new(
        response.status().as_u16(),
        logical_response_headers(response.headers()),
    );
    let (start, mut body, request) = match response_start {
        Ok(start) => (
            start,
            std::mem::replace(response.body_mut(), Body::empty()),
            request,
        ),
        Err(_) => {
            // Once a request has authenticated and claimed replay state, every
            // representable application failure stays inside the encrypted
            // channel. An oversized or invalid internal response head therefore
            // becomes a minimal encrypted 500 rather than a plaintext outer 503.
            let start = ResponseStart::new(StatusCode::INTERNAL_SERVER_ERROR.as_u16(), Vec::new())
                .expect("a headerless 500 is a valid transport response start");
            let request = request.with_inner_status(start.status());
            diagnostics.record(
                Stage::EncryptedResponse,
                request,
                Outcome::Fallback,
                Some("invalid_response_head"),
                None,
            );
            (start, Body::empty(), request)
        }
    };
    let start = ResponseRecord::Start(start);
    let mut writer = match admitted.begin_response() {
        Ok(writer) => writer,
        Err(_) => {
            diagnostics.record(
                Stage::EncryptedResponse,
                request,
                Outcome::StartFailed,
                Some("sealer_unavailable"),
                Some(OuterError::ResponseStartFailed.status().as_u16()),
            );
            return Err(OuterError::ResponseStartFailed);
        }
    };
    let start = match seal_framed(&mut writer, start) {
        Ok(start) => start,
        Err(_) => {
            diagnostics.record(
                Stage::EncryptedResponse,
                request,
                Outcome::StartFailed,
                Some("seal_failed"),
                Some(OuterError::ResponseStartFailed.status().as_u16()),
            );
            return Err(OuterError::ResponseStartFailed);
        }
    };
    diagnostics.record(
        Stage::EncryptedResponse,
        request,
        Outcome::Started,
        None,
        None,
    );
    let mut terminal = TerminalGuard::new(Arc::clone(&diagnostics), request);
    let stream = try_stream! {
        yield Bytes::from(start);
        while let Some(frame) = poll_fn(|context| Pin::new(&mut body).poll_frame(context)).await {
            let frame = match frame {
                Ok(frame) => frame,
                Err(_) => {
                    let error = match seal_framed(
                        &mut writer,
                        ResponseRecord::Error {
                            code: "application_body_failed".to_string(),
                        },
                    ) {
                        Ok(error) => error,
                        Err(seal) => {
                            terminal.finish(Outcome::Failed, Some("application_body_failed"));
                            Err(io_error(seal))?
                        }
                    };
                    terminal.finish(Outcome::Failed, Some("application_body_failed"));
                    yield Bytes::from(error);
                    return;
                }
            };
            match frame.into_data() {
                Ok(bytes) => {
                    for chunk in bytes.chunks(MAX_RESPONSE_CHUNK_BYTES) {
                        let encrypted = match seal_framed(
                            &mut writer,
                            ResponseRecord::Chunk(Bytes::copy_from_slice(chunk)),
                        ) {
                            Ok(encrypted) => encrypted,
                            Err(seal) => {
                                terminal.finish(Outcome::Failed, Some("seal_failed"));
                                Err(io_error(seal))?
                            }
                        };
                        yield Bytes::from(encrypted);
                    }
                }
                Err(frame) => {
                    let code = if frame.is_trailers() {
                        "application_trailers_unsupported"
                    } else {
                        "application_frame_unsupported"
                    };
                    let error = match seal_framed(
                        &mut writer,
                        ResponseRecord::Error {
                            code: code.to_string(),
                        },
                    ) {
                        Ok(error) => error,
                        Err(seal) => {
                            terminal.finish(Outcome::Failed, Some(code));
                            Err(io_error(seal))?
                        }
                    };
                    terminal.finish(Outcome::Failed, Some(code));
                    yield Bytes::from(error);
                    return;
                }
            }
        }
        let end = match seal_framed(&mut writer, ResponseRecord::End) {
            Ok(end) => end,
            Err(seal) => {
                terminal.finish(Outcome::Failed, Some("seal_failed"));
                Err(io_error(seal))?
            }
        };
        terminal.finish(Outcome::Ended, None);
        yield Bytes::from(end);
    };

    let mut outer = Response::new(stream_body(stream));
    *outer.status_mut() = StatusCode::OK;
    outer
        .headers_mut()
        .insert(header::CONTENT_TYPE, OUTER_CONTENT_TYPE);
    outer
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    outer.headers_mut().insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(outer)
}

fn seal_framed(
    writer: &mut super::session::ResponseWriter,
    record: ResponseRecord,
) -> Result<Vec<u8>, SealFrameError> {
    let plaintext = record.encode()?;
    let ciphertext = writer.seal_next(&plaintext)?;
    Ok(frame_ciphertext(&ciphertext)?)
}

#[derive(Debug, thiserror::Error)]
enum SealFrameError {
    #[error(transparent)]
    Framing(#[from] FramingError),
    #[error(transparent)]
    Crypto(#[from] CryptoError),
}

fn io_error(error: SealFrameError) -> io::Error {
    io::Error::other(error)
}

fn logical_response_headers(headers: &HeaderMap) -> Vec<LogicalHeader> {
    headers
        .iter()
        .filter_map(|(name, value)| {
            let value = value.to_str().ok()?;
            LogicalHeader::new(name.as_str().to_string(), value.to_string()).ok()
        })
        .collect()
}

fn require_content_type(headers: &HeaderMap, expected: &str) -> Result<(), OuterError> {
    let values = headers.get_all(header::CONTENT_TYPE);
    let mut values = values.iter();
    let Some(actual) = values.next() else {
        return Err(OuterError::UnsupportedMediaType);
    };
    if values.next().is_some() || actual.as_bytes() != expected.as_bytes() {
        return Err(OuterError::UnsupportedMediaType);
    }
    Ok(())
}

fn reject_forbidden_outer_headers(headers: &HeaderMap) -> Result<(), OuterError> {
    for name in [
        header::AUTHORIZATION,
        HeaderName::from_static("proxy-authorization"),
        header::COOKIE,
        header::CONTENT_ENCODING,
    ] {
        if headers.contains_key(name) {
            return Err(OuterError::BadRequest);
        }
    }
    Ok(())
}

fn reject_declared_oversize(headers: &HeaderMap, maximum: usize) -> Result<(), OuterError> {
    let values = headers.get_all(header::CONTENT_LENGTH);
    let mut values = values.iter();
    let Some(value) = values.next() else {
        return Ok(());
    };
    if values.next().is_some() {
        return Err(OuterError::BadRequest);
    }
    let declared = value
        .to_str()
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .ok_or(OuterError::BadRequest)?;
    if declared > maximum {
        return Err(OuterError::PayloadTooLarge);
    }
    Ok(())
}

async fn read_bounded_body(body: Body, maximum: usize) -> Result<Bytes, OuterError> {
    to_bytes(body, maximum)
        .await
        .map_err(|_| OuterError::PayloadTooLarge)
}

fn parse_outer_session_id(headers: &HeaderMap) -> Result<SessionId, OuterError> {
    let values = headers.get_all(&SESSION_ID_HEADER);
    let mut values = values.iter();
    let Some(value) = values.next() else {
        return Err(OuterError::BadRequest);
    };
    if values.next().is_some() {
        return Err(OuterError::BadRequest);
    }
    value
        .to_str()
        .ok()
        .and_then(|value| SessionId::from_str(value).ok())
        .ok_or(OuterError::BadRequest)
}

fn parse_outer_routing_key(
    headers: &HeaderMap,
) -> Result<[u8; HANDSHAKE_CHALLENGE_BYTES], OuterError> {
    let values = headers.get_all(&ROUTING_KEY_HEADER);
    let mut values = values.iter();
    let value = values.next().ok_or(OuterError::BadRequest)?;
    if values.next().is_some() {
        return Err(OuterError::BadRequest);
    }
    let value = value.to_str().map_err(|_| OuterError::BadRequest)?;
    decode_canonical_fixed(value)
}

fn get_routed_session(
    sessions: &SessionStore,
    session_id: SessionId,
    routing_key: &[u8; HANDSHAKE_CHALLENGE_BYTES],
) -> Result<Arc<Session>, OuterError> {
    let session = sessions.get(session_id).map_err(map_session_lookup_error)?;
    if !session.matches_routing_key(routing_key) {
        return Err(OuterError::BadRequest);
    }
    Ok(session)
}

fn decode_canonical_fixed<const N: usize>(encoded: &str) -> Result<[u8; N], OuterError> {
    let decoded = STANDARD
        .decode(encoded.as_bytes())
        .map_err(|_| OuterError::BadRequest)?;
    let bytes: [u8; N] = decoded.try_into().map_err(|_| OuterError::BadRequest)?;
    if STANDARD.encode(bytes) != encoded {
        return Err(OuterError::BadRequest);
    }
    Ok(bytes)
}

/// Bad client input gets the plain opaque `400`; a fault inside the enclave
/// gets the same `503` as the other session-creation failures.
fn map_handshake_error(error: HandshakeError) -> OuterError {
    match error {
        HandshakeError::Rejected => OuterError::BadRequest,
        HandshakeError::Internal => OuterError::Unavailable,
    }
}

fn map_session_insert_error(error: SessionStoreError) -> OuterError {
    match error {
        SessionStoreError::Collision
        | SessionStoreError::Full
        | SessionStoreError::Unavailable
        | SessionStoreError::Expired
        | SessionStoreError::Missing => OuterError::Unavailable,
    }
}

fn map_session_lookup_error(error: SessionStoreError) -> OuterError {
    match error {
        SessionStoreError::Missing | SessionStoreError::Expired => OuterError::SessionNotFound,
        SessionStoreError::Collision | SessionStoreError::Full | SessionStoreError::Unavailable => {
            OuterError::Unavailable
        }
    }
}

fn map_admission_error(error: SessionError) -> OuterError {
    match error {
        SessionError::Expired => OuterError::SessionNotFound,
        // open_and_admit authenticates the incoming record before claiming its
        // replay ID. No application work has run when this rejection occurs.
        SessionError::Crypto(CryptoError::Authentication) => OuterError::RequestDecryptionFailed,
        SessionError::Replay(ReplayError::GlobalCapacity | ReplayError::Unavailable) => {
            OuterError::Unavailable
        }
        SessionError::Replay(ReplayError::Duplicate | ReplayError::SessionCapacity)
        | SessionError::Crypto(_) => OuterError::BadRequest,
        SessionError::InvalidLifetime => OuterError::Unavailable,
    }
}

fn stream_body(stream: impl Stream<Item = Result<Bytes, io::Error>> + Send + 'static) -> Body {
    Body::from_stream(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::any;
    use futures_util::stream;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::provider_cache::CacheNamespaceRoot;
    use crate::transport_v2::{
        crypto::{derive_client_session, SessionSecrets},
        envelope::{Credential, CredentialKind},
        handshake_v3::test_client::ClientHello,
    };

    include!("oauth_callback_tests.rs");
    include!("client_app_tests.rs");
    include!("release_verification_tests.rs");
    include!("release_verification_wire_tests.rs");
    include!("recovery_transport_tests.rs");
    include!("managed_host_transport_tests.rs");

    struct TestSession {
        client: SessionSecrets,
        server: Arc<Session>,
        routing_key: [u8; HANDSHAKE_CHALLENGE_BYTES],
    }

    fn test_session(marker: u8) -> TestSession {
        test_session_with_limits(marker, Duration::from_secs(60), 64, 128)
    }

    fn test_session_with_limits(
        marker: u8,
        lifetime: Duration,
        replay_capacity: usize,
        process_capacity: usize,
    ) -> TestSession {
        let client_secret = EphemeralSecret::random();
        let client_public_key = PublicKey::from(&client_secret).to_bytes();
        let server_secret = EphemeralSecret::random();
        let server_public_key = PublicKey::from(&server_secret).to_bytes();
        let transcript =
            HandshakeTranscript::new([marker; 32], client_public_key, server_public_key);
        let client = derive_client_session(client_secret, &transcript).unwrap();
        let server_secrets = derive_server_session(server_secret, &transcript).unwrap();
        let replay_budget = Arc::new(ReplayBudget::new(
            NonZeroUsize::new(process_capacity).unwrap(),
        ));
        let routing_key = [marker; HANDSHAKE_CHALLENGE_BYTES];
        let server = Arc::new(
            Session::new(
                server_secrets,
                routing_key,
                lifetime,
                NonZeroUsize::new(replay_capacity).unwrap(),
                replay_budget,
            )
            .unwrap(),
        );
        TestSession {
            client,
            server,
            routing_key,
        }
    }

    fn request_router(application: Router<()>, sessions: Arc<SessionStore>) -> Router<()> {
        request_router_with_diagnostics(application, sessions, Arc::new(Diagnostics::for_test()))
    }

    fn request_router_with_diagnostics(
        application: Router<()>,
        sessions: Arc<SessionStore>,
        diagnostics: Arc<Diagnostics>,
    ) -> Router<()> {
        Router::new()
            .route("/v2/request", post(dispatch_request))
            .with_state(Arc::new(RequestGatewayState {
                application,
                sessions,
                diagnostics,
            }))
    }

    fn counting_application(dispatches: &Arc<AtomicUsize>) -> Router<()> {
        Router::new().route(
            "/count",
            any({
                let dispatches = Arc::clone(dispatches);
                move || {
                    let dispatches = Arc::clone(&dispatches);
                    async move {
                        dispatches.fetch_add(1, Ordering::SeqCst);
                        StatusCode::NO_CONTENT
                    }
                }
            }),
        )
    }

    fn assert_outer_rejection(response: Response, status: StatusCode, recovery_code: Option<&str>) {
        assert_eq!(response.status(), status);
        assert_eq!(
            response
                .headers()
                .get(crate::ERROR_CODE_HEADER)
                .map(|value| value.to_str().unwrap()),
            recovery_code,
        );
        if recovery_code.is_some() {
            assert_eq!(
                response
                    .headers()
                    .get(crate::ERROR_CONTRACT_HEADER)
                    .unwrap(),
                "1"
            );
        }
    }

    #[test]
    fn recovery_codes_are_limited_to_missing_expired_and_incoming_authentication_errors() {
        for error in [
            map_session_lookup_error(SessionStoreError::Missing),
            map_session_lookup_error(SessionStoreError::Expired),
            map_admission_error(SessionError::Expired),
        ] {
            assert_outer_rejection(
                error.into_response(),
                StatusCode::BAD_REQUEST,
                Some("session_not_found"),
            );
        }
        assert_outer_rejection(
            map_admission_error(SessionError::Crypto(CryptoError::Authentication)).into_response(),
            StatusCode::BAD_REQUEST,
            Some("request_decryption_failed"),
        );

        for error in [
            OuterError::BadRequest,
            map_admission_error(SessionError::Replay(ReplayError::Duplicate)),
            map_admission_error(SessionError::Replay(ReplayError::SessionCapacity)),
            map_admission_error(SessionError::Crypto(CryptoError::NonContributoryKey)),
            map_admission_error(SessionError::Crypto(CryptoError::KeyDerivation)),
            map_admission_error(SessionError::Crypto(CryptoError::TruncatedRecord)),
            map_admission_error(SessionError::Crypto(CryptoError::Encryption)),
            map_admission_error(SessionError::Crypto(CryptoError::SequenceExhausted)),
            map_handshake_error(HandshakeError::Rejected),
        ] {
            assert_outer_rejection(error.into_response(), StatusCode::BAD_REQUEST, None);
        }
        for error in [
            map_session_insert_error(SessionStoreError::Collision),
            map_session_insert_error(SessionStoreError::Full),
            map_session_insert_error(SessionStoreError::Unavailable),
            map_session_insert_error(SessionStoreError::Expired),
            map_session_insert_error(SessionStoreError::Missing),
            map_session_lookup_error(SessionStoreError::Collision),
            map_session_lookup_error(SessionStoreError::Full),
            map_session_lookup_error(SessionStoreError::Unavailable),
            map_admission_error(SessionError::Replay(ReplayError::GlobalCapacity)),
            map_admission_error(SessionError::Replay(ReplayError::Unavailable)),
            map_admission_error(SessionError::InvalidLifetime),
            map_handshake_error(HandshakeError::Internal),
        ] {
            assert_outer_rejection(error.into_response(), StatusCode::SERVICE_UNAVAILABLE, None);
        }
        assert_outer_rejection(
            OuterError::PayloadTooLarge.into_response(),
            StatusCode::PAYLOAD_TOO_LARGE,
            None,
        );
        assert_outer_rejection(
            OuterError::UnsupportedMediaType.into_response(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            None,
        );
    }

    fn seal_request(
        client: &SessionSecrets,
        request_id: RequestId,
        target: &str,
        body: Option<Vec<u8>>,
    ) -> Vec<u8> {
        let envelope = RequestEnvelope::new(
            request_id,
            Some(Credential::new(CredentialKind::Bearer, "v2-token".into()).unwrap()),
            Some(CacheNamespaceRoot::from_bytes([0x42; 32])),
            "POST".into(),
            target.into(),
            vec![LogicalHeader::new("x-logical".into(), "present".into()).unwrap()],
            body,
        )
        .unwrap();
        client
            .encrypt_request(request_id, &envelope.encode().unwrap())
            .unwrap()
    }

    fn outer_request(
        session_id: SessionId,
        routing_key: &[u8; HANDSHAKE_CHALLENGE_BYTES],
        record: Vec<u8>,
    ) -> Request<Body> {
        outer_request_with_body(session_id, routing_key, Body::from(record))
    }

    fn outer_request_with_body(
        session_id: SessionId,
        routing_key: &[u8; HANDSHAKE_CHALLENGE_BYTES],
        body: Body,
    ) -> Request<Body> {
        Request::builder()
            .method(Method::POST)
            .uri("/v2/request")
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(&SESSION_ID_HEADER, session_id.to_string())
            .header(&ROUTING_KEY_HEADER, STANDARD.encode(routing_key))
            .body(body)
            .unwrap()
    }

    async fn decrypt_records(
        client: &SessionSecrets,
        request_id: RequestId,
        response: Response,
    ) -> Vec<ResponseRecord> {
        assert_eq!(response.status(), StatusCode::OK);
        assert!(!response.headers().contains_key(crate::ERROR_CODE_HEADER));
        assert_eq!(
            response.headers().get(header::CONTENT_TYPE),
            Some(&OUTER_CONTENT_TYPE)
        );
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let mut remaining = bytes.as_ref();
        let mut sequence = 0_u64;
        let mut records = Vec::new();
        while !remaining.is_empty() {
            let length = u32::from_be_bytes(remaining[..4].try_into().unwrap()) as usize;
            let ciphertext = &remaining[4..4 + length];
            let plaintext = client
                .decrypt_response(request_id, sequence, ciphertext)
                .unwrap();
            records.push(ResponseRecord::decode(&plaintext).unwrap());
            remaining = &remaining[4 + length..];
            sequence += 1;
        }
        records
    }

    #[test]
    fn application_header_projection_preserves_repeated_values_in_order() {
        let test = test_session(8);
        let request_id = RequestId::from_bytes([0x81; 16]);
        let envelope = RequestEnvelope::new(
            request_id,
            None,
            None,
            "GET".into(),
            "/health-check".into(),
            vec![
                LogicalHeader::new("x-repeat".into(), "request-first".into()).unwrap(),
                LogicalHeader::new("x-repeat".into(), "request-second".into()).unwrap(),
            ],
            None,
        )
        .unwrap();
        let request = build_application_request(envelope, test.server.id(), request_id).unwrap();
        let request_values = request
            .headers()
            .get_all("x-repeat")
            .iter()
            .map(|value| value.to_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(request_values, ["request-first", "request-second"]);

        let mut response_headers = HeaderMap::new();
        response_headers.append("x-repeat", HeaderValue::from_static("response-first"));
        response_headers.append("x-repeat", HeaderValue::from_static("response-second"));
        let projected = logical_response_headers(&response_headers);
        let response_values = projected
            .iter()
            .filter(|header| header.name() == "x-repeat")
            .map(LogicalHeader::value)
            .collect::<Vec<_>>();
        assert_eq!(response_values, ["response-first", "response-second"]);
    }

    #[tokio::test]
    async fn missing_content_length_is_accepted_and_whole_request_is_projected() {
        let test = test_session(1);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let application = Router::new().route(
            "/echo",
            any(|request: Request<Body>| async move {
                assert_eq!(request.method(), Method::POST);
                assert_eq!(request.uri().query(), Some("answer=42"));
                assert_eq!(request.headers().get("x-logical").unwrap(), "present");
                assert!(request.extensions().get::<TransportSession>().is_some());
                assert_eq!(
                    request.extensions().get::<RequestId>(),
                    Some(&RequestId::from_bytes([0x11; 16]))
                );
                assert_eq!(
                    request.extensions().get::<Credential>().unwrap().value(),
                    "v2-token"
                );
                assert!(request.extensions().get::<CacheNamespaceRoot>().is_some());
                let body = to_bytes(request.into_body(), 64).await.unwrap();
                let mut response = (StatusCode::CREATED, body).into_response();
                response
                    .headers_mut()
                    .insert("x-echo", HeaderValue::from_static("yes"));
                response
            }),
        );
        let router = request_router(application, sessions);
        let request_id = RequestId::from_bytes([0x11; 16]);
        let request = outer_request(
            test.server.id(),
            &test.routing_key,
            seal_request(
                &test.client,
                request_id,
                "/echo?answer=42",
                Some(b"hello".to_vec()),
            ),
        );
        assert!(request.headers().get(header::CONTENT_LENGTH).is_none());

        let records = decrypt_records(
            &test.client,
            request_id,
            router.oneshot(request).await.unwrap(),
        )
        .await;
        assert!(matches!(
            &records[0],
            ResponseRecord::Start(start)
                if start.status() == 201
                    && start.headers().iter().any(|header| header.name() == "x-echo")
        ));
        assert!(matches!(&records[1], ResponseRecord::Chunk(body) if body.as_ref() == b"hello"));
        assert!(matches!(&records[2], ResponseRecord::End));
    }

    #[tokio::test]
    async fn outer_rejection_and_failed_authentication_do_not_claim_replay_state() {
        let test = test_session(2);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let dispatches = Arc::new(AtomicUsize::new(0));
        let application = counting_application(&dispatches);
        let router = request_router(application, sessions);
        let request_id = RequestId::from_bytes([0x22; 16]);
        let record = seal_request(&test.client, request_id, "/count", None);

        let mut forbidden = outer_request(test.server.id(), &test.routing_key, record.clone());
        forbidden.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer stolen"),
        );
        assert_outer_rejection(
            router.clone().oneshot(forbidden).await.unwrap(),
            StatusCode::BAD_REQUEST,
            None,
        );

        let mut missing_routing_key =
            outer_request(test.server.id(), &test.routing_key, record.clone());
        missing_routing_key
            .headers_mut()
            .remove(&ROUTING_KEY_HEADER);
        assert_outer_rejection(
            router.clone().oneshot(missing_routing_key).await.unwrap(),
            StatusCode::BAD_REQUEST,
            None,
        );

        assert_outer_rejection(
            router
                .clone()
                .oneshot(outer_request(
                    test.server.id(),
                    &[0x93; HANDSHAKE_CHALLENGE_BYTES],
                    record.clone(),
                ))
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST,
            None,
        );

        assert_outer_rejection(
            router
                .clone()
                .oneshot(outer_request(
                    test.server.id(),
                    &test.routing_key,
                    vec![0; MIN_REQUEST_RECORD_BYTES - 1],
                ))
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST,
            None,
        );

        let mut tampered = record.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_outer_rejection(
            router
                .clone()
                .oneshot(outer_request(test.server.id(), &test.routing_key, tampered))
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST,
            Some("request_decryption_failed"),
        );
        assert_eq!(dispatches.load(Ordering::SeqCst), 0);

        let response = router
            .clone()
            .oneshot(outer_request(
                test.server.id(),
                &test.routing_key,
                record.clone(),
            ))
            .await
            .unwrap();
        let records = decrypt_records(&test.client, request_id, response).await;
        assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 204));
        assert_eq!(dispatches.load(Ordering::SeqCst), 1);

        assert_outer_rejection(
            router
                .oneshot(outer_request(test.server.id(), &test.routing_key, record))
                .await
                .unwrap(),
            StatusCode::BAD_REQUEST,
            None,
        );
        assert_eq!(dispatches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn unknown_session_is_rejected_without_reading_the_body() {
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        let dispatches = Arc::new(AtomicUsize::new(0));
        let router = request_router(counting_application(&dispatches), sessions);
        let body = Body::from_stream(stream::once(async {
            panic!("an unknown session body must not be polled");
            #[allow(unreachable_code)]
            Ok::<_, io::Error>(Bytes::new())
        }));
        let response = router
            .oneshot(outer_request_with_body(
                SessionId::from_bytes([0x91; 16]),
                &[0x91; HANDSHAKE_CHALLENGE_BYTES],
                body,
            ))
            .await
            .unwrap();
        assert_outer_rejection(response, StatusCode::BAD_REQUEST, Some("session_not_found"));
        assert_eq!(dispatches.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn session_lookup_after_upload_remains_authoritative() {
        let test = test_session(9);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let request_id = RequestId::from_bytes([0x92; 16]);
        let record = seal_request(&test.client, request_id, "/count", None);
        let session_id = test.server.id();
        let body = Body::from_stream(stream::once({
            let sessions = Arc::clone(&sessions);
            async move {
                sessions.remove(session_id).unwrap();
                Ok::<_, io::Error>(Bytes::from(record))
            }
        }));
        let dispatches = Arc::new(AtomicUsize::new(0));
        let router = request_router(counting_application(&dispatches), sessions);

        let response = router
            .oneshot(outer_request_with_body(session_id, &test.routing_key, body))
            .await
            .unwrap();
        assert_outer_rejection(response, StatusCode::BAD_REQUEST, Some("session_not_found"));
        assert_eq!(dispatches.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn maintenance_reports_only_nonempty_purge_counts_at_info() {
        let sessions = SessionStore::new(NonZeroUsize::new(2).unwrap());
        let test = test_session(10);
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let now = test.server.expires_at();
        let (_, logs) = crate::log_redaction::capture_info_logs(async {
            purge_expired_sessions(&sessions, now);
            purge_expired_sessions(&sessions, now);
        })
        .await;
        assert_eq!(logs.lines().count(), 1, "{logs}");
        assert!(
            logs.contains("purged expired transport-v2 sessions removed=1"),
            "{logs}"
        );
    }

    #[tokio::test]
    async fn expired_session_is_rejected_before_reading_the_body() {
        let test = test_session_with_limits(10, Duration::from_secs(1), 64, 128);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let dispatches = Arc::new(AtomicUsize::new(0));
        let router = request_router(counting_application(&dispatches), sessions);
        tokio::time::sleep_until(test.server.expires_at().into()).await;
        assert!(test.server.is_expired(Instant::now()));
        let body = Body::from_stream(stream::once(async {
            panic!("an expired session body must not be polled");
            #[allow(unreachable_code)]
            Ok::<_, io::Error>(Bytes::new())
        }));
        let response = router
            .oneshot(outer_request_with_body(
                test.server.id(),
                &test.routing_key,
                body,
            ))
            .await
            .unwrap();
        assert_outer_rejection(response, StatusCode::BAD_REQUEST, Some("session_not_found"));
        assert_eq!(dispatches.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn expiry_during_upload_is_rejected_before_dispatch() {
        let test = test_session_with_limits(11, Duration::from_secs(1), 64, 128);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let record = seal_request(
            &test.client,
            RequestId::from_bytes([0x93; 16]),
            "/count",
            None,
        );
        let uploads = Arc::new(AtomicUsize::new(0));
        let body = Body::from_stream(stream::once({
            let session = Arc::clone(&test.server);
            let uploads = Arc::clone(&uploads);
            async move {
                uploads.fetch_add(1, Ordering::SeqCst);
                tokio::time::sleep_until(session.expires_at().into()).await;
                assert!(session.is_expired(Instant::now()));
                Ok::<_, io::Error>(Bytes::from(record))
            }
        }));
        let dispatches = Arc::new(AtomicUsize::new(0));
        let router = request_router(counting_application(&dispatches), sessions);
        let response = router
            .oneshot(outer_request_with_body(
                test.server.id(),
                &test.routing_key,
                body,
            ))
            .await
            .unwrap();
        assert_outer_rejection(response, StatusCode::BAD_REQUEST, Some("session_not_found"));
        assert_eq!(uploads.load(Ordering::SeqCst), 1);
        assert_eq!(dispatches.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn replay_capacity_rejections_are_unmarked_and_do_not_dispatch() {
        for (session_capacity, process_capacity, rejection_status) in [
            (1, 2, StatusCode::BAD_REQUEST),
            (2, 1, StatusCode::SERVICE_UNAVAILABLE),
        ] {
            let test = test_session_with_limits(
                12,
                Duration::from_secs(60),
                session_capacity,
                process_capacity,
            );
            let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
            sessions.insert(Arc::clone(&test.server)).unwrap();
            let dispatches = Arc::new(AtomicUsize::new(0));
            let router = request_router(counting_application(&dispatches), sessions);
            let first_id = RequestId::from_bytes([0x94; 16]);
            let response = router
                .clone()
                .oneshot(outer_request(
                    test.server.id(),
                    &test.routing_key,
                    seal_request(&test.client, first_id, "/count", None),
                ))
                .await
                .unwrap();
            let records = decrypt_records(&test.client, first_id, response).await;
            assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 204));
            assert_eq!(dispatches.load(Ordering::SeqCst), 1);
            let response = router
                .oneshot(outer_request(
                    test.server.id(),
                    &test.routing_key,
                    seal_request(
                        &test.client,
                        RequestId::from_bytes([0x95; 16]),
                        "/count",
                        None,
                    ),
                ))
                .await
                .unwrap();
            assert!(!response.headers().contains_key(crate::CLIENT_REPLAY_HEADER));
            assert!(!response.headers().contains_key(header::RETRY_AFTER));
            assert_outer_rejection(response, rejection_status, None);
            assert_eq!(dispatches.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn authenticated_malformed_envelope_gets_an_encrypted_error() {
        let test = test_session(3);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let router = request_router(Router::new(), sessions);
        let request_id = RequestId::from_bytes([0x33; 16]);
        let record = test
            .client
            .encrypt_request(request_id, b"not an envelope")
            .unwrap();

        let records = decrypt_records(
            &test.client,
            request_id,
            router
                .oneshot(outer_request(test.server.id(), &test.routing_key, record))
                .await
                .unwrap(),
        )
        .await;
        assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 400));
        assert!(matches!(records.last(), Some(ResponseRecord::End)));
    }

    #[tokio::test]
    async fn application_recovery_headers_stay_inside_the_encrypted_response() {
        let test = test_session(13);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let dispatches = Arc::new(AtomicUsize::new(0));
        let application = Router::new().route(
            "/count",
            any({
                let dispatches = Arc::clone(&dispatches);
                move || {
                    let dispatches = Arc::clone(&dispatches);
                    async move {
                        dispatches.fetch_add(1, Ordering::SeqCst);
                        ApiError::AccessTokenExpired.into_response()
                    }
                }
            }),
        );
        let router = request_router(application, sessions);
        let request_id = RequestId::from_bytes([0x96; 16]);
        let record = seal_request(&test.client, request_id, "/count", None);
        let response = router
            .clone()
            .oneshot(outer_request(
                test.server.id(),
                &test.routing_key,
                record.clone(),
            ))
            .await
            .unwrap();
        let records = decrypt_records(&test.client, request_id, response).await;
        assert!(matches!(&records[0], ResponseRecord::Start(start)
            if start.status() == 401 && start.headers().iter().any(|header|
                header.name() == crate::ERROR_CODE_HEADER && header.value() == "access_token_expired")));
        assert_eq!(dispatches.load(Ordering::SeqCst), 1);
        let response = router
            .oneshot(outer_request(test.server.id(), &test.routing_key, record))
            .await
            .unwrap();
        assert_outer_rejection(response, StatusCode::BAD_REQUEST, None);
        assert_eq!(dispatches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn responses_sse_body_failure_is_an_authenticated_transport_error() {
        let test = test_session(15);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let application = Router::new().route(
            "/v1/responses",
            any(|| async {
                crate::web::responses::handlers::responses_sse_body_failure_for_test()
            }),
        );
        let diagnostics = Arc::new(Diagnostics::for_test());
        let router =
            request_router_with_diagnostics(application, sessions, Arc::clone(&diagnostics));
        let request_id = RequestId::from_bytes([0xa3; 16]);
        let response = router
            .oneshot(outer_request(
                test.server.id(),
                &test.routing_key,
                seal_request(&test.client, request_id, "/v1/responses", None),
            ))
            .await
            .unwrap();
        let records = decrypt_records(&test.client, request_id, response).await;
        assert!(matches!(&records[0], ResponseRecord::Start(start)
            if start.status() == 200
                && start.headers().iter().any(|header|
                    header.name() == "content-type" && header.value() == "text/event-stream")));

        let mut body = Vec::new();
        for record in &records {
            if let ResponseRecord::Chunk(bytes) = record {
                body.extend_from_slice(bytes);
            }
        }
        let logical_sse = std::str::from_utf8(&body).unwrap();
        assert!(logical_sse.contains(r#"{"type":"response.created"}"#));
        // A carrier failure must not invent a storage-authoritative terminal.
        assert!(!logical_sse.contains("response.failed"));
        assert!(!logical_sse.contains("response.completed"));
        assert!(
            matches!(records.last(), Some(ResponseRecord::Error { code })
            if code == "application_body_failed")
        );
        assert_eq!(
            records
                .iter()
                .filter(|record| matches!(record, ResponseRecord::Error { .. }))
                .count(),
            1,
        );
        assert!(!records
            .iter()
            .any(|record| matches!(record, ResponseRecord::End)));
        let route = crate::transport_v2::diagnostics::classify_target("/v1/responses");
        assert_eq!(
            diagnostics.count(Stage::StreamTerminal, route, Outcome::Failed),
            1
        );
        assert_eq!(
            diagnostics.count(Stage::StreamTerminal, route, Outcome::Ended),
            0
        );
    }

    #[tokio::test]
    async fn rate_limits_are_encrypted_429s_without_capacity_recovery() {
        use crate::web::rate_limit::{Key, RateLimits};

        let limits = RateLimits::default();
        let account = uuid::Uuid::new_v4();
        // The second case has no caller identity: an unauthenticated route
        // charges the account its decrypted body names.
        let cases = [
            (
                "/v1/embeddings",
                limits.inference.clone(),
                Key::account(account),
                100,
                "60",
                true,
            ),
            (
                "/platform/password-reset/confirm",
                limits.platform_password_reset_attempt.clone(),
                Key::scoped(account, &[b"reset-secret-hash"]),
                5,
                "86400",
                false,
            ),
        ];

        for (marker, (path, limiter, key, admissions, retry_after, openai_shaped)) in
            cases.into_iter().enumerate()
        {
            let marker = 17 + marker as u8;
            let test = test_session(marker);
            let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
            sessions.insert(Arc::clone(&test.server)).unwrap();
            for _ in 0..admissions {
                limiter.check(key).unwrap();
            }
            let application = Router::new().route(
                path,
                any(move || {
                    let limiter = limiter.clone();
                    async move {
                        limiter.check(key)?;
                        Ok::<_, crate::ApiError>("should not be dispatched")
                    }
                }),
            );
            let router = request_router(application, sessions);
            let request_id = RequestId::from_bytes([0xa0 + marker; 16]);
            let response = router
                .oneshot(outer_request(
                    test.server.id(),
                    &test.routing_key,
                    seal_request(&test.client, request_id, path, None),
                ))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            assert!(!response.headers().contains_key(header::RETRY_AFTER));
            assert!(!response.headers().contains_key(crate::ERROR_CODE_HEADER));
            let records = decrypt_records(&test.client, request_id, response).await;
            let ResponseRecord::Start(start) = &records[0] else {
                panic!("missing response start")
            };
            assert_eq!(start.status(), 429);
            assert!(start
                .headers()
                .iter()
                .any(|header| header.name() == "retry-after" && header.value() == retry_after));
            assert!(start
                .headers()
                .iter()
                .any(|header| header.name() == crate::ERROR_CODE_HEADER
                    && header.value() == "rate_limit_exceeded"));
            assert!(!start
                .headers()
                .iter()
                .any(|header| header.name() == crate::CLIENT_REPLAY_HEADER));
            let body: Vec<u8> = records
                .iter()
                .filter_map(|record| match record {
                    ResponseRecord::Chunk(bytes) => Some(&bytes[..]),
                    _ => None,
                })
                .flatten()
                .copied()
                .collect();
            let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(body["status"], 429);
            if openai_shaped {
                assert_eq!(body["error"]["code"], "rate_limit_exceeded");
                assert_eq!(body["error"]["type"], "rate_limit_error");
            } else {
                assert_eq!(body["message"], "Too many requests. Try again later.");
                assert!(body.get("error").is_none());
            }
            assert!(matches!(records.last(), Some(ResponseRecord::End)));
        }
    }

    #[tokio::test]
    async fn inference_capacity_metadata_is_authenticated_and_does_not_allow_record_replay() {
        for status in [
            StatusCode::TOO_MANY_REQUESTS,
            StatusCode::SERVICE_UNAVAILABLE,
        ] {
            for client_replay_safe in [false, true] {
                let test = test_session(14);
                let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
                sessions.insert(Arc::clone(&test.server)).unwrap();
                let dispatches = Arc::new(AtomicUsize::new(0));
                let application = Router::new().route(
                    "/capacity",
                    any({
                        let dispatches = Arc::clone(&dispatches);
                        move || {
                            let dispatches = Arc::clone(&dispatches);
                            async move {
                                dispatches.fetch_add(1, Ordering::SeqCst);
                                ApiError::InferenceCapacity {
                                    status,
                                    retry_after: Some(Duration::from_secs(7)),
                                    client_replay_safe,
                                }
                                .into_response()
                            }
                        }
                    }),
                );
                let router = request_router(application, sessions);
                let request_id = RequestId::from_bytes([0xa1; 16]);
                let record = seal_request(&test.client, request_id, "/capacity", None);
                let response = router
                    .clone()
                    .oneshot(outer_request(
                        test.server.id(),
                        &test.routing_key,
                        record.clone(),
                    ))
                    .await
                    .unwrap();

                // Application retry instructions are authenticated inner metadata.
                assert!(!response.headers().contains_key(crate::CLIENT_REPLAY_HEADER));
                assert!(!response.headers().contains_key(header::RETRY_AFTER));
                let records = decrypt_records(&test.client, request_id, response).await;
                let ResponseRecord::Start(start) = &records[0] else {
                    panic!("capacity response must begin with an authenticated response start");
                };
                assert_eq!(start.status(), status.as_u16());
                let logical_header = |name: &str| {
                    start
                        .headers()
                        .iter()
                        .find(|header| header.name() == name)
                        .map(|header| header.value())
                };
                assert_eq!(logical_header(crate::ERROR_CONTRACT_HEADER), Some("1"));
                assert_eq!(
                    logical_header(crate::ERROR_CODE_HEADER),
                    Some("inference_capacity")
                );
                assert_eq!(logical_header("retry-after"), Some("7"));
                assert_eq!(
                    logical_header(crate::CLIENT_REPLAY_HEADER),
                    client_replay_safe.then_some("safe"),
                );
                let mut body = Vec::new();
                for record in &records {
                    if let ResponseRecord::Chunk(bytes) = record {
                        body.extend_from_slice(bytes);
                    }
                }
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                    serde_json::json!({
                        "status": status.as_u16(),
                        "message": "Inference capacity is temporarily unavailable",
                    }),
                );
                assert!(matches!(records.last(), Some(ResponseRecord::End)));
                assert_eq!(dispatches.load(Ordering::SeqCst), 1);

                // Even an authenticated safe marker never permits ciphertext replay.
                let response = router
                    .clone()
                    .oneshot(outer_request(test.server.id(), &test.routing_key, record))
                    .await
                    .unwrap();
                assert!(!response.headers().contains_key(crate::CLIENT_REPLAY_HEADER));
                assert!(!response.headers().contains_key(header::RETRY_AFTER));
                assert_outer_rejection(response, StatusCode::BAD_REQUEST, None);
                assert_eq!(dispatches.load(Ordering::SeqCst), 1);

                if client_replay_safe {
                    // A permitted logical retry must use a fresh transport request ID.
                    let retry_id = RequestId::from_bytes([0xa2; 16]);
                    let response = router
                        .oneshot(outer_request(
                            test.server.id(),
                            &test.routing_key,
                            seal_request(&test.client, retry_id, "/capacity", None),
                        ))
                        .await
                        .unwrap();
                    let records = decrypt_records(&test.client, retry_id, response).await;
                    assert!(matches!(&records[0], ResponseRecord::Start(start)
                        if start.status() == status.as_u16()));
                    assert!(matches!(records.last(), Some(ResponseRecord::End)));
                    assert_eq!(dispatches.load(Ordering::SeqCst), 2);
                }
            }
        }
    }

    #[tokio::test]
    async fn quota_error_details_stay_authenticated_without_replay_permission() {
        let test = test_session(21);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let dispatches = Arc::new(AtomicUsize::new(0));
        let calls = dispatches.clone();
        let application = Router::new().route(
            "/quota-error",
            any(move || {
                calls.fetch_add(1, Ordering::SeqCst);
                async { ApiError::UsageLimitReached.into_response() }
            }),
        );
        let router = request_router(application, sessions);
        let request_id = RequestId::from_bytes([0xc1; 16]);
        let record = seal_request(&test.client, request_id, "/quota-error", None);
        let response = router
            .clone()
            .oneshot(outer_request(
                test.server.id(),
                &test.routing_key,
                record.clone(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        for name in [
            crate::ERROR_CODE_HEADER,
            crate::CLIENT_REPLAY_HEADER,
            "retry-after",
        ] {
            assert!(!response.headers().contains_key(name));
        }
        let records = decrypt_records(&test.client, request_id, response).await;
        let ResponseRecord::Start(start) = &records[0] else {
            panic!("missing response start")
        };
        assert_eq!(start.status(), 403);
        let logical_header = |name: &str| {
            start
                .headers()
                .iter()
                .find(|header| header.name() == name)
                .map(|header| header.value())
        };
        assert_eq!(logical_header(crate::ERROR_CONTRACT_HEADER), Some("1"));
        assert_eq!(
            logical_header(crate::ERROR_CODE_HEADER),
            Some("usage_limit_reached")
        );
        assert_eq!(logical_header(crate::CLIENT_REPLAY_HEADER), None);
        assert_eq!(logical_header("retry-after"), None);
        let mut body = Vec::new();
        for record in &records {
            if let ResponseRecord::Chunk(bytes) = record {
                body.extend_from_slice(bytes);
            }
        }
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            serde_json::json!({
                "status": 403,
                "message": "Usage limit reached",
                "error": { "message": "Usage limit reached", "code": "usage_limit_reached" }
            })
        );
        assert!(matches!(records.last(), Some(ResponseRecord::End)));
        let response = router
            .oneshot(outer_request(test.server.id(), &test.routing_key, record))
            .await
            .unwrap();
        assert_outer_rejection(response, StatusCode::BAD_REQUEST, None);
        assert_eq!(dispatches.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn provider_error_status_and_details_are_authenticated_without_replay_permission() {
        use crate::inference::{AttemptFailure, AttemptFailureKind, AttemptStage, ReplaySafety};
        use crate::web::provider_error::PublicProviderError;

        for (upstream_status, status, code) in [
            (400, 400, "upstream_invalid_request"),
            (401, 502, "upstream_provider_error"),
            (504, 504, "upstream_timeout"),
        ] {
            let failure = AttemptFailure::new(
                AttemptFailureKind::HttpStatus,
                AttemptStage::AwaitingResponse,
                ReplaySafety::NotProvenPreAcceptance,
            )
            .with_upstream_response(
                upstream_status,
                None,
                Some("private-request-canary".into()),
            );
            let error = PublicProviderError::from_failure(&failure).unwrap();
            let test = test_session(14);
            let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
            sessions.insert(Arc::clone(&test.server)).unwrap();
            let dispatches = Arc::new(AtomicUsize::new(0));
            let calls = dispatches.clone();
            let application = Router::new().route(
                "/provider-error",
                any(move || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    async move { ApiError::InferenceProvider(error).into_response() }
                }),
            );
            let router = request_router(application, sessions);
            let request_id = RequestId::from_bytes([0xb1; 16]);
            let record = seal_request(&test.client, request_id, "/provider-error", None);
            let response = router
                .clone()
                .oneshot(outer_request(
                    test.server.id(),
                    &test.routing_key,
                    record.clone(),
                ))
                .await
                .unwrap();
            for name in [
                crate::ERROR_CODE_HEADER,
                crate::CLIENT_REPLAY_HEADER,
                "retry-after",
            ] {
                assert!(!response.headers().contains_key(name));
            }
            let records = decrypt_records(&test.client, request_id, response).await;
            let ResponseRecord::Start(start) = &records[0] else {
                panic!("missing response start")
            };
            assert_eq!(start.status(), status);
            let logical_header = |name: &str| {
                start
                    .headers()
                    .iter()
                    .find(|header| header.name() == name)
                    .map(|header| header.value())
            };
            assert_eq!(logical_header(crate::ERROR_CONTRACT_HEADER), Some("1"));
            assert_eq!(logical_header(crate::ERROR_CODE_HEADER), Some(code));
            assert_eq!(logical_header(crate::CLIENT_REPLAY_HEADER), None);
            assert_eq!(logical_header("retry-after"), None);
            let mut body = Vec::new();
            for record in &records {
                if let ResponseRecord::Chunk(bytes) = record {
                    body.extend_from_slice(bytes);
                }
            }
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                serde_json::json!({
                    "status": status,
                    "message": error.message(),
                    "error": {
                        "message": error.message(),
                        "code": code,
                        "type": error.error_type(),
                    },
                })
            );
            assert!(!String::from_utf8(body).unwrap().contains("private-"));
            assert!(matches!(records.last(), Some(ResponseRecord::End)));
            let response = router
                .oneshot(outer_request(test.server.id(), &test.routing_key, record))
                .await
                .unwrap();
            assert_outer_rejection(response, StatusCode::BAD_REQUEST, None);
            assert_eq!(dispatches.load(Ordering::SeqCst), 1);
        }
    }

    #[tokio::test]
    async fn response_records_are_bound_to_the_admitted_session_and_request() {
        let first = test_session(4);
        let second = test_session(5);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(3).unwrap()));
        sessions.insert(Arc::clone(&first.server)).unwrap();
        sessions.insert(Arc::clone(&second.server)).unwrap();
        let router = request_router(
            Router::new().route("/ok", any(|| async { StatusCode::NO_CONTENT })),
            sessions,
        );
        let request_id = RequestId::from_bytes([0x44; 16]);
        let response = router
            .oneshot(outer_request(
                first.server.id(),
                &first.routing_key,
                seal_request(&first.client, request_id, "/ok", None),
            ))
            .await
            .unwrap();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        let length = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        let ciphertext = &bytes[4..4 + length];

        assert!(first
            .client
            .decrypt_response(request_id, 0, ciphertext)
            .is_ok());
        assert!(second
            .client
            .decrypt_response(request_id, 0, ciphertext)
            .is_err());
        assert!(first
            .client
            .decrypt_response(RequestId::from_bytes([0x45; 16]), 0, ciphertext)
            .is_err());
    }

    #[tokio::test]
    async fn streams_end_or_fail_with_an_authenticated_terminal_record() {
        let test = test_session(6);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let application = Router::new()
            .route(
                "/stream",
                any(|| async {
                    Response::new(Body::from_stream(stream::iter([
                        Ok::<_, io::Error>(Bytes::from_static(b"one")),
                        Ok(Bytes::from_static(b"two")),
                    ])))
                }),
            )
            .route(
                "/stream-error",
                any(|| async {
                    Response::new(Body::from_stream(stream::iter([
                        Ok::<_, io::Error>(Bytes::from_static(b"one")),
                        Err(io::Error::other("boom")),
                    ])))
                }),
            );
        let router = request_router(application, sessions);

        let success_id = RequestId::from_bytes([0x61; 16]);
        let success = decrypt_records(
            &test.client,
            success_id,
            router
                .clone()
                .oneshot(outer_request(
                    test.server.id(),
                    &test.routing_key,
                    seal_request(&test.client, success_id, "/stream", None),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert!(matches!(success.last(), Some(ResponseRecord::End)));
        assert!(success.iter().any(
            |record| matches!(record, ResponseRecord::Chunk(body) if body.as_ref() == b"one")
        ));

        let error_id = RequestId::from_bytes([0x62; 16]);
        let failure = decrypt_records(
            &test.client,
            error_id,
            router
                .oneshot(outer_request(
                    test.server.id(),
                    &test.routing_key,
                    seal_request(&test.client, error_id, "/stream-error", None),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert!(matches!(
            failure.last(),
            Some(ResponseRecord::Error { code }) if code == "application_body_failed"
        ));
        assert!(!failure
            .iter()
            .any(|record| matches!(record, ResponseRecord::End)));
    }

    #[tokio::test]
    async fn bounded_body_read_uses_actual_bytes_and_invalid_response_heads_stay_encrypted() {
        use crate::transport_v2::diagnostics::Route;

        assert_eq!(
            read_bounded_body(Body::from(Bytes::from_static(b"four")), 4)
                .await
                .unwrap(),
            Bytes::from_static(b"four")
        );
        assert!(matches!(
            read_bounded_body(Body::from(Bytes::from_static(b"five!")), 4).await,
            Err(OuterError::PayloadTooLarge)
        ));

        let test = test_session(7);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let application = Router::new().route(
            "/too-many-headers",
            any(|| async {
                let mut response =
                    Response::new(Body::from(Bytes::from_static(b"must be discarded")));
                for index in 0..=32 {
                    response.headers_mut().insert(
                        HeaderName::from_str(&format!("x-test-{index}")).unwrap(),
                        HeaderValue::from_static("value"),
                    );
                }
                response
            }),
        );
        let diagnostics = Arc::new(Diagnostics::for_test());
        let router =
            request_router_with_diagnostics(application, sessions, Arc::clone(&diagnostics));
        let request_id = RequestId::from_bytes([0x71; 16]);
        let records = decrypt_records(
            &test.client,
            request_id,
            router
                .oneshot(outer_request(
                    test.server.id(),
                    &test.routing_key,
                    seal_request(&test.client, request_id, "/too-many-headers", None),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 500));
        assert_eq!(records.len(), 2);
        assert!(matches!(&records[1], ResponseRecord::End));
        assert_eq!(
            diagnostics.count(Stage::LogicalResponse, Route::OTHER, Outcome::Success),
            1
        );
        assert_eq!(
            diagnostics.count(Stage::EncryptedResponse, Route::OTHER, Outcome::Fallback),
            1
        );
        assert_eq!(
            diagnostics.count(Stage::EncryptedResponse, Route::OTHER, Outcome::Started),
            1
        );
    }

    #[tokio::test]
    async fn rejected_request_never_acquires_an_inner_route() {
        use crate::transport_v2::diagnostics::{classify_target, Route};

        let test = test_session(21);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let diagnostics = Arc::new(Diagnostics::for_test());
        let router =
            request_router_with_diagnostics(Router::new(), sessions, Arc::clone(&diagnostics));

        let short_record = outer_request(test.server.id(), &test.routing_key, vec![0u8; 4]);
        let response = router.clone().oneshot(short_record).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let request_id = RequestId::from_bytes([0x61; 16]);
        let wrong_routing_key = outer_request(
            test.server.id(),
            &[0xff; HANDSHAKE_CHALLENGE_BYTES],
            seal_request(&test.client, request_id, "/v1/models", None),
        );
        let response = router.oneshot(wrong_routing_key).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);

        assert_eq!(
            diagnostics.count(Stage::Admission, Route::UNKNOWN, Outcome::Rejected),
            2
        );
        for target in ["/v1/models", "/v1/responses", "/protected/user"] {
            let route = classify_target(target);
            for outcome in [Outcome::Decoded, Outcome::Dispatched, Outcome::Success] {
                assert_eq!(diagnostics.count(Stage::EnvelopeDecode, route, outcome), 0);
                assert_eq!(diagnostics.count(Stage::InnerDispatch, route, outcome), 0);
            }
        }
    }

    #[tokio::test]
    async fn request_dropped_while_the_handler_runs_is_reported_with_its_route() {
        use crate::transport_v2::diagnostics::classify_target;

        let test = test_session(23);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let application = Router::new().route(
            "/v1/models",
            any(|| async {
                std::future::pending::<()>().await;
                StatusCode::OK
            }),
        );
        let diagnostics = Arc::new(Diagnostics::for_test());
        let router =
            request_router_with_diagnostics(application, sessions, Arc::clone(&diagnostics));
        let request_id = RequestId::from_bytes([0x53; 16]);
        // Dropping the outer request future is what the server does when the
        // connection closes before the handler returns.
        let dropped = tokio::time::timeout(
            Duration::from_millis(50),
            router.oneshot(outer_request(
                test.server.id(),
                &test.routing_key,
                seal_request(&test.client, request_id, "/v1/models", None),
            )),
        )
        .await;
        assert!(dropped.is_err());

        let route = classify_target("/v1/models");
        assert_eq!(
            diagnostics.count(Stage::InnerDispatch, route, Outcome::Dispatched),
            1
        );
        assert_eq!(
            diagnostics.count(Stage::InnerDispatch, route, Outcome::Disconnected),
            1
        );
        for outcome in [Outcome::Success, Outcome::ClientError, Outcome::ServerError] {
            assert_eq!(diagnostics.count(Stage::LogicalResponse, route, outcome), 0);
        }
    }

    #[tokio::test]
    async fn logical_502_stays_distinct_from_an_outer_502() {
        use crate::transport_v2::diagnostics::{classify_target, Route};

        let test = test_session(22);
        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        sessions.insert(Arc::clone(&test.server)).unwrap();
        let application = Router::new().route("/boom", any(|| async { StatusCode::BAD_GATEWAY }));
        let diagnostics = Arc::new(Diagnostics::for_test());
        let router =
            request_router_with_diagnostics(application, sessions, Arc::clone(&diagnostics));
        let request_id = RequestId::from_bytes([0x52; 16]);
        let records = decrypt_records(
            &test.client,
            request_id,
            router
                .oneshot(outer_request(
                    test.server.id(),
                    &test.routing_key,
                    seal_request(&test.client, request_id, "/boom", None),
                ))
                .await
                .unwrap(),
        )
        .await;
        assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 502));

        let route = classify_target("/boom");
        assert_eq!(
            diagnostics.count(Stage::LogicalResponse, route, Outcome::ServerError),
            1
        );
        assert_eq!(
            diagnostics.count(Stage::Admission, Route::UNKNOWN, Outcome::Rejected),
            0
        );
    }

    const V3_TEST_CHALLENGE: [u8; HANDSHAKE_CHALLENGE_BYTES] = [0x33; HANDSHAKE_CHALLENGE_BYTES];

    fn v3_session_request(
        routing_key: &[u8; HANDSHAKE_CHALLENGE_BYTES],
        body: impl Into<Body>,
    ) -> Request<Body> {
        Request::builder()
            .method(Method::POST)
            .uri("/v3/session")
            .header(header::CONTENT_TYPE, "application/json")
            .header(&ROUTING_KEY_HEADER, STANDARD.encode(routing_key))
            .body(body.into())
            .unwrap()
    }

    fn unpolled_body() -> Body {
        Body::from_stream(stream::once(async {
            panic!("a request refused by its outer checks must not have its body read");
            #[allow(unreachable_code)]
            Ok::<_, io::Error>(Bytes::new())
        }))
    }

    async fn v3_rejection(request: Request<Body>) -> Response {
        accept_v3_client_hello(request)
            .await
            .expect_err("the request must be refused")
            .into_response()
    }

    async fn v3_answer(client_hello: &ClientHello) -> HandshakeAnswer {
        let body = client_hello.request_body.clone();
        accept_v3_client_hello(v3_session_request(&client_hello.challenge, body))
            .await
            .expect("a valid client hello is accepted")
    }

    #[tokio::test]
    async fn v3_session_body_one_byte_over_the_cap_is_too_large() {
        let oversized = vec![b' '; MAX_V3_SESSION_REQUEST_BYTES + 1];

        let mut declared = v3_session_request(&V3_TEST_CHALLENGE, unpolled_body());
        declared
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(oversized.len()));
        assert_outer_rejection(
            v3_rejection(declared).await,
            StatusCode::PAYLOAD_TOO_LARGE,
            None,
        );

        let (first_half, second_half) = oversized.split_at(MAX_V3_SESSION_REQUEST_BYTES / 2);
        let chunks = [
            Ok::<_, io::Error>(Bytes::copy_from_slice(first_half)),
            Ok(Bytes::copy_from_slice(second_half)),
        ];
        let streamed =
            v3_session_request(&V3_TEST_CHALLENGE, Body::from_stream(stream::iter(chunks)));
        assert_outer_rejection(
            v3_rejection(streamed).await,
            StatusCode::PAYLOAD_TOO_LARGE,
            None,
        );
    }

    #[tokio::test]
    async fn v3_session_body_at_the_cap_reaches_the_handshake() {
        // Whitespace is valid JSON padding, so a hello padded to exactly the
        // cap passes the size checks and is answered.
        let client_hello = ClientHello::new(V3_TEST_CHALLENGE);
        let mut body = client_hello.request_body.clone();
        body.resize(MAX_V3_SESSION_REQUEST_BYTES, b' ');

        let body_length = body.len();
        let mut request = v3_session_request(&V3_TEST_CHALLENGE, body);
        request
            .headers_mut()
            .insert(header::CONTENT_LENGTH, HeaderValue::from(body_length));
        let answer = accept_v3_client_hello(request)
            .await
            .expect("a body at the cap is accepted");
        assert_eq!(answer.challenge, V3_TEST_CHALLENGE);
    }

    #[tokio::test]
    async fn v3_session_outer_checks_refuse_before_reading_the_body() {
        let mut wrong_content_type = v3_session_request(&V3_TEST_CHALLENGE, unpolled_body());
        wrong_content_type
            .headers_mut()
            .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert_outer_rejection(
            v3_rejection(wrong_content_type).await,
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            None,
        );

        let mut forbidden_header = v3_session_request(&V3_TEST_CHALLENGE, unpolled_body());
        forbidden_header.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer stolen"),
        );
        assert_outer_rejection(
            v3_rejection(forbidden_header).await,
            StatusCode::BAD_REQUEST,
            None,
        );

        let mut query_string = v3_session_request(&V3_TEST_CHALLENGE, unpolled_body());
        *query_string.uri_mut() = Uri::from_static("/v3/session?retry=1");
        assert_outer_rejection(
            v3_rejection(query_string).await,
            StatusCode::BAD_REQUEST,
            None,
        );

        let mut missing_routing_key = v3_session_request(&V3_TEST_CHALLENGE, unpolled_body());
        missing_routing_key
            .headers_mut()
            .remove(&ROUTING_KEY_HEADER);
        assert_outer_rejection(
            v3_rejection(missing_routing_key).await,
            StatusCode::BAD_REQUEST,
            None,
        );
    }

    #[tokio::test]
    async fn v3_session_routing_key_must_equal_the_challenge() {
        let client_hello = ClientHello::new(V3_TEST_CHALLENGE);
        let other_routing_key = [0x44; HANDSHAKE_CHALLENGE_BYTES];
        let request = v3_session_request(&other_routing_key, client_hello.request_body.clone());
        assert_outer_rejection(v3_rejection(request).await, StatusCode::BAD_REQUEST, None);

        // The same hello with a matching routing key is answered.
        v3_answer(&client_hello).await;
    }

    #[tokio::test]
    async fn v3_session_rejects_a_bad_client_hello_like_a_malformed_v2_session() {
        let encoded_challenge = STANDARD.encode(V3_TEST_CHALLENGE);
        let valid_hello = ClientHello::new(V3_TEST_CHALLENGE);
        let hello: serde_json::Value = serde_json::from_slice(&valid_hello.request_body).unwrap();
        let valid_share = STANDARD
            .decode(hello["key_shares"][0]["key_share"].as_str().unwrap())
            .unwrap();
        let hello_with_share = |share: &[u8]| {
            serde_json::json!({
                "version": 3,
                "challenge": encoded_challenge,
                "key_shares": [{ "key_exchange": "X25519MLKEM768", "key_share": STANDARD.encode(share) }],
            })
            .to_string()
        };

        let wrong_version = String::from_utf8(valid_hello.request_body)
            .unwrap()
            .replacen(r#""version":3"#, r#""version":2"#, 1);
        let unknown_key_exchange = serde_json::json!({
            "version": 3,
            "challenge": encoded_challenge,
            "key_shares": [{ "key_exchange": "X25519", "key_share": encoded_challenge }],
        })
        .to_string();
        let one_byte_short = hello_with_share(&valid_share[1..]);
        let one_byte_long = hello_with_share(&[valid_share.as_slice(), &[0]].concat());
        let mut unreduced_ml_kem = valid_share.clone();
        unreduced_ml_kem[..3].fill(0xff);
        let mut zero_x25519 = valid_share.clone();
        let x25519_start = zero_x25519.len() - X25519_PUBLIC_KEY_BYTES;
        zero_x25519[x25519_start..].fill(0);

        let malformed_v2_session = OuterError::BadRequest.into_response();
        let expected_status = malformed_v2_session.status();
        let expected_headers = malformed_v2_session.headers().clone();
        let expected_body = to_bytes(malformed_v2_session.into_body(), usize::MAX)
            .await
            .unwrap();

        for body in [
            "not json".to_string(),
            wrong_version,
            unknown_key_exchange,
            one_byte_short,
            one_byte_long,
            hello_with_share(&unreduced_ml_kem),
            hello_with_share(&zero_x25519),
        ] {
            let response = v3_rejection(v3_session_request(&V3_TEST_CHALLENGE, body)).await;
            assert_eq!(response.status(), expected_status);
            assert_eq!(response.headers(), &expected_headers);
            let response_body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            assert_eq!(response_body, expected_body);
        }
    }

    #[tokio::test]
    async fn v3_session_response_has_exactly_five_fields() {
        let answer = v3_answer(&ClientHello::new(V3_TEST_CHALLENGE)).await;
        let session_id = answer.secrets.session_id();
        let attestation_document = b"attestation document";

        let response =
            CreateSessionV3Response::new(&answer.server_hello, session_id, attestation_document);
        let serde_json::Value::Object(fields) = serde_json::to_value(response).unwrap() else {
            panic!("the response is a JSON object");
        };

        let mut names = fields.keys().map(String::as_str).collect::<Vec<_>>();
        names.sort_unstable();
        assert_eq!(
            names,
            [
                "attestation_document",
                "expires_in_seconds",
                "server_hello",
                "session_id",
                "version",
            ]
        );
        assert_eq!(fields["version"], 3);
        let server_hello = STANDARD
            .decode(fields["server_hello"].as_str().unwrap())
            .unwrap();
        assert_eq!(server_hello, answer.server_hello);
        assert_eq!(fields["session_id"], session_id.to_string());
        assert_eq!(
            fields["attestation_document"],
            STANDARD.encode(attestation_document)
        );
        assert_eq!(fields["expires_in_seconds"], SESSION_LIFETIME.as_secs());
    }

    #[tokio::test]
    async fn v3_attestation_binds_the_transcript_and_challenge_without_a_public_key() {
        const V3_USER_DATA_BYTES: usize = 78;
        let answer = v3_answer(&ClientHello::new(V3_TEST_CHALLENGE)).await;

        let NsmRequest::Attestation {
            user_data,
            public_key,
            nonce,
        } = v3_attestation_request(&answer)
        else {
            panic!("a V3 session requests an attestation document");
        };

        let user_data = user_data.expect("user_data is set").into_vec();
        assert_eq!(user_data.len(), V3_USER_DATA_BYTES);
        assert_eq!(user_data, answer.attestation_user_data);
        assert_eq!(
            nonce.expect("nonce is set").into_vec(),
            V3_TEST_CHALLENGE.to_vec()
        );
        assert!(public_key.is_none());
    }

    #[tokio::test]
    async fn v3_session_serves_v2_requests_sealed_with_client_derived_keys() {
        let client_hello = ClientHello::new(V3_TEST_CHALLENGE);
        let answer = v3_answer(&client_hello).await;
        let server_hello = answer.server_hello.clone();
        let session_id = answer.secrets.session_id();

        let sessions = Arc::new(SessionStore::new(NonZeroUsize::new(2).unwrap()));
        let replay_budget = Arc::new(ReplayBudget::new(NonZeroUsize::new(128).unwrap()));
        store_session(&sessions, &replay_budget, answer.secrets, answer.challenge).unwrap();

        let client = client_hello.finish(&server_hello);
        assert_eq!(client.secrets.session_id(), session_id);

        let dispatches = Arc::new(AtomicUsize::new(0));
        let router = request_router(counting_application(&dispatches), sessions);
        let request_id = RequestId::from_bytes([0x34; 16]);
        let record = seal_request(&client.secrets, request_id, "/count", None);
        let response = router
            .oneshot(outer_request(session_id, &V3_TEST_CHALLENGE, record))
            .await
            .unwrap();

        let records = decrypt_records(&client.secrets, request_id, response).await;
        assert!(matches!(&records[0], ResponseRecord::Start(start) if start.status() == 204));
        assert_eq!(dispatches.load(Ordering::SeqCst), 1);
    }
}
