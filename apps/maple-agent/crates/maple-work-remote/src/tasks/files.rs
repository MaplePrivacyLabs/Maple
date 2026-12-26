//! Immutable attachment identifiers and versioned project-file reads.
//! These helpers never open a path on the viewing device.
use super::{Method, Request, request};
use crate::client::{Client, Failure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};

pub const MAX_FILES: usize = 10;
pub const MAX_ATTACHMENT: u64 = 30 * 1024 * 1024;
pub const MAX_IMAGE_UPLOAD: u64 = 10 * 1024 * 1024;
const MAX_TASK_FILE: u64 = 100 * 1024 * 1024;
const RANGE: u64 = 1024 * 1024;

pub fn valid_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

/// The name is passed to the native save/share sheet. Always insist on a
/// single visible leaf, even for a paired host.
pub fn valid_leaf(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= 255
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\', ':'])
        && !name
            .chars()
            .any(|c| c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    pub name: String,
    pub mime_type: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stored {
    pub id: String,
    pub name: String,
    pub mime_type: String,
    pub size: u64,
}

#[derive(Deserialize)]
#[serde(tag = "state", content = "attachment", rename_all = "camelCase")]
pub enum Receipt {
    Missing,
    Uploading,
    Complete(Stored),
    Cancelled,
}

pub fn status(account: &str, task: &str, operation: &str) -> Request<Receipt> {
    request(
        Method::AttachmentUploadStatus,
        json!([account, {"sessionId":task,"operationId":operation}]),
    )
}

pub fn cancel(account: &str, task: &str, operation: &str) -> Request<()> {
    request(
        Method::CancelAttachmentUpload,
        json!([account, {"sessionId":task,"operationId":operation}]),
    )
}

#[derive(Deserialize)]
struct Range {
    name: Option<String>,
    mime: Option<String>,
    size: u64,
    version: Option<String>,
    sha256: Option<String>,
    data: String,
}

pub struct Part {
    pub name: String,
    pub total: u64,
    pub bytes: Vec<u8>,
    pub done: bool,
}

enum Source {
    Attachment {
        id: String,
        mime: String,
    },
    Project {
        link: String,
        version: Option<String>,
        digest: Option<String>,
        hash: Sha256,
    },
}

pub struct Reader {
    source: Source,
    offset: u64,
    target: Option<(String, u64)>,
    done: bool,
}

impl Reader {
    pub fn attachment(id: String, name: String, mime: String, size: u64) -> Option<Self> {
        (valid_id(&id) && valid_leaf(&name) && size <= MAX_ATTACHMENT && mime != "image/unknown")
            .then_some(Self {
                source: Source::Attachment { id, mime },
                offset: 0,
                target: Some((name, size)),
                done: false,
            })
    }

    pub fn project(peer: &super::PeerInfo, link: String) -> Option<Self> {
        (peer.supports("task_files_v1") && !link.is_empty() && link.len() <= 4096).then(|| Self {
            source: Source::Project {
                link,
                version: None,
                digest: None,
                hash: Sha256::new(),
            },
            offset: 0,
            target: None,
            done: false,
        })
    }

    fn request(&self, account: &str, task: &str) -> Request<Range> {
        let offset = self.offset;
        match &self.source {
            Source::Attachment { id, .. } => request(
                Method::ReadAttachment,
                json!([account, {
                    "task":task, "attachment":id, "offset":offset, "len":RANGE
                }]),
            ),
            Source::Project { link, version, .. } => request(
                Method::ReadTaskFile,
                json!([account, {
                    "task":task, "link":link, "offset":offset, "len":RANGE,"version":version
                }]),
            ),
        }
    }

    pub async fn next(
        &mut self,
        client: &Client,
        account: &str,
        task: &str,
    ) -> Result<Part, Failure> {
        if self.done {
            return Err(Failure::Invalid);
        }
        let reply = client.request(self.request(account, task)).await?;
        self.accept(reply).ok_or(Failure::Invalid)
    }

    fn accept(&mut self, part: Range) -> Option<Part> {
        if self.done || part.size > MAX_TASK_FILE || part.data.len() as u64 > RANGE.div_ceil(3) * 4
        {
            return None;
        }
        // A failed check is terminal. A consumer never gets a complete file
        // assembled from a short range, a new version or a different length.
        self.done = true;
        let bytes = STANDARD.decode(part.data).ok()?;
        if bytes.len() as u64 != RANGE.min(part.size.checked_sub(self.offset)?) {
            return None;
        }
        self.offset += bytes.len() as u64;
        let done = self.offset == part.size;
        match &mut self.source {
            Source::Attachment { mime, .. } => {
                if part.mime.as_ref()? != mime {
                    return None;
                }
            }
            Source::Project {
                version,
                digest,
                hash,
                ..
            } => {
                let name = part.name?;
                let stamp = part.version?;
                if let Some(previous) = version {
                    if previous != &stamp || self.target.as_ref()?.0 != name {
                        return None;
                    }
                } else {
                    if !valid_leaf(&name) || stamp.is_empty() || stamp.len() > 256 {
                        return None;
                    }
                    *version = Some(stamp);
                    *digest = Some(part.sha256.filter(|s| s.len() == 64)?);
                    self.target = Some((name, part.size));
                }
                hash.update(&bytes);
                if done && digest.as_ref()? != &format!("{:x}", hash.finalize_reset()) {
                    return None;
                }
            }
        }
        let (name, total) = self.target.as_ref()?;
        if *total != part.size {
            return None;
        }
        self.done = done;
        Some(Part {
            name: name.clone(),
            total: *total,
            bytes,
            done,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project() -> Reader {
        let mut peer = super::super::tests::peer();
        assert!(Reader::project(&peer, "brief.pdf".into()).is_none());
        peer.protocol.capabilities.push("task_files_v1".into());
        Reader::project(&peer, "brief.pdf".into()).unwrap()
    }

    fn range(data: &[u8], total: u64, hash: Option<String>) -> Range {
        Range {
            name: Some("brief.pdf".into()),
            mime: None,
            size: total,
            version: Some("one".into()),
            sha256: hash,
            data: STANDARD.encode(data),
        }
    }

    #[test]
    fn the_last_chunk_is_released_only_after_whole_file_verification() {
        let bytes = vec![42; RANGE as usize + 17];
        let total = bytes.len() as u64;
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let first = &bytes[..RANGE as usize];
        for damage in ["version", "digest", "name", "size", "short", "good"] {
            let mut read = project();
            assert_eq!(
                read.request("owner", "task").params,
                json!(["owner",{"task":"task","link":"brief.pdf","offset":0,"len":RANGE,"version":null}])
            );
            assert!(
                !read
                    .accept(range(first, total, Some(hash.clone())))
                    .unwrap()
                    .done
            );
            let command = read.request("owner", "task");
            assert_eq!(command.params[1]["version"], "one");
            assert_eq!(command.params[1]["offset"], RANGE);
            let mut last = range(&bytes[RANGE as usize..], total, None);
            match damage {
                "version" => last.version = Some("two".into()),
                "name" => last.name = Some("other".into()),
                "digest" => last.data = STANDARD.encode([43; 17]),
                "size" => last.size += 1,
                "short" => last.data = STANDARD.encode([42; 12]),
                _ => {}
            }
            assert_eq!(
                read.accept(last)
                    .is_some_and(|part| part.done && part.bytes == [42; 17]),
                damage == "good"
            );
            assert!(read.accept(range(&[], total, None)).is_none());
        }
    }

    #[test]
    fn attachment_and_project_limits_and_shapes_are_distinct() {
        let id = "a".repeat(32);
        for bad in ["..", "a/b", "a\\b", "a\u{202e}txt", "a:b", " "] {
            assert!(Reader::attachment(id.clone(), bad.into(), "image/png".into(), 1).is_none());
        }
        assert!(
            Reader::attachment(
                id.clone(),
                "test".into(),
                "image/png".into(),
                MAX_ATTACHMENT + 1
            )
            .is_none()
        );
        let mut attachment =
            Reader::attachment(id.clone(), "test".into(), "image/png".into(), 3).unwrap();
        let command = attachment.request("a", "b");
        assert_eq!(command.method, Method::ReadAttachment);
        assert_eq!(
            command.params,
            json!(["a",{"task":"b","attachment":id,"offset":0,"len":RANGE}])
        );
        let chunk = command
            .decode(json!({"size":3,"mime":"image/png","data":"YWJj"}))
            .unwrap();
        assert_eq!(attachment.accept(chunk).unwrap().bytes, b"abc");
        assert!(project().accept(range(&[], 0, None)).is_none());
        assert!(
            project()
                .accept(range(&[], 0, Some(format!("{:x}", Sha256::digest([])))))
                .unwrap()
                .done
        );
        assert!(
            project()
                .accept(range(&[0], MAX_TASK_FILE + 1, None))
                .is_none()
        );
    }
}
