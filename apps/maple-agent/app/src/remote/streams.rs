//! One bounded request/reply per QUIC stream. The initial authenticated stream
//! carries ordered events only. No transfer owns the connection's dispatch loop.
use super::wire::{self, Command, Method};
use crate::host::protocol::Message;
use iroh::endpoint::{Connection, QuicTransportConfig, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};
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
const MAX_BIDI_STREAMS: u32 = MAX_REQUEST_TASKS as u32 + 1;
const STREAM_RECEIVE_WINDOW: u32 = 512 * 1024;
const CONNECTION_RECEIVE_WINDOW: u32 = 32 * 1024 * 1024;
const _: () = assert!(CONNECTION_RECEIVE_WINDOW > MAX_BIDI_STREAMS * STREAM_RECEIVE_WINDOW);
pub const IO_TIMEOUT: Duration = Duration::from_secs(10);
// The execution broker may wait 40 seconds for its desktop check. Leave response
// margin inside the manager's overall refresh deadline of 45 seconds.
const REFRESH_REPLY_TIMEOUT: Duration = Duration::from_secs(42);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(5);
const FOLDERS_UNCONFIRMED: &str =
    "Could not confirm folder browsing support. Try again, or update Maple on the remote computer.";
const FOLDERS_UNSUPPORTED: &str = "Update Maple on the remote computer to browse or create folders. Existing projects and chats remain available.";
const SCRATCH_UNSUPPORTED: &str = "Update Maple on the remote computer to create a new project.";
const RECENT_UNSUPPORTED: &str = "Update Maple on the remote computer to show recent projects.";
pub(crate) const RECENT_PROJECTS_UNSUPPORTED_CODE: &str = "remote-recent-projects-unsupported";
const PERMISSIONS_UNCONFIRMED: &str = "Could not confirm that the remote computer can change permissions. Try again, or update Maple there.";
const PERMISSIONS_UNSUPPORTED: &str =
    "Update Maple on the remote computer to change permissions from here.";
const TOOLS_UNCONFIRMED: &str = "Could not confirm that the remote computer can switch tools. Try again, or update Maple there.";
const TOOLS_UNSUPPORTED: &str =
    "Update Maple on the remote computer to choose its tools from here.";
const TASK_FILES_UNCONFIRMED: &str =
    "Could not confirm that the remote computer can send files. Try again, or update Maple there.";
const TASK_FILES_UNSUPPORTED: &str =
    "Update Maple on the remote computer to download files from it.";
const REWIND_UNCONFIRMED: &str =
    "Could not confirm that the remote computer can rewind tasks. Try again.";
const REWIND_UNSUPPORTED: &str = "Update Maple on the remote computer to rewind tasks.";
const TASK_SETTINGS_UNCONFIRMED: &str = "Could not confirm that the remote computer supports guarded task settings. Try again, or update Maple there.";
const TASK_SETTINGS_UNSUPPORTED: &str =
    "Update Maple on the remote computer to change task settings or send messages there.";
// Attachments may take longer than control traffic on a slow link, but cannot
// retain an admitted stream indefinitely.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_CONTROL: usize = 64 * 1024;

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

/// Bound work before classification too: withheld headers occupy tasks until
/// their queue/read deadline. Closing the connection stops admission, while
/// already admitted effects drain exactly once.
pub(super) async fn serve_requests<F, Fut>(connection: Connection, mut serve: F)
where
    F: FnMut(SendStream, RecvStream) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let mut calls = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = calls.join_next(), if !calls.is_empty() => {},
            incoming = connection.accept_bi(), if calls.len() < MAX_REQUEST_TASKS => {
                let Ok((tx, rx)) = incoming else { break; };
                calls.spawn(serve(tx, rx));
            }
        }
    }
    while calls.join_next().await.is_some() {}
}

pub struct Capacity {
    ordinary: Arc<Semaphore>,
    urgent: Arc<Semaphore>,
    ranges: Arc<Semaphore>,
    bulk: Arc<Semaphore>,
    headers: Arc<Semaphore>,
}

