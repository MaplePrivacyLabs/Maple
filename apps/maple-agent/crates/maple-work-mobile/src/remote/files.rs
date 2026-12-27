//! Foreground transfers share the authenticated link, with their own stream
//! and cancellation. File bytes never travel in a state publication or prompt.
use super::{Issue, Problem};
use crate::tasks::files::{self, Metadata, Reader, Stored};
use maple_work_remote::{client::Client, uploads::Upload};
use sha2::{Digest, Sha256};
use std::{
    fs::{File, OpenOptions},
    io::{Read, Seek},
    sync::{Arc, Mutex},
};
use tokio::sync::{Notify, mpsc, watch};
use uuid::Uuid;

#[derive(uniffi::Object)]
pub struct PickedFile(Mutex<Option<(Metadata, File)>>);

/// Called off the main thread on a private, native picker copy. Keep the
/// very same descriptor for transfer. The caller can unlink its copy now.
#[uniffi::export]
pub fn prepare_attachment(path: String, name: String, mime: String) -> Option<Arc<PickedFile>> {
    if !files::valid_leaf(&name) || mime.len() > 128 || !mime.contains('/') {
        return None;
    }
    let mut open = OpenOptions::new();
    open.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let mut source = open.open(path).ok()?;
    let stat = source.metadata().ok()?;
    let size = stat.len();
    let limit = if mime.starts_with("image/") {
        files::MAX_IMAGE_UPLOAD
    } else {
        files::MAX_ATTACHMENT
    };
    if !stat.is_file() || size > limit {
        return None;
    }
    let mut hash = Sha256::new();
    let count = std::io::copy(&mut (&mut source).take(size + 1), &mut hash).ok()?;
    if count != size {
        return None;
    }
    source.rewind().ok()?;
    let meta = Metadata {
        name,
        mime_type: mime,
        size,
        sha256: format!("{:x}", hash.finalize()),
    };
    Some(Arc::new(PickedFile(Mutex::new(Some((meta, source))))))
}

#[derive(Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum UploadPhase {
    Uploading,
    Ready,
    Failed,
}

#[derive(Clone, uniffi::Record)]
pub struct DraftFile {
    pub operation: String,
    pub name: String,
    pub total: u64,
    pub sent: u64,
    pub phase: UploadPhase,
}

enum Progress {
    Sent(u64),
    Ready(Stored),
    Failed,
}

pub struct Transfer {
    operation: String,
    name: String,
    size: u64,
    progress: watch::Receiver<Progress>,
    worker: tokio::task::JoinHandle<()>,
}

impl Drop for Transfer {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Transfer {
    pub fn view(&self) -> DraftFile {
        let progress = self.progress.borrow();
        let (name, sent, phase) = match &*progress {
            Progress::Sent(sent) if !self.worker.is_finished() => {
                (self.name.clone(), *sent, UploadPhase::Uploading)
            }
            Progress::Ready(file) => (file.name.clone(), self.size, UploadPhase::Ready),
            _ => (self.name.clone(), 0, UploadPhase::Failed),
        };
        DraftFile {
            operation: self.operation.clone(),
            name,
            total: self.size,
            sent,
            phase,
        }
    }

    pub fn id(&self) -> Option<String> {
        match &*self.progress.borrow() {
            Progress::Ready(file) => Some(file.id.clone()),
            _ => None,
        }
    }

    pub fn operation(&self) -> &str {
        &self.operation
    }

    pub fn interrupt(&self) {
        self.worker.abort();
    }
}

pub(super) fn start_uploads(
    client: Arc<Client>,
    user: &str,
    task: &str,
    picked: Vec<Arc<PickedFile>>,
    notify: Arc<Notify>,
) -> Result<Vec<Transfer>, Issue> {
    // Consume the entire selection before sending a byte. A picked handle
    // is single-use and carries no authority to choose the destination.
    let opened = picked
        .iter()
        .map(|file| file.0.lock().ok()?.take())
        .collect::<Option<Vec<_>>>()
        .ok_or(Problem::Changed)?;
    Ok(opened
        .into_iter()
        .map(|(metadata, source)| {
            let operation = Uuid::new_v4().to_string();
            let size = metadata.size;
            let name = metadata.name.clone();
            let upload = Upload {
                user: user.into(),
                session_id: task.into(),
                operation_id: operation.clone(),
                metadata,
            };
            let (tx, progress) = watch::channel(Progress::Sent(0));
            let client = client.clone();
            let notify = notify.clone();
            let worker = tokio::spawn(async move {
                let mut last = std::time::Instant::now();
                let result = client
                    .upload(upload, tokio::fs::File::from_std(source), |sent| {
                        if last.elapsed().as_millis() >= 100 {
                            tx.send_replace(Progress::Sent(sent));
                            notify.notify_one();
                            last = std::time::Instant::now();
                        }
                    })
                    .await;
                tx.send_replace(match result {
                    Ok(file) => Progress::Ready(file),
                    Err(_) => Progress::Failed,
                });
                notify.notify_one();
            });
            Transfer {
                operation,
                name,
                size,
                progress,
                worker,
            }
        })
        .collect())
}

#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct FileReference {
    pub key: String,
    pub name: String,
    pub size: Option<u64>,
    pub mime: Option<String>,
}

