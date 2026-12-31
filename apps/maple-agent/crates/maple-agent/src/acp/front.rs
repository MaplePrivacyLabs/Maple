//! The client's end of `maple-agent acp`: it joins the shared host, and while
//! nobody is signed in it answers the client itself.
//!
//! The host accepts an ACP connection only for a signed-in account. Clients,
//! and the ACP registry's check, expect `initialize` to answer before that and
//! to name the ways to sign in. So a signed-out client gets its handshake and
//! `authenticate` here, and its first request after sign-in joins the host.

use super::handler::initialize_response;
use super::transport::MAX_ACP_FRAME_BYTES;
use agent_client_protocol::Error;
use agent_client_protocol::v1::schema::{
    AuthMethod, AuthMethodAgent, AuthMethodTerminal, AuthenticateRequest, AuthenticateResponse,
    InitializeRequest,
};
use serde_json::Value;
use std::future::Future;
use std::pin::Pin;
use tokio::io::{
    AsyncBufRead, AsyncBufReadExt as _, AsyncRead, AsyncReadExt as _, AsyncWrite,
    AsyncWriteExt as _, BufReader,
};

/// The argument a client appends to its `maple-agent acp` command to run
/// terminal sign-in.
pub const TERMINAL_LOGIN_ARG: &str = "--login";

const UNAVAILABLE: &str = "Maple could not open this connection. Your saved sign-in may need the network to be checked. Try again.";

/// A provider Maple signs in with through the browser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserSignIn {
    Github,
    Google,
    Apple,
}

impl BrowserSignIn {
    const ALL: [Self; 3] = [Self::Github, Self::Google, Self::Apple];

    fn id(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Google => "google",
            Self::Apple => "apple",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Github => "Sign in with GitHub",
            Self::Google => "Sign in with Google",
            Self::Apple => "Sign in with Apple",
        }
    }

    pub(super) fn from_request(request: &AuthenticateRequest) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|method| method.id() == &*request.method_id.0)
    }
}

/// The ways to sign in this build and client support together. ACP allows
/// `terminal` methods only for clients that say they can run them.
fn auth_methods(request: &InitializeRequest, browser_sign_in: bool) -> Vec<AuthMethod> {
    let mut methods = Vec::new();
    if browser_sign_in {
        methods.extend(BrowserSignIn::ALL.map(|method| {
            AuthMethod::Agent(
                AuthMethodAgent::new(method.id(), method.name())
                    .description("Opens your browser to sign in to Maple.".to_string()),
            )
        }));
    }
    if request.client_capabilities.auth.terminal {
        methods.push(AuthMethod::Terminal(
            AuthMethodTerminal::new("password", "Sign in with email and password")
                .description("Asks for your Maple email and password in a terminal.".to_string())
                .args(vec![TERMINAL_LOGIN_ARG.to_string()]),
        ));
    }
    methods
}

/// The shared host, as the process a client started reaches it.
pub trait AcpHost: Sync {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send;

    /// Whether this build can finish a browser sign-in.
    fn browser_sign_in(&self) -> bool;

    /// Open a connection to the host; `None` when it needs a sign-in first.
    fn attach(&self) -> impl Future<Output = Result<Option<Self::Stream>, String>> + Send;

    /// Sign in through the browser. Dropping the future cancels the attempt.
    fn sign_in(&self, method: BrowserSignIn) -> impl Future<Output = Result<(), String>> + Send;
}

/// An `authenticate` request whose browser sign-in is still running.
struct PendingSignIn<'a> {
    request_id: Value,
    work: Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>,
}

#[derive(serde::Deserialize)]
struct Message {
    id: Option<Value>,
    method: Option<String>,
    #[serde(default)]
    params: Value,
}

