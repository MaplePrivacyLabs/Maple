//! One bounded request/reply per QUIC stream. The initial authenticated stream
//! carries ordered events only. No transfer owns the connection's dispatch loop.
use super::wire::{self, Command, Method};
use crate::host::protocol::Message;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use maple_work_remote::streams as rpc;
pub(crate) use rpc::{
    Header, IO_TIMEOUT, MAX_BULK_REQUESTS, MAX_ORDINARY_REQUESTS, MAX_PENDING_HEADERS,
    MAX_RANGE_REQUESTS, MAX_REQUEST_TASKS, MAX_URGENT_REQUESTS, TRANSFER_TIMEOUT,
};
#[cfg(test)]
pub(crate) use rpc::{
    MAX_BIDI_STREAMS, MAX_CONTROL, MAX_REQUESTS, REFRESH_REPLY_TIMEOUT, await_response, body_limit,
    finish_reply, transport_config,
};

use std::{sync::Arc, time::Duration};
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};
use zeroize::Zeroizing;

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
const TASK_SETTINGS_UNCONFIRMED: &str = "Could not confirm that the remote computer supports guarded task settings. Try again, or update Maple there.";
const TASK_SETTINGS_UNSUPPORTED: &str =
    "Update Maple on the remote computer to change task settings or send messages there.";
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

impl rpc::Reply for Message {
    fn too_large(id: u64) -> Self {
        Self::Response {
            failure: None,
            id,
            result: Err("Remote request is too large. Try a smaller message.".into()),
        }
    }
    fn invalid() -> Self {
        Self::Closed {
            reason: "Invalid remote reply; reconnect with compatible Maple versions".into(),
        }
    }
    fn matches(&self, id: u64) -> bool {
        matches!(self, Self::Response { id: received, .. } if *received == id)
            || matches!(self, Self::Closed { .. })
    }
}

pub async fn call(connection: &Connection, command: Command) -> Result<Message, String> {
    rpc::call(connection, command).await
}

#[cfg(test)]
pub(super) mod tests;

#[cfg(test)]
mod folder_tests;

#[cfg(test)]
mod permission_tests;

#[cfg(test)]
mod task_file_tests;
#[cfg(test)]
mod tool_switch_tests;