impl Capacity {
    pub fn new() -> Self {
        Self {
            ordinary: Arc::new(Semaphore::new(MAX_ORDINARY_REQUESTS)),
            urgent: Arc::new(Semaphore::new(MAX_URGENT_REQUESTS)),
            ranges: Arc::new(Semaphore::new(MAX_RANGE_REQUESTS)),
            bulk: Arc::new(Semaphore::new(MAX_BULK_REQUESTS)),
            headers: Arc::new(Semaphore::new(MAX_PENDING_HEADERS)),
        }
    }
    pub async fn read_header(&self, rx: &mut RecvStream) -> Result<Header, String> {
        self.read_header_with_timeout(rx, IO_TIMEOUT).await
    }
    async fn read_header_with_timeout(
        &self,
        rx: &mut RecvStream,
        deadline: Duration,
    ) -> Result<Header, String> {
        tokio::time::timeout(deadline, async {
            let _slot = self
                .headers
                .acquire()
                .await
                .map_err(|_| "Remote header admission closed")?;
            wire::read(rx, wire::MAX_PREFACE)
                .await
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|_| "Remote request header timed out".to_string())?
    }
    pub fn acquire(&self, method: Method) -> Result<OwnedSemaphorePermit, String> {
        let pool = if method == Method::UploadAttachment {
            &self.bulk
        } else if matches!(
            method,
            Method::ReadAttachment | Method::ReadRow | Method::ReadTaskFile
        ) {
            &self.ranges
        } else if method.urgent() {
            &self.urgent
        } else {
            &self.ordinary
        };
        pool.clone()
            .try_acquire_owned()
            .map_err(|_| "Remote computer is busy; try again".into())
    }
}

/// One authenticated bridge connection. Only immutable feature support is
/// cached here, never an account/grant, update offer or installation status.
/// Reconnecting constructs a new client and discovers support again.
pub struct Client {
    connection: Connection,
    project_folders: OnceCell<bool>,
    permission_modes: OnceCell<bool>,
    tool_switches: OnceCell<bool>,
    task_files: OnceCell<bool>,
    task_settings: OnceCell<bool>,
    task_rewind: OnceCell<bool>,
    scratch_project: OnceCell<bool>,
    recent_projects: OnceCell<bool>,
    discovery_timeout: Duration,
}

/// A method an older host cannot decode, and the capability that says it
/// can. Each refusal is a code the viewer words in its language, with the
/// English fallback.
struct CodedGate<'a> {
    support: &'a OnceCell<bool>,
    check: fn(&super::update::PeerInfo) -> bool,
    /// Support could not be read.
    unconfirmed: (&'static str, &'static str),
    /// The host does not advertise the capability.
    unsupported: (&'static str, &'static str),
}

impl Client {
    pub fn new(connection: Connection) -> Self {
        Self {
            connection,
            project_folders: OnceCell::new(),
            permission_modes: OnceCell::new(),
            tool_switches: OnceCell::new(),
            task_files: OnceCell::new(),
            task_settings: OnceCell::new(),
            task_rewind: OnceCell::new(),
            scratch_project: OnceCell::new(),
            recent_projects: OnceCell::new(),
            discovery_timeout: DISCOVERY_TIMEOUT,
        }
    }