/// Serve one ACP client on `input` and `output` until either side closes.
pub async fn serve_client<H, R, W>(host: &H, input: R, mut output: W) -> Result<(), String>
where
    H: AcpHost,
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut input = BufReader::new(input);
    let mut frame = Vec::new();
    // The client's `initialize`, answered here and still owed to the host.
    let mut initialize: Option<Vec<u8>> = None;
    let mut pending: Option<PendingSignIn<'_>> = None;
    loop {
        let more = tokio::select! {
            // A sign-in that just finished is not cancelled any more.
            biased;
            result = async { pending.as_mut().expect("guarded").work.as_mut().await },
                if pending.is_some() =>
            {
                let done = pending.take().expect("guarded");
                let result = result
                    .map(|()| AuthenticateResponse::new())
                    .map_err(|error| Error::internal_error().data(error));
                respond(&mut output, done.request_id, result).await?;
                continue;
            }
            more = read_frame(&mut input, &mut frame) => more?,
        };
        if !more {
            return Ok(());
        }
        let line = std::mem::take(&mut frame);
        if line.trim_ascii().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Message>(&line) else {
            respond::<()>(&mut output, Value::Null, Err(Error::parse_error())).await?;
            continue;
        };
        let Some(method) = message.method else {
            continue;
        };
        let Some(id) = message.id else {
            if method == "$/cancel_request"
                && let Some(cancelled) =
                    pending.take_if(|pending| message.params["requestId"] == pending.request_id)
            {
                let error = Error::request_cancelled();
                respond::<()>(&mut output, cancelled.request_id, Err(error)).await?;
            }
            continue;
        };
        match method.as_str() {
            "authenticate" => {
                let method = serde_json::from_value::<AuthenticateRequest>(message.params)
                    .ok()
                    .filter(|_| host.browser_sign_in())
                    .and_then(|request| BrowserSignIn::from_request(&request));
                let Some(method) = method else {
                    let error = Error::invalid_params().data("Unknown Maple sign-in method");
                    respond::<()>(&mut output, id, Err(error)).await?;
                    continue;
                };
                // Choosing again, perhaps after closing the browser tab,
                // replaces the attempt that still waits for it.
                if let Some(previous) = pending.take() {
                    let error = Error::request_cancelled();
                    respond::<()>(&mut output, previous.request_id, Err(error)).await?;
                }
                pending = Some(PendingSignIn {
                    request_id: id,
                    work: Box::pin(host.sign_in(method)),
                });
            }
            // Someone may have signed in since: here, in a terminal or in the
            // desktop app. Joining the host is how to find out.
            method => {
                // Lists the ways to sign in whether or not someone has.
                let answer = if method == "initialize" {
                    match serde_json::from_value(message.params) {
                        Ok(request) => {
                            let methods = auth_methods(&request, host.browser_sign_in());
                            Some(initialize_response().auth_methods(methods))
                        }
                        Err(error) => {
                            let error = Error::invalid_params().data(error.to_string());
                            respond::<()>(&mut output, id, Err(error)).await?;
                            continue;
                        }
                    }
                } else {
                    None
                };
                let saved = initialize.as_deref().filter(|_| answer.is_none());
                match open(host, saved.unwrap_or(&line)).await {
                    Ok(Some((mut stream, reply))) => {
                        if let Some(pending) = pending.take() {
                            let done = Ok(AuthenticateResponse::new());
                            respond(&mut output, pending.request_id, done).await?;
                        }
                        if let Some(answer) = answer {
                            respond(&mut output, id, Ok(answer)).await?;
                        } else if saved.is_some() {
                            // The client already has its answer to `initialize`.
                            write_frame(&mut stream, &line).await?;
                        } else {
                            write_frame(&mut output, &reply).await?;
                        }
                        return relay(input, output, stream).await;
                    }
                    Ok(None) => {
                        if let Some(answer) = answer {
                            initialize = Some(line);
                            respond(&mut output, id, Ok(answer)).await?;
                        } else {
                            let error =
                                Error::auth_required().data("Sign in to Maple, then try again.");
                            respond::<()>(&mut output, id, Err(error)).await?;
                        }
                    }
                    Err(error) => {
                        // Clients show this reply; stderr often goes unseen.
                        let reply = Error::internal_error().data(error.clone());
                        respond::<()>(&mut output, id, Err(reply)).await?;
                        if answer.is_some() {
                            return Err(error);
                        }
                    }
                }
            }
        }
    }
}

/// Join the host and give it `first`; returns the connection and the host's
/// first frame, or `None` when Maple needs a sign-in.
async fn open<H: AcpHost>(
    host: &H,
    first: &[u8],
) -> Result<Option<(BufReader<H::Stream>, Vec<u8>)>, String> {
    // The host checks a saved sign-in only after it accepts the connection,
    // and closes without a reply when that fails. It forgets a sign-in the
    // server refused, so a second attempt tells that apart from being offline.
    for _ in 0..2 {
        let Some(stream) = host.attach().await? else {
            return Ok(None);
        };
        let mut stream = BufReader::new(stream);
        let mut reply = Vec::new();
        if write_frame(&mut stream, first).await.is_ok()
            && matches!(read_frame(&mut stream, &mut reply).await, Ok(true))
        {
            return Ok(Some((stream, reply)));
        }
    }
    Err(UNAVAILABLE.to_string())
}

/// Copy frames both ways until either side closes.
async fn relay<R, W, S>(
    mut input: BufReader<R>,
    mut output: W,
    stream: BufReader<S>,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (mut read, mut write) = tokio::io::split(stream);
    tokio::select! {
        result = tokio::io::copy(&mut input, &mut write) => result,
        result = tokio::io::copy(&mut read, &mut output) => result,
    }
    .map(|_| ())
    .map_err(|error| error.to_string())
}

/// Read up to and including the next newline into `frame`; false at the end
/// of the input. A dropped call loses nothing: call again with the same
/// `frame`.
async fn read_frame<R>(input: &mut R, frame: &mut Vec<u8>) -> Result<bool, String>
where
    R: AsyncBufRead + Unpin,
{
    let room = (MAX_ACP_FRAME_BYTES + 1).saturating_sub(frame.len());
    input
        .take(room as u64)
        .read_until(b'\n', frame)
        .await
        .map_err(|error| error.to_string())?;
    if frame.is_empty() {
        return Ok(false);
    }
    if !frame.ends_with(b"\n") {
        if frame.len() > MAX_ACP_FRAME_BYTES {
            return Err("ACP frame exceeds the 10 MiB limit".to_string());
        }
        // The input ended without a final newline.
        frame.push(b'\n');
    }
    Ok(true)
}

async fn write_frame<W: AsyncWrite + Unpin>(output: &mut W, frame: &[u8]) -> Result<(), String> {
    async {
        output.write_all(frame).await?;
        output.flush().await
    }
    .await
    .map_err(|error| error.to_string())
}

async fn respond<T: serde::Serialize>(
    output: &mut (impl AsyncWrite + Unpin),
    id: Value,
    result: Result<T, Error>,
) -> Result<(), String> {
    let mut reply = match result {
        Ok(result) => serde_json::json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => serde_json::json!({"jsonrpc": "2.0", "id": id, "error": error}),
    }
    .to_string();
    reply.push('\n');
    write_frame(output, reply.as_bytes()).await
}

#[cfg(test)]
#[path = "front_tests.rs"]
mod tests;
