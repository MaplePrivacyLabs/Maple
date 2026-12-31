//! PyO3 bindings for the Maple Rust SDK. Stream attested, encrypted inference
//! responses with request deadlines, idle timeouts and cancellation.

use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant as StdInstant};

use bytes::Bytes;
use futures_util::StreamExt;
use http::{HeaderName, HeaderValue, Method, Request};
use maple_sdk::{
    Error as SdkError, OpenSecretClient, OpenSecretResponseBody, Pcr0Environment, ReleaseVerifier,
    TransportV2CacheNamespaceRoot,
};
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::PyBytes;
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, watch};
use tokio::task::AbortHandle;
use tokio::time::Instant;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SIGNAL_INTERVAL: Duration = Duration::from_millis(150);
const MAX_API_KEY_BYTES: usize = 16 * 1024;
const MAX_TIMEOUT_S: f64 = 2_592_000.0; // 30 days; avoids Duration/Instant overflow
// Mirror the Rust SDK's private is_allowed_inference_endpoint check.
const ALLOWED_PATHS: &[(&str, &str)] = &[
    ("GET", "/v1/models"),
    ("GET", "/v1/models/catalog"),
    ("POST", "/v1/chat/completions"),
    ("POST", "/v1/embeddings"),
    ("POST", "/v1/systemone"),
    ("POST", "/v1/audio/speech"),
    ("POST", "/v1/audio/transcriptions"),
];

type PreparedResponse = (
    u16,
    Vec<(String, String)>,
    OpenSecretResponseBody,
    bool,
    Instant,
    Option<StdInstant>,
);
type PreparedResult = Result<PreparedResponse, (&'static str, String)>;

static RUNTIME: OnceLock<Result<(u32, Runtime), String>> = OnceLock::new();
static PROD_VERIFIER: OnceLock<Result<ReleaseVerifier, String>> = OnceLock::new();
static DEV_VERIFIER: OnceLock<Result<ReleaseVerifier, String>> = OnceLock::new();

fn fork_error() -> PyErr {
    py_err(
        "Config",
        "maple_sdk runtime cannot be used after os.fork(); use spawn or forkserver",
    )
}

fn runtime() -> PyResult<&'static Runtime> {
    let pid = std::process::id();
    let (owner_pid, rt) = RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("maple-sdk")
                .enable_all()
                .build()
                .map(|rt| (pid, rt))
                .map_err(|e| e.to_string())
        })
        .as_ref()
        .map_err(|_| py_err("Config", "maple_sdk runtime unavailable"))?;
    if *owner_pid != pid {
        return Err(fork_error());
    }
    Ok(rt)
}

fn verifier(env: Pcr0Environment) -> Result<ReleaseVerifier, String> {
    let slot = match env {
        Pcr0Environment::Production => &PROD_VERIFIER,
        Pcr0Environment::Development => &DEV_VERIFIER,
    };
    slot.get_or_init(|| ReleaseVerifier::new(env).map_err(|e| e.to_string()))
        .clone()
}

#[derive(Clone)]
struct CancelState {
    tx: watch::Sender<bool>,
}

impl CancelState {
    fn new() -> Self {
        let (tx, _rx) = watch::channel(false);
        Self { tx }
    }
    fn cancel(&self) {
        self.tx.send_replace(true);
    }
    fn is_cancelled(&self) -> bool {
        *self.tx.borrow()
    }
    async fn cancelled(&self) {
        let mut rx = self.tx.subscribe();
        let _ = rx.wait_for(|v| *v).await;
    }
}

pyo3::create_exception!(maple_sdk, MapleError, PyException);

fn py_err(kind: &str, message: impl Into<String>) -> PyErr {
    let message = message.into();
    let err = PyErr::new::<MapleError, _>(message.clone());
    Python::attach(|py| {
        let value = err.value(py);
        let _ = value.setattr("kind", kind);
        let _ = value.setattr("message", message);
    });
    err
}