    /// The gate of a method released hosts cannot decode, if it has one.
    fn coded_gate(&self, method: Method) -> Option<CodedGate<'_>> {
        Some(match method {
            Method::SetSessionPermissionMode => CodedGate {
                support: &self.permission_modes,
                check: super::update::PeerInfo::supports_permission_modes,
                unconfirmed: ("remote-permissions-unconfirmed", PERMISSIONS_UNCONFIRMED),
                unsupported: ("remote-permissions-unsupported", PERMISSIONS_UNSUPPORTED),
            },
            Method::ListTools | Method::SetToolEnabled => CodedGate {
                support: &self.tool_switches,
                check: super::update::PeerInfo::supports_tool_switches,
                unconfirmed: ("remote-tools-unconfirmed", TOOLS_UNCONFIRMED),
                unsupported: ("remote-tools-unsupported", TOOLS_UNSUPPORTED),
            },
            Method::ReadTaskFile => CodedGate {
                support: &self.task_files,
                check: super::update::PeerInfo::supports_task_files,
                unconfirmed: ("remote-task-files-unconfirmed", TASK_FILES_UNCONFIRMED),
                unsupported: ("remote-task-files-unsupported", TASK_FILES_UNSUPPORTED),
            },
            Method::RewindSession => CodedGate {
                support: &self.task_rewind,
                check: super::update::PeerInfo::supports_task_rewind,
                unconfirmed: ("remote-rewind-unconfirmed", REWIND_UNCONFIRMED),
                unsupported: ("remote-rewind-unsupported", REWIND_UNSUPPORTED),
            },
            Method::UpdateTaskSettings
            | Method::ResolveTaskSettingsChange
            | Method::ResolveSend
            | Method::SendMessage => CodedGate {
                support: &self.task_settings,
                check: super::update::PeerInfo::supports_task_settings,
                unconfirmed: (
                    "remote-task-settings-unconfirmed",
                    TASK_SETTINGS_UNCONFIRMED,
                ),
                unsupported: (
                    "remote-task-settings-unsupported",
                    TASK_SETTINGS_UNSUPPORTED,
                ),
            },
            _ => return None,
        })
    }

    /// Whether the host advertises an optional feature, or `None` when that
    /// could not be read. Bound waiting for another caller's discovery as
    /// well as this caller's probe. Failed probes leave the cell
    /// uninitialized, so a temporary failure cannot disable the feature.
    async fn supports(
        &self,
        cell: &OnceCell<bool>,
        check: fn(&super::update::PeerInfo) -> bool,
    ) -> Option<bool> {
        tokio::time::timeout(
            self.discovery_timeout,
            cell.get_or_try_init(|| async {
                peer_info(&self.connection)
                    .await
                    .map(|info| check(&info))
                    .ok_or(())
            }),
        )
        .await
        .ok()?
        .ok()
        .copied()
    }

    pub(super) async fn upload(
        &self,
        id: u64,
        user: String,
        request: crate::backend::ImportAttachmentRequest,
        prepared: crate::backend::attachments::PreparedImport,
    ) -> Result<Message, String> {
        super::uploads::call(&self.connection, id, user, request, prepared).await
    }

    pub async fn call(
        &self,
        command: Command,
        authorize: impl std::future::Future<Output = Result<(), String>>,
    ) -> Result<Message, String> {
        if matches!(
            command.method,
            Method::BrowseProjectFolders
                | Method::CreateProjectFolder
                | Method::CreateScratchProject
                | Method::RecentProjectRoots
        ) {
            let (cell, check, unsupported): (_, fn(&super::update::PeerInfo) -> bool, _) =
                match command.method {
                    Method::CreateScratchProject => (
                        &self.scratch_project,
                        super::update::PeerInfo::supports_scratch_project,
                        SCRATCH_UNSUPPORTED,
                    ),
                    Method::RecentProjectRoots => (
                        &self.recent_projects,
                        super::update::PeerInfo::supports_recent_projects,
                        RECENT_UNSUPPORTED,
                    ),
                    _ => (
                        &self.project_folders,
                        super::update::PeerInfo::supports_project_folders,
                        FOLDERS_UNSUPPORTED,
                    ),
                };
            match self.supports(cell, check).await {
                None => return Err(FOLDERS_UNCONFIRMED.into()),
                Some(false) if command.method == Method::RecentProjectRoots => {
                    return Ok(Message::Response {
                        id: command.id,
                        result: Err(unsupported.into()),
                        failure: Some(crate::backend::HostFailure::new(
                            RECENT_PROJECTS_UNSUPPORTED_CODE,
                            unsupported,
                        )),
                    });
                }
                Some(false) => return Err(unsupported.into()),
                Some(true) => {}
            }
            // Discovery may have waited on the network. Cached support is
            // never authority: recheck account and grant before dispatch.
            authorize.await?;
        } else if let Some(gate) = self.coded_gate(command.method) {
            // An older host would drop the stream of a method it does not
            // know. Coded refusals let the viewer word them in its language.
            let refusal = |(code, message): (&str, &str)| Message::Response {
                id: command.id,
                result: Err(message.into()),
                failure: Some(crate::backend::HostFailure::new(code, message)),
            };
            match self.supports(gate.support, gate.check).await {
                None => return Ok(refusal(gate.unconfirmed)),
                Some(false) => return Ok(refusal(gate.unsupported)),
                Some(true) => {}
            }
            authorize.await?;
        }
        call(&self.connection, command).await
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Header {
    pub id: u64,
    pub method: Method,
    pub send_id: Option<String>,
}

impl Header {
    #[cfg(test)]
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

fn body_limit(method: Method) -> usize {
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

/// Optional management discovery never inherits ordinary RPC's unbounded wait
/// for the first response byte. A legacy peer may reject only this stream.
pub(crate) async fn peer_info(connection: &Connection) -> Option<super::update::PeerInfo> {
    peer_info_with_timeout(connection, Duration::from_secs(5)).await
}

async fn peer_info_with_timeout(
    connection: &Connection,
    timeout: Duration,
) -> Option<super::update::PeerInfo> {
    let response = tokio::time::timeout(
        timeout,
        call(
            connection,
            Command {
                id: 1,
                method: Method::PeerInfo,
                send_id: None,
                params: serde_json::json!({}),
            },
        ),
    )
    .await
    .ok()?
    .ok()?;
    let Message::Response {
        result: Ok(value), ..
    } = response
    else {
        return None;
    };
    let info: super::update::PeerInfo = serde_json::from_value(value).ok()?;
    info.validate().ok()?;
    Some(info)
}

fn transfer_timeout(method: Method) -> Duration {
    if method.urgent() {
        IO_TIMEOUT
    } else {
        TRANSFER_TIMEOUT
    }
}

// Ranged payloads are already base64 in the transport-neutral store response.
pub fn encode_result(
    _method: Method,
    result: Result<serde_json::Value, String>,
) -> Result<serde_json::Value, String> {
    result
}
pub fn decode_result(_method: Method, message: Message) -> Message {
    message
}

pub async fn reply(tx: &mut SendStream, message: &Message) -> Result<(), String> {
    reply_with_limit(tx, message, wire::MAX_FRAME).await
}

pub async fn reply_with_limit(
    tx: &mut SendStream,
    message: &Message,
    limit: usize,
) -> Result<(), String> {
    let bytes = Zeroizing::new(match wire::encode(message, limit) {
        Ok(bytes) => bytes,
        Err(error) => match message {
            Message::Response { id, .. } => wire::encode(
                &Message::Response {
                    failure: None,
                    id: *id,
                    result: Err("Remote reply is too large to transfer".into()),
                },
                wire::MAX_FRAME,
            )
            .map_err(|e| e.to_string())?,
            _ => return Err(error.to_string()),
        },
    });
    wire::write_progress(tx, &bytes, TRANSFER_TIMEOUT)
        .await
        .map_err(|e| e.to_string())?;
    tx.finish().map_err(|_| "Remote reply closed")?;
    let stopped = tokio::time::timeout(TRANSFER_TIMEOUT, tx.stopped())
        .await
        .map_err(|_| "Remote reply transfer timed out")?
        .map_err(|_| "Remote reply disconnected")?;
    if stopped.is_some() {
        return Err("Remote consumer rejected the reply".into());
    }
    Ok(())
}

pub async fn call(connection: &Connection, command: Command) -> Result<Message, String> {
    let id = command.id;
    // Reject size before transmitting anything. A later transport failure is
    // uncertain and must disconnect/query the receipt, never report not-sent.
    let Ok(body) = wire::encode(&command.params, body_limit(command.method)) else {
        return Ok(Message::Response {
            failure: None,
            id,
            result: Err("Remote request is too large. Try a smaller message.".into()),
        });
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
    let response = wire::read_progress::<Message>(
        &mut rx,
        header.method.reply_limit(),
        TRANSFER_TIMEOUT,
        true,
    );
    let reply_budget = if header.method == Method::RemoteUpdateRefresh {
        REFRESH_REPLY_TIMEOUT
    } else {
        IO_TIMEOUT
    };
    let response = await_response(header.method, reply_budget, response).await?;
    let message = match response {
        Ok(message @ Message::Response { id: received, .. }) if received == id => message,
        Ok(message @ Message::Closed { .. }) => message,
        Err(error @ (wire::Error::Disconnected | wire::Error::TimedOut)) => {
            return Err(error.to_string());
        }
        _ => {
            return Ok(Message::Closed {
                reason: "Invalid remote reply; reconnect with compatible Maple versions".into(),
            });
        }
    };
    // A framed read alone does not consume QUIC FIN. Dropping rx at that point
    // can send STOP_SENDING even for a valid response, so the server cannot
    // distinguish normal receipt from rejection before activating an install.
    // Only EOF belongs after the one bounded reply; reject extra data promptly.
    finish_reply(&mut rx, IO_TIMEOUT).await?;
    Ok(message)
}

async fn await_response<F>(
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

pub(super) async fn finish_reply(rx: &mut RecvStream, deadline: Duration) -> Result<(), String> {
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

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
mod folder_tests;

#[cfg(test)]
mod permission_tests;
#[cfg(test)]
mod rewind_tests;

#[cfg(test)]
mod task_file_tests;
#[cfg(test)]
mod tool_switch_tests;
