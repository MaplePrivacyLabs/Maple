//! A single outbound connection to an authenticated Work host.
//!
//! Dropping this object closes the QUIC connection. A lost connection is never
//! sufficient reason to replay a call. The owner must resolve any pending send
//! on a new link to the same account, host and grant.
use std::{
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr,
    endpoint::{Connection, RecvStream},
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::Value;
use tokio::{sync::mpsc, time::timeout};

use crate::{
    controller::Scope,
    streams,
    tasks::{
        Event, Request,
        files::{self, Metadata, Receipt, Stored},
    },
    uploads::{self, Outcome, Upload},
    wire::{self, Command},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Offline,
    Denied,
    Incompatible,
    Rejected,
    Invalid,
}

#[derive(Deserialize)]
enum Frame {
    Response {
        id: u64,
        result: Result<Value, String>,
    },
    Event(Box<Event>),
    Resync,
    Closed {},
}

impl streams::Reply for Frame {
    fn matches(&self, id: u64) -> bool {
        matches!(self, Self::Response { id: found, .. } if *found == id)
            || matches!(self, Self::Closed {})
    }
    fn invalid() -> Self {
        Self::Closed {}
    }
    fn too_large(id: u64) -> Self {
        Self::Response {
            id,
            result: Err(String::new()),
        }
    }
}

pub enum Change {
    Event(Box<Event>),
    Resync,
}

pub struct Feed(mpsc::Receiver<Change>);

impl Feed {
    pub async fn next(&mut self) -> Option<Change> {
        self.0.recv().await
    }
    pub fn pending(&mut self) -> Option<Change> {
        self.0.try_recv().ok()
    }
}

pub struct Client {
    connection: Connection,
    next: AtomicU64,
    reader: tokio::task::JoinHandle<()>,
    bulk: tokio::sync::Semaphore,
}

impl Drop for Client {
    fn drop(&mut self) {
        self.reader.abort();
        self.connection.close(0u32.into(), b"");
    }
}

impl Client {
    pub async fn connect(
        scope: Scope<'_>,
        endpoint: &Endpoint,
        destination: EndpointAddr,
    ) -> Result<(Self, Feed), Failure> {
        let (connection, rx) = scope
            .connect(endpoint, destination)
            .await
            .map_err(|error| {
                if wire::is_protocol_incompatibility_refusal(&error) {
                    Failure::Incompatible
                } else if error.starts_with("Remote access ended:") {
                    Failure::Denied
                } else {
                    Failure::Offline
                }
            })?;
        let (queue, feed) = mpsc::channel(8);
        let reader = tokio::spawn(read_events(rx, queue, connection.clone()));
        Ok((
            Self {
                connection,
                next: AtomicU64::new(1),
                bulk: tokio::sync::Semaphore::new(streams::MAX_BULK_REQUESTS),
                reader,
            },
            Feed(feed),
        ))
    }

    pub fn is_open(&self) -> bool {
        self.connection.close_reason().is_none() && !self.reader.is_finished()
    }

    fn allocate(&self) -> Result<u64, Failure> {
        if !self.is_open() {
            return Err(Failure::Offline);
        }
        self.next
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
            .map_err(|_| Failure::Invalid)
    }

    /// An upload can be interrupted without stalling a Stop or question
    /// response. Recover a missing acknowledgement only via this receipt.
    pub async fn upload(
        &self,
        upload: Upload<Metadata>,
        source: impl tokio::io::AsyncRead + Unpin,
        progress: impl FnMut(u64),
    ) -> Result<Stored, Failure> {
        let _slot = self.bulk.acquire().await.map_err(|_| Failure::Offline)?;
        let id = self.allocate()?;
        let state = files::status(&upload.user, &upload.session_id, &upload.operation_id);
        let size = upload.metadata.size;
        let mime = upload.metadata.mime_type.clone();
        let result = uploads::transfer::<_, Stored, Frame>(
            &self.connection,
            id,
            upload,
            size,
            source,
            progress,
        )
        .await;
        let stored = match result {
            Ok(Outcome::Complete(stored)) => stored,
            Ok(Outcome::Response(Frame::Response { id: ack, result })) if id == ack => {
                serde_json::from_value(result.map_err(|_| Failure::Rejected)?)
                    .map_err(|_| Failure::Invalid)?
            }
            Ok(_) => return Err(Failure::Invalid),
            Err(_) => match self.request(state).await? {
                Receipt::Complete(stored) => stored,
                _ => return Err(Failure::Rejected),
            },
        };
        if !self.is_open() {
            return Err(Failure::Offline);
        }
        if stored.size != size
            || stored.mime_type != mime
            || !files::valid_id(&stored.id)
            || !files::valid_leaf(&stored.name)
        {
            return Err(Failure::Invalid);
        }
        Ok(stored)
    }

    /// Each call gets an independent bidirectional stream. Summary reads and
    /// file transfers can overlap interactive requests without sharing an ID.
    pub async fn request<T: DeserializeOwned>(&self, input: Request<T>) -> Result<T, Failure> {
        let id = self.allocate()?;
        let command = Command {
            id,
            method: input.method,
            send_id: input.send_id,
            params: input.params,
        };
        // The execution computer checks its own feed. Match the desktop's
        // overall budget, including the stream's longer reply deadline.
        let budget = match command.method {
            wire::Method::RemoteUpdateRefresh => Duration::from_secs(45),
            _ => Duration::from_secs(30),
        };
        let reply = timeout(budget, streams::call::<Frame>(&self.connection, command)).await;
        match reply {
            Ok(Ok(Frame::Response {
                result: Ok(value), ..
            })) if self.is_open() => serde_json::from_value(value).map_err(|_| Failure::Invalid),
            Ok(Ok(Frame::Response { result: Err(_), .. })) => Err(Failure::Rejected),
            _ => Err(Failure::Offline),
        }
    }
}

async fn read_events(mut rx: RecvStream, queue: mpsc::Sender<Change>, connection: Connection) {
    loop {
        let next = tokio::select! {
            _ = connection.closed() => break,
            _ = queue.closed() => break,
            next = wire::read::<Frame>(&mut rx, wire::MAX_FRAME) => next,
        };
        let change = match next {
            Ok(Frame::Event(event)) => Change::Event(event),
            Ok(Frame::Resync) => Change::Resync,
            _ => break,
        };
        // A view that falls behind needs a snapshot, never an unbounded event queue.
        match queue.try_send(change) {
            Ok(()) => (),
            Err(mpsc::error::TrySendError::Closed(_)) => break,
            Err(mpsc::error::TrySendError::Full(_)) => {
                tokio::select! {
                    _ = connection.closed() => break,
                    result = queue.send(Change::Resync) => if result.is_err() {break},
                }
            }
        }
    }
    connection.close(0u32.into(), b"");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streams::Reply;

    #[test]
    fn response_ids_are_exact_and_events_are_separate() {
        let frame: Frame =
            serde_json::from_str(r#"{"Response":{"id":7,"result":{"Ok":null}}}"#).unwrap();
        assert!(frame.matches(7));
        assert!(!frame.matches(6));
        assert!(!Frame::Resync.matches(1));
        assert!(matches!(
            serde_json::from_str::<Frame>(r#"{"Closed":{"reason":"revoked"}}"#),
            Ok(Frame::Closed {})
        ));
    }
}