fn err_kind_msg(error: &SdkError) -> (&'static str, String) {
    match error {
        SdkError::AttestationVerificationFailed(detail) => (
            "Attestation",
            format!("attestation verification failed: {detail}"),
        ),
        SdkError::Http(http) if http.is_timeout() => ("Timeout", "request timed out".into()),
        SdkError::Http(_) | SdkError::Io(_) => ("Network", "network request failed".into()),
        SdkError::Configuration(_)
        | SdkError::Serialization(_)
        | SdkError::Utf8(_)
        | SdkError::Base64Decode(_) => ("Config", "invalid request configuration".into()),
        SdkError::InvalidResponse(detail) => ("Protocol", format!("invalid response: {detail}")),
        SdkError::Passkey2faRequired | SdkError::PasskeyRestartRequired => {
            ("Protocol", error.to_string())
        }
        SdkError::Cbor(_) | SdkError::Crypto(_) => {
            ("Attestation", "attestation decode failed".into())
        }
        SdkError::Decryption(_)
        | SdkError::Encryption(_)
        | SdkError::Session(_)
        | SdkError::Authentication(_)
        | SdkError::Api { .. }
        | SdkError::Other(_) => ("Protocol", "secure protocol failure".into()),
    }
}

#[pyclass(module = "maple_sdk")]
#[derive(Clone)]
struct CancelToken {
    state: Arc<CancelState>,
}

#[pymethods]
impl CancelToken {
    #[new]
    fn new() -> Self {
        Self {
            state: Arc::new(CancelState::new()),
        }
    }
    fn cancel(&self) {
        self.state.cancel();
    }
    #[getter]
    fn is_cancelled(&self) -> bool {
        self.state.is_cancelled()
    }
}

enum StreamMsg {
    Chunk(Bytes),
    Error(&'static str, String),
    End,
}

#[pyclass(module = "maple_sdk")]
struct MapleResponse {
    #[pyo3(get)]
    status: u16,
    #[pyo3(get)]
    headers: Vec<(String, String)>,
    // Manually dropped: a forked child must never touch inherited Tokio state.
    rx: ManuallyDrop<Mutex<Option<mpsc::Receiver<StreamMsg>>>>,
    token: ManuallyDrop<Arc<CancelState>>,
    abort: ManuallyDrop<AbortHandle>,
    timed_out: Arc<AtomicBool>,
    closed: AtomicBool,
    non_sse_deadline: Option<StdInstant>,
    owner_pid: u32,
}

impl MapleResponse {
    fn check_pid(&self) -> PyResult<()> {
        if self.owner_pid != std::process::id() {
            Err(fork_error())
        } else {
            Ok(())
        }
    }

    fn interruption(&self) -> Option<StreamMsg> {
        if self.token.is_cancelled() || self.closed.load(Ordering::SeqCst) {
            return Some(StreamMsg::Error("Cancelled", "request cancelled".into()));
        }
        if self.timed_out.load(Ordering::SeqCst) {
            self.abort.abort();
            return Some(StreamMsg::Error(
                "Timeout",
                "stream deadline exceeded".into(),
            ));
        }
        if let Some(deadline) = self.non_sse_deadline
            && StdInstant::now() >= deadline
        {
            self.abort.abort();
            return Some(StreamMsg::Error(
                "Timeout",
                "request deadline exceeded".into(),
            ));
        }
        None
    }

    fn poll_receive(&self) -> Option<StreamMsg> {
        let mut guard = self.rx.lock().unwrap_or_else(|p| p.into_inner());
        let Some(rx) = guard.as_mut() else {
            return Some(StreamMsg::End);
        };
        if let Some(msg) = self.interruption() {
            *guard = None;
            return Some(msg);
        }
        match rx.try_recv() {
            Ok(msg) => {
                if !matches!(msg, StreamMsg::Chunk(_)) {
                    *guard = None;
                }
                Some(msg)
            }
            Err(mpsc::error::TryRecvError::Empty) => None,
            Err(mpsc::error::TryRecvError::Disconnected) => {
                *guard = None;
                if self.timed_out.load(Ordering::SeqCst) {
                    Some(StreamMsg::Error(
                        "Timeout",
                        "stream deadline exceeded".into(),
                    ))
                } else {
                    Some(StreamMsg::Error(
                        "Protocol",
                        "stream ended without authenticated finality".into(),
                    ))
                }
            }
        }
    }

