//! The outbound RPC uses one bounded stream per operation on both clients.
use super::wire::{self, Command, Method};
use iroh::endpoint::{Connection, QuicTransportConfig, RecvStream};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use zeroize::Zeroizing;

pub const MAX_ORDINARY_REQUESTS: usize = 32;
pub const MAX_URGENT_REQUESTS: usize = 2;
pub const MAX_RANGE_REQUESTS: usize = 4;
pub const MAX_BULK_REQUESTS: usize = 2;
pub const MAX_REQUESTS: usize =
    MAX_ORDINARY_REQUESTS + MAX_URGENT_REQUESTS + MAX_RANGE_REQUESTS + MAX_BULK_REQUESTS;
// Limit concurrent header readers independently of admitted RPCs. Requests
// queue briefly behind a burst, under one queue-and-parse deadline. A malicious
// peer withholding headers can delay classification only until that deadline.
pub const MAX_PENDING_HEADERS: usize = 8;
pub const MAX_REQUEST_TASKS: usize = MAX_REQUESTS + MAX_PENDING_HEADERS;
pub const MAX_BIDI_STREAMS: u32 = MAX_REQUEST_TASKS as u32 + 1;
const STREAM_RECEIVE_WINDOW: u32 = 512 * 1024;
const CONNECTION_RECEIVE_WINDOW: u32 = 32 * 1024 * 1024;
const _: () = assert!(CONNECTION_RECEIVE_WINDOW > MAX_BIDI_STREAMS * STREAM_RECEIVE_WINDOW);
pub const IO_TIMEOUT: Duration = Duration::from_secs(10);
// The execution broker may wait 40 seconds for its desktop check. Leave response
// margin inside the manager's overall refresh deadline of 45 seconds.
pub const REFRESH_REPLY_TIMEOUT: Duration = Duration::from_secs(42);
// Attachments may take longer than control traffic on a slow link, but cannot
// retain an admitted stream indefinitely.
pub const TRANSFER_TIMEOUT: Duration = Duration::from_secs(60);
pub const MAX_CONTROL: usize = 64 * 1024;

pub fn transport_config() -> QuicTransportConfig {
    QuicTransportConfig::builder()
        // One event/handshake stream plus bounded request streams. The aggregate
        // window exceeds all stream windows, so unread bulk streams cannot use
        // up the flow-control credit needed by another stream.
        .max_concurrent_bidi_streams(MAX_BIDI_STREAMS.into())
        .max_concurrent_uni_streams(0u32.into())
        .stream_receive_window(STREAM_RECEIVE_WINDOW.into())
        .receive_window(CONNECTION_RECEIVE_WINDOW.into())
        .build()
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub id: u64,
    pub method: Method,
    pub send_id: Option<String>,
}

impl Header {
    pub async fn read(rx: &mut RecvStream) -> Result<Self, String> {
        tokio::time::timeout(IO_TIMEOUT, wire::read(rx, wire::MAX_PREFACE))
            .await
            .map_err(|_| "Remote request header timed out")?
            .map_err(|e| e.to_string())
    }
    pub async fn body(self, rx: &mut RecvStream) -> Result<Command, String> {
        let params = wire::read_progress(
            rx,
            body_limit(self.method),
            transfer_timeout(self.method),
            false,
        )
        .await
        .map_err(|e| e.to_string())?;
        Ok(Command {
            id: self.id,
            method: self.method,
            send_id: self.send_id,
            params,
        })
    }
}

pub fn body_limit(method: Method) -> usize {
    if matches!(
        method,
        Method::PeerInfo
            | Method::RemoteUpdateInstall
            | Method::RemoteUpdateRefresh
            | Method::UploadAttachment
            | Method::AttachmentUploadStatus
            | Method::CancelAttachmentUpload
    ) {
        wire::MAX_PREFACE
    } else if method.urgent() {
        MAX_CONTROL
    } else {
        wire::MAX_FRAME
    }
}

fn transfer_timeout(method: Method) -> Duration {
    if method.urgent() {
        IO_TIMEOUT
    } else {
        TRANSFER_TIMEOUT
    }
}

/// Let the desktop keep its typed service events and local error codes,
/// without linking its runtime into a phone. A non-response on an RPC
/// stream must close the link.
pub trait Reply: serde::de::DeserializeOwned {
    fn too_large(id: u64) -> Self;
    fn invalid() -> Self;
    fn matches(&self, id: u64) -> bool;
}

pub async fn call<R: Reply>(connection: &Connection, command: Command) -> Result<R, String> {
    let id = command.id;
    // Reject size before transmitting anything. A later transport failure is
    // uncertain and must disconnect/query the receipt, never report not-sent.
    let Ok(body) = wire::encode(&command.params, body_limit(command.method)) else {
        return Ok(R::too_large(id));
    };
    let body = Zeroizing::new(body);
    let header = Header {
        id,
        method: command.method,
        send_id: command.send_id,
    };
    let (mut tx, mut rx) = tokio::time::timeout(IO_TIMEOUT, connection.open_bi())
        .await
        .map_err(|_| "Remote stream capacity timed out")?
        .map_err(|_| "Remote connection closed")?;
    tx.set_priority(header.method.priority())
        .map_err(|_| "Remote stream closed")?;
    tokio::time::timeout(IO_TIMEOUT, wire::write(&mut tx, &header, wire::MAX_PREFACE))
        .await
        .map_err(|_| "Remote request header timed out")?
        .map_err(|e| e.to_string())?;
    wire::write_progress(&mut tx, &body, transfer_timeout(header.method))
        .await
        .map_err(|e| e.to_string())?;
    tx.finish().map_err(|_| "Remote request closed")?;
    let response =
        wire::read_progress::<R>(&mut rx, header.method.reply_limit(), TRANSFER_TIMEOUT, true);
    let reply_budget = if header.method == Method::RemoteUpdateRefresh {
        REFRESH_REPLY_TIMEOUT
    } else {
        IO_TIMEOUT
    };
    let response = await_response(header.method, reply_budget, response).await?;
    let message = match response {
        Ok(message) if message.matches(id) => message,
        Err(error @ (wire::Error::Disconnected | wire::Error::TimedOut)) => {
            return Err(error.to_string());
        }
        _ => return Ok(R::invalid()),
    };
    // A framed read alone does not consume QUIC FIN. Dropping rx at that point
    // can send STOP_SENDING even for a valid response, so the server cannot
    // distinguish normal receipt from rejection before activating an install.
    // Only EOF belongs after the one bounded reply; reject extra data promptly.
    finish_reply(&mut rx, IO_TIMEOUT).await?;
    Ok(message)
}

pub async fn await_response<F>(
    method: Method,
    budget: Duration,
    response: F,
) -> Result<F::Output, String>
where
    F: std::future::Future,
{
    if method == Method::RemoteUpdateRefresh || method.urgent() {
        tokio::time::timeout(budget, response).await.map_err(|_| {
            if method == Method::RemoteUpdateRefresh {
                "Remote update check reply timed out"
            } else {
                "Remote control reply timed out"
            }
            .to_owned()
        })
    } else {
        Ok(response.await)
    }
}

pub async fn finish_reply(rx: &mut RecvStream, deadline: Duration) -> Result<(), String> {
    let mut trailing = [0u8; 1];
    let count = tokio::time::timeout(deadline, tokio::io::AsyncReadExt::read(rx, &mut trailing))
        .await
        .map_err(|_| "Remote reply did not finish")?
        .map_err(|_| "Remote reply disconnected")?;
    if count != 0 {
        return Err("Remote reply contained unexpected extra data".into());
    }
    Ok(())
}