impl FileReference {
    pub(super) fn reader(self, peer: Option<&crate::tasks::PeerInfo>) -> Result<Reader, Issue> {
        match (self.mime, self.size) {
            (Some(mime), Some(size)) => {
                Reader::attachment(self.key, self.name, mime, size).ok_or(Problem::Changed.into())
            }
            (None, None) => peer
                .and_then(|p| Reader::project(p, self.key))
                .ok_or(Problem::FilesUnsupported.into()),
            _ => Err(Problem::Changed.into()),
        }
    }
}

#[derive(uniffi::Record)]
pub struct FilePart {
    pub name: String,
    pub total: u64,
    pub bytes: Vec<u8>,
    pub done: bool,
}

#[derive(uniffi::Object)]
pub struct FileStream(tokio::sync::Mutex<mpsc::Receiver<FilePart>>);

#[uniffi::export]
impl FileStream {
    /// End of stream without a verified final part is a failed preview.
    pub async fn next_part(&self) -> Option<FilePart> {
        self.0.lock().await.recv().await
    }
}

/// The actor owns the worker, the renderer only gets the bounded consumer.
/// Closing the sheet, leaving the task or suspending cancels the worker even
/// when a native reference still exists.
pub struct Download {
    pub stream: Arc<FileStream>,
    worker: tokio::task::JoinHandle<()>,
}

impl Drop for Download {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

impl Download {
    /// Use the same backpressure, cancellation and native export UI for a
    /// copy in encrypted phone storage. No remote client is involved.
    pub(crate) fn local(document: Arc<crate::documents::Document>) -> Self {
        let (sender, receiver) = mpsc::channel(1);
        let worker = tokio::spawn(async move {
            let chunks = document.data.chunks(64 * 1024);
            let count = chunks.len();
            for (idx, chunk) in chunks.enumerate() {
                let Ok(slot) = sender.reserve().await else {
                    break;
                };
                slot.send(FilePart {
                    name: document.info.name.clone(),
                    total: document.info.size,
                    bytes: chunk.to_vec(),
                    done: idx + 1 == count,
                });
            }
        });
        Self {
            stream: Arc::new(FileStream(tokio::sync::Mutex::new(receiver))),
            worker,
        }
    }

    pub(super) fn start(
        client: Arc<Client>,
        user: String,
        task: String,
        mut reader: Reader,
    ) -> Self {
        let (sender, receiver) = mpsc::channel(1);
        let worker = tokio::spawn(async move {
            while let Ok(slot) = sender.reserve().await {
                let Ok(part) = reader.next(&client, &user, &task).await else {
                    break;
                };
                slot.send(FilePart {
                    name: part.name,
                    total: part.total,
                    bytes: part.bytes,
                    done: part.done,
                });
                if part.done {
                    break;
                }
            }
        });
        Self {
            stream: Arc::new(FileStream(tokio::sync::Mutex::new(receiver))),
            worker,
        }
    }
}

#[cfg(test)]
pub(crate) fn fixture(ready: bool) -> Transfer {
    let progress = if ready {
        Progress::Ready(Stored {
            id: "a".repeat(32),
            name: "report.pdf".into(),
            mime_type: "application/pdf".into(),
            size: 128,
        })
    } else {
        Progress::Sent(64)
    };
    Transfer {
        operation: Uuid::new_v4().to_string(),
        name: "report.pdf".into(),
        size: 128,
        progress: watch::channel(progress).1,
        worker: tokio::spawn(std::future::pending()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_prepared_descriptor_is_used_for_a_picker_selection() {
        let path = std::env::temp_dir().join(Uuid::new_v4().to_string());
        std::fs::write(&path, b"first").unwrap();
        let handle = prepare_attachment(
            path.to_str().unwrap().into(),
            "photo.txt".into(),
            "text/plain".into(),
        )
        .unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"second").unwrap();
        let (meta, mut source) = handle.0.lock().unwrap().take().unwrap();
        std::fs::remove_file(path).unwrap();
        assert_eq!(meta.size, 5);
        let mut data = Vec::new();
        source.read_to_end(&mut data).unwrap();
        assert_eq!(data, b"first");
        assert_eq!(meta.sha256, format!("{:x}", Sha256::digest(&data)));
    }
}