    fn finish_on_signal(&self) {
        self.abort.abort();
        let mut guard = self.rx.lock().unwrap_or_else(|p| p.into_inner());
        *guard = None;
    }
}

impl Drop for MapleResponse {
    fn drop(&mut self) {
        if self.owner_pid != std::process::id() {
            // Leak the inherited handles without locking or touching Tokio.
            return;
        }
        self.abort.abort();
        // SAFETY: each field is dropped exactly once, only in the owning process.
        unsafe {
            ManuallyDrop::drop(&mut self.rx);
            ManuallyDrop::drop(&mut self.abort);
            ManuallyDrop::drop(&mut self.token);
        }
    }
}

#[pymethods]
impl MapleResponse {
    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    fn __exit__(
        &self,
        _exc_type: &Bound<'_, PyAny>,
        _exc_value: &Bound<'_, PyAny>,
        _traceback: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        self.close()
    }
    fn iter_chunks(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }
    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Py<PyBytes>>> {
        self.check_pid()?;
        loop {
            if let Some(msg) = self.poll_receive() {
                return match msg {
                    StreamMsg::Chunk(bytes) => Ok(Some(PyBytes::new(py, &bytes).unbind())),
                    StreamMsg::Error(kind, msg) => Err(py_err(kind, msg)),
                    StreamMsg::End => Ok(None),
                };
            }
            if let Err(err) = py.check_signals() {
                self.finish_on_signal();
                return Err(err);
            }
            py.detach(|| std::thread::sleep(Duration::from_millis(10)));
        }
    }
    fn cancel(&self) -> PyResult<()> {
        self.check_pid()?;
        self.token.cancel();
        Ok(())
    }
    fn close(&self) -> PyResult<()> {
        self.check_pid()?;
        let mut guard = self.rx.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(rx) = guard.as_mut() {
            self.closed.store(true, Ordering::SeqCst);
            self.abort.abort();
            rx.close();
            while rx.try_recv().is_ok() {}
        }
        Ok(())
    }
}

fn parse_base_url(raw: &str, allow_insecure_loopback: bool) -> Result<String, &'static str> {
    let raw = raw.trim();
    if raw.contains(['@', '?', '#', '\\']) || raw.chars().any(char::is_whitespace) {
        return Err("invalid base_url");
    }
    let (rest, https) = if let Some(rest) = raw.strip_prefix("https://") {
        (rest, true)
    } else if let Some(rest) = raw.strip_prefix("http://") {
        (rest, false)
    } else {
        return Err("base_url must use https://");
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return Err("invalid base_url");
    }
    if !https {
        if !allow_insecure_loopback {
            return Err("http:// requires allow_insecure_loopback=True");
        }
        let (host, port) = if let Some(after) = authority.strip_prefix('[') {
            let Some((h, tail)) = after.split_once(']') else {
                return Err("invalid base_url");
            };
            let port = match tail.strip_prefix(':') {
                Some(p) => Some(p),
                None if tail.is_empty() => None,
                None => return Err("invalid base_url"),
            };
            (format!("[{h}]"), port)
        } else if let Some((h, p)) = authority.split_once(':') {
            (h.to_string(), Some(p))
        } else {
            (authority.to_string(), None)
        };
        let host_ok = host.eq_ignore_ascii_case("localhost")
            || matches!(host.as_str(), "127.0.0.1" | "[::1]");
        let port_ok = port.is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
        if !host_ok || !port_ok {
            return Err("http:// only allowed for exact loopback hosts");
        }
    } else if authority.ends_with(':') {
        return Err("invalid base_url");
    }
    let parsed = url::Url::parse(raw).map_err(|_| "invalid base_url")?;
    if parsed.host_str().is_none() {
        return Err("invalid base_url");
    }
    if !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("invalid base_url");
    }
    if !parsed.path().is_empty() && parsed.path() != "/" {
        return Err("base_url must not include a path");
    }
    Ok(parsed.as_str().trim_end_matches('/').to_string())
}

