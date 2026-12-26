//! Shared wire 7 attachment stream. Only metadata travels as JSON, and
//! bulk bytes have lower priority than interactive requests on the same link.
use crate::{streams, wire};
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt};

pub const CHUNK: usize = 64 * 1024;
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
// The idle bound permits useful slow links; the total bound prevents a peer
// retaining a bulk slot forever by supplying one byte before each idle timeout.
pub const TOTAL_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Upload<M> {
    pub user: String,
    pub session_id: String,
    pub operation_id: String,
    pub metadata: M,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "state", content = "attachment", rename_all = "camelCase")]
pub enum Admission<A> {
    Ready,
    Complete(A),
}

/// An operation already present on the host takes the short path. For a
/// fresh transfer the caller checks the exact response ID and result using
/// its own envelope (desktop IPC or the lightweight controller).
pub enum Outcome<A, R> {
    Complete(A),
    Response(R),
}

pub async fn transfer<M: Serialize, A: DeserializeOwned, R: DeserializeOwned>(
    connection: &Connection,
    id: u64,
    upload: Upload<M>,
    size: u64,
    mut source: impl AsyncRead + Unpin,
    progress: impl FnMut(u64),
) -> Result<Outcome<A, R>, String> {
    let mut progress = progress;
    // Query the stable upload operation after a lost acknowledgement; never
    // treat a transport error as permission to replay a prompt.
    tokio::time::timeout(TOTAL_TIMEOUT, async {
        let (mut tx, mut rx) = tokio::time::timeout(streams::IO_TIMEOUT, connection.open_bi())
            .await
            .map_err(|_| "Attachment stream capacity timed out")?
            .map_err(|_| "Remote connection closed")?;
        tx.set_priority(-5)
            .map_err(|_| "Attachment stream closed")?;
        let header = streams::Header {
            id,
            method: wire::Method::UploadAttachment,
            send_id: None,
        };
        tokio::time::timeout(streams::IO_TIMEOUT, async {
            wire::write(&mut tx, &header, wire::MAX_PREFACE).await?;
            wire::write(&mut tx, &upload, wire::MAX_PREFACE).await
        })
        .await
        .map_err(|_| "Attachment metadata timed out")?
        .map_err(|e| e.to_string())?;
        let admission = wire::read_progress::<Result<Admission<A>, String>>(
            &mut rx,
            wire::MAX_MANAGEMENT_REPLY,
            IDLE_TIMEOUT,
            false,
        )
        .await
        .map_err(|e| e.to_string())??;
        match admission {
            Admission::Complete(attachment) => {
                tx.finish().map_err(|_| "Attachment stream closed")?;
                streams::finish_reply(&mut rx, streams::IO_TIMEOUT).await?;
                return Ok(Outcome::Complete(attachment));
            }
            Admission::Ready => {}
        }
        let mut buffer = vec![0u8; CHUNK];
        let mut remaining = size;
        while remaining > 0 {
            let count = usize::try_from(remaining.min(CHUNK as u64)).unwrap();
            let count = source
                .read(&mut buffer[..count])
                .await
                .map_err(|_| "Could not read staged attachment")?;
            if count == 0 {
                return Err("Staged attachment changed during upload".to_string());
            }
            tokio::time::timeout(IDLE_TIMEOUT, tx.write_all(&buffer[..count]))
                .await
                .map_err(|_| "Attachment upload stalled")?
                .map_err(|_| "Attachment upload disconnected")?;
            remaining -= count as u64;
            progress(size - remaining);
        }
        // A growing staged file is not silently accepted either.
        if source
            .read(&mut buffer[..1])
            .await
            .map_err(|_| "Could not read staged attachment")?
            != 0
        {
            return Err("Staged attachment changed during upload".into());
        }
        tx.finish().map_err(|_| "Attachment upload closed")?;
        let response: R =
            wire::read_progress(&mut rx, wire::MAX_MANAGEMENT_REPLY, IDLE_TIMEOUT, false)
                .await
                .map_err(|e| e.to_string())?;
        streams::finish_reply(&mut rx, streams::IO_TIMEOUT).await?;
        Ok(Outcome::Response(response))
    })
    .await
    .map_err(|_| "Attachment upload timed out")?
}