fn parse_namespace(
    root: Option<&Bound<'_, PyAny>>,
) -> PyResult<Option<TransportV2CacheNamespaceRoot>> {
    let Some(obj) = root else { return Ok(None) };
    if let Ok(bytes) = obj.cast::<PyBytes>() {
        let raw = bytes.as_bytes();
        if raw.len() != 32 {
            return Err(py_err(
                "Config",
                "cache_namespace_root must be exactly 32 bytes",
            ));
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(raw);
        return Ok(Some(TransportV2CacheNamespaceRoot::from_bytes(arr)));
    }
    if let Ok(text) = obj.extract::<String>() {
        return TransportV2CacheNamespaceRoot::from_base64(&text)
            .map(Some)
            .map_err(|_| {
                py_err(
                    "Config",
                    "cache_namespace_root must be canonical padded base64 for 32 bytes",
                )
            });
    }
    Err(py_err(
        "Config",
        "cache_namespace_root must be bytes or str",
    ))
}

#[pyclass(module = "maple_sdk")]
struct MapleClient {
    inner: Arc<OpenSecretClient>,
}

#[pymethods]
impl MapleClient {
    #[new]
    #[pyo3(signature = (
        base_url = "https://enclave.trymaple.ai",
        pcr0_env = "production",
        *,
        cache_namespace_root = None,
        allow_insecure_loopback = false
    ))]
    fn new(
        base_url: &str,
        pcr0_env: &str,
        cache_namespace_root: Option<&Bound<'_, PyAny>>,
        allow_insecure_loopback: bool,
    ) -> PyResult<Self> {
        let env = match pcr0_env {
            "production" => Pcr0Environment::Production,
            "development" => Pcr0Environment::Development,
            _ => {
                return Err(py_err(
                    "Config",
                    "pcr0_env must be production or development",
                ));
            }
        };
        let base =
            parse_base_url(base_url, allow_insecure_loopback).map_err(|m| py_err("Config", m))?;
        let namespace = parse_namespace(cache_namespace_root)?;
        let verifier =
            verifier(env).map_err(|_| py_err("Config", "release verifier unavailable"))?;
        let mut client =
            OpenSecretClient::new_with_release_verifier(base, verifier).map_err(|e| {
                let (k, m) = err_kind_msg(&e);
                py_err(k, m)
            })?;
        if let Some(root) = namespace {
            client = client.with_cache_namespace_root(root);
        }
        Ok(Self {
            inner: Arc::new(client),
        })
    }

    #[pyo3(signature = (
        method,
        path,
        headers,
        body,
        api_key,
        *,
        request_timeout_s = 300.0,
        stream_idle_timeout_s = 360.0,
        cancel_token = None
    ))]
    #[allow(clippy::too_many_arguments)]
    fn request(
        &self,
        py: Python<'_>,
        method: &str,
        path: &str,
        headers: Vec<(String, String)>,
        body: Option<&Bound<'_, PyBytes>>,
        api_key: &str,
        request_timeout_s: f64,
        stream_idle_timeout_s: f64,
        cancel_token: Option<Py<CancelToken>>,
    ) -> PyResult<MapleResponse> {
        // Match Transport V2's credential limits before starting a handshake.
        if api_key.is_empty()
            || api_key.len() > MAX_API_KEY_BYTES
            || !api_key.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(py_err(
                "Config",
                "api_key must contain 1 to 16384 printable ASCII characters without spaces",
            ));
        }
        if !request_timeout_s.is_finite() || !(0.0..=MAX_TIMEOUT_S).contains(&request_timeout_s) {
            return Err(py_err(
                "Config",
                "request_timeout_s must be finite, non-negative and <= 30 days",
            ));
        }
        if !stream_idle_timeout_s.is_finite()
            || !(0.0..=MAX_TIMEOUT_S).contains(&stream_idle_timeout_s)
        {
            return Err(py_err(
                "Config",
                "stream_idle_timeout_s must be finite, non-negative and <= 30 days",
            ));
        }
        if !path.starts_with('/') || path.contains("://") || path.contains('#') {
            return Err(py_err(
                "Config",
                "path must be relative (e.g. /v1/chat/completions)",
            ));
        }
        let method = Method::from_bytes(method.as_bytes())
            .map_err(|_| py_err("Config", "invalid HTTP method"))?;
        let path_only = path.split('?').next().unwrap_or(path);
        if !ALLOWED_PATHS.contains(&(method.as_str(), path_only)) {
            return Err(py_err("Config", "endpoint is not allowed"));
        }
        let mut builder = Request::builder().method(method).uri(path);
        for (name, value) in &headers {
            let hn = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| py_err("Config", "invalid header name"))?;
            let hv = HeaderValue::from_str(value)
                .map_err(|_| py_err("Config", "invalid header value"))?;
            builder = builder.header(hn, hv);
        }
        let body_bytes = body.map(|b| b.as_bytes().to_vec()).unwrap_or_default();
        let request = builder
            .body(Bytes::from(body_bytes))
            .map_err(|_| py_err("Config", "could not build request"))?;

        let token = cancel_token
            .map(|t| t.borrow(py).state.clone())
            .unwrap_or_else(|| Arc::new(CancelState::new()));
        let api_key = api_key.to_string();
        let request_timeout = Duration::try_from_secs_f64(request_timeout_s)
            .map_err(|_| py_err("Config", "invalid request_timeout_s"))?;
        let idle_timeout = Duration::try_from_secs_f64(stream_idle_timeout_s)
            .map_err(|_| py_err("Config", "invalid stream_idle_timeout_s"))?;
        let rt = runtime()?;
        let inner = Arc::clone(&self.inner);
        let token_for_task = Arc::clone(&token);
        let token_for_send = Arc::clone(&token);
        let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
        let task = rt.spawn(async move {
            let result: PreparedResult = async {
                let deadline = Instant::now()
                    .checked_add(request_timeout)
                    .ok_or(("Config", "request deadline overflow".to_string()))?;
                if token_for_send.is_cancelled() {
                    return Err(("Cancelled", "request cancelled".to_string()));
                }
                let send = inner.send_inference_request_with_api_key(request, api_key);
                tokio::pin!(send);
                let response = tokio::select! {
                    biased;
                    _ = token_for_send.cancelled() => return Err(("Cancelled", "request cancelled".to_string())),
                    timed = tokio::time::timeout_at(deadline, &mut send) => match timed {
                        Err(_) => return Err(("Timeout", "request timed out".to_string())),
                        Ok(Err(e)) => {
                            let (k, m) = err_kind_msg(&e);
                            return Err((k, m));
                        }
                        Ok(Ok(r)) => r,
                    },
                };
                let (parts, body) = response.into_parts();
                let status = parts.status.as_u16();
                let headers: Vec<(String, String)> = parts
                    .headers
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.as_str().to_string(),
                            std::str::from_utf8(v.as_bytes()).unwrap_or("").to_string(),
                        )
                    })
                    .collect();
                let sse = parts
                    .headers
                    .get("content-type")
                    .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
                    .map(|v| {
                        v.split(';')
                            .next()
                            .unwrap_or("")
                            .trim()
                            .eq_ignore_ascii_case("text/event-stream")
                    })
                    .unwrap_or(false);
                let non_sse_deadline = if sse { None } else { Some(deadline.into_std()) };
                Ok((status, headers, body, sse, deadline, non_sse_deadline))
            }
            .await;
            let _ = done_tx.send(result);
        });
        let prepared = loop {
            let wait = py.detach(|| {
                rt.block_on(async { tokio::time::timeout(SIGNAL_INTERVAL, &mut done_rx).await })
            });
            match wait {
                Ok(Ok(result)) => {
                    let prepared = result.map_err(|(kind, message)| py_err(kind, message))?;
                    if let Err(err) = py.check_signals() {
                        task.abort();
                        return Err(err);
                    }
                    break prepared;
                }
                Ok(Err(_)) => {
                    task.abort();
                    return Err(py_err("Protocol", "request task ended without a response"));
                }
                Err(_) => {
                    if let Err(err) = py.check_signals() {
                        task.abort();
                        return Err(err);
                    }
                }
            }
        };
        let (status, headers, body, sse, request_deadline, non_sse_deadline) = prepared;
        let (tx, rx) = mpsc::channel::<StreamMsg>(8);
        let timed_out = Arc::new(AtomicBool::new(false));
        let handle = rt.spawn(stream_task(
            body,
            tx,
            token_for_task,
            sse,
            request_deadline,
            idle_timeout,
            Arc::clone(&timed_out),
        ));
        let abort = handle.abort_handle();
        Ok(MapleResponse {
            status,
            headers,
            rx: ManuallyDrop::new(Mutex::new(Some(rx))),
            token: ManuallyDrop::new(token),
            abort: ManuallyDrop::new(abort),
            timed_out,
            closed: AtomicBool::new(false),
            non_sse_deadline,
            owner_pid: std::process::id(),
        })
    }
}

enum SendOutcome {
    Sent,
    ClosedOrCancelled,
    TimedOut,
}

fn next_deadline(sse: bool, request_deadline: Instant, idle_timeout: Duration) -> Option<Instant> {
    let idle_deadline = Instant::now().checked_add(idle_timeout)?;
    if sse {
        Some(idle_deadline)
    } else {
        Some(std::cmp::min(idle_deadline, request_deadline))
    }
}

async fn send_msg(
    tx: &mpsc::Sender<StreamMsg>,
    token: &CancelState,
    msg: StreamMsg,
    deadline: Instant,
) -> SendOutcome {
    tokio::select! {
        biased;
        _ = token.cancelled() => SendOutcome::ClosedOrCancelled,
        _ = tokio::time::sleep_until(deadline) => SendOutcome::TimedOut,
        result = tx.send(msg) => {
            if result.is_ok() {
                SendOutcome::Sent
            } else {
                SendOutcome::ClosedOrCancelled
            }
        }
    }
}

async fn stream_task(
    mut body: OpenSecretResponseBody,
    tx: mpsc::Sender<StreamMsg>,
    token: Arc<CancelState>,
    sse: bool,
    request_deadline: Instant,
    idle_timeout: Duration,
    timed_out: Arc<AtomicBool>,
) {
    let terminal = loop {
        if token.is_cancelled() {
            return;
        }
        let Some(read_deadline) = next_deadline(sse, request_deadline, idle_timeout) else {
            return;
        };
        let next = tokio::select! {
            biased;
            _ = token.cancelled() => return,
            _ = tokio::time::sleep_until(read_deadline) => {
                timed_out.store(true, Ordering::SeqCst);
                let _ = tx.try_send(StreamMsg::Error("Timeout", "stream deadline exceeded".into()));
                return;
            }
            next = body.next() => next,
        };
        match next {
            Some(Ok(bytes)) => {
                let Some(send_deadline) = next_deadline(sse, request_deadline, idle_timeout) else {
                    return;
                };
                match send_msg(&tx, &token, StreamMsg::Chunk(bytes), send_deadline).await {
                    SendOutcome::Sent => {}
                    SendOutcome::ClosedOrCancelled => return,
                    SendOutcome::TimedOut => {
                        timed_out.store(true, Ordering::SeqCst);
                        return;
                    }
                }
            }
            Some(Err(error)) => {
                let (kind, message) = err_kind_msg(&error);
                break StreamMsg::Error(kind, message);
            }
            None => break StreamMsg::End,
        }
    };
    let Some(send_deadline) = next_deadline(sse, request_deadline, idle_timeout) else {
        return;
    };
    if matches!(
        send_msg(&tx, &token, terminal, send_deadline).await,
        SendOutcome::TimedOut
    ) {
        timed_out.store(true, Ordering::SeqCst);
    }
}

#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", VERSION)?;
    m.add("MapleError", m.py().get_type::<MapleError>())?;
    m.add_class::<CancelToken>()?;
    m.add_class::<MapleResponse>()?;
    m.add_class::<MapleClient>()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{SdkError, err_kind_msg};

    #[test]
    fn passkey_2fa_directs_users_to_update_or_sign_in_on_the_web() {
        let (kind, message) = err_kind_msg(&SdkError::Passkey2faRequired);
        assert_eq!(kind, "Protocol");
        assert!(message.contains("update your app or sign in on the web"));
    }

    #[test]
    fn passkey_restart_directs_users_back_to_the_password_step() {
        let (kind, message) = err_kind_msg(&SdkError::PasskeyRestartRequired);
        assert_eq!(kind, "Protocol");
        assert!(message.contains("Start again from the password step"));
    }
}
