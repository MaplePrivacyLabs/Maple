//! Phone-owned Pi sessions. One device-protected key per verified account
//! and install. Only the worker uses this synchronous API, never a UI callback.
//!
//! The small encrypted manifest is the commit point. List reads no transcripts.
//! First sync a new frame to the journal, then atomically publish its extent.
//! An interrupted write leaves at most an uncommitted tail to overwrite.

use super::{Issue, Storage};
use chacha20poly1305::XChaCha20Poly1305;
use pi_ai::Message;
use pi_coding_agent::{
    messages::SessionMessage,
    session::{EntryKind, SessionEntry, SessionHeader, SessionManager},
    store::SessionStore,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard},
};
use uuid::Uuid;

mod files;
mod python;
pub(crate) use python::PYTHON_TTL;
#[cfg(any(target_os = "ios", target_os = "android"))]
pub(super) use python::prune_python;
#[cfg(test)]
mod tests;

// There is only one app process, but a new account worker can outlive or
// overlap an old session handle. Serialize just the disk operations.
static DISK: Mutex<()> = Mutex::new(());

fn lock() -> Result<MutexGuard<'static, ()>, Issue> {
    DISK.lock().map_err(|_| Issue::Storage)
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Summary {
    pub id: String,
    pub title: String,
    pub model: String,
    pub updated_ms: i64,
    // Monotonic across the whole Pi tree, even after compaction or context edits.
    pub users: usize,
    pub interrupted: bool,
}

#[derive(Serialize, Deserialize)]
struct Manifest {
    summary: Summary,
    header: SessionHeader,
    cursor: Cursor,
    // Old chats have neither field. Removal invalidates even a late writer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    python_reset: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    python_record: Option<Uuid>,
}

// A stale manager cannot append after a second writer advances this session,
// or after a deletion, even if the caller later reuses the same id.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Cursor {
    generation: Uuid,
    bytes: u64,
    entries: usize,
}

/// Cache keys follow authenticated chat generations, never a UI row or title.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ChatInstance {
    scope: String,
    pub id: String,
    generation: Uuid,
    reset: Option<Uuid>,
}

#[derive(Clone)]
pub(crate) struct Chats(Arc<Files>);

struct Files {
    root: PathBuf,
    scope: String,
    cipher: XChaCha20Poly1305,
}

impl Storage {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub(crate) fn chats(&self, user: Uuid) -> Result<Chats, Issue> {
        use super::keychain::{Keychain, private_directory};
        let key = Keychain::for_account(self.profile, self.installation, user, "chat-key");
        Chats::load(
            &private_directory()?,
            &self.profile.keychain_scope(),
            self.installation,
            user,
            &key,
        )
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub(crate) fn chats(&self, _: Uuid) -> Result<Chats, Issue> {
        Err(Issue::Configuration)
    }
}

fn stem(id: &str) -> Result<String, Issue> {
    let uuid = Uuid::parse_str(id).map_err(|_| Issue::Identity)?;
    if uuid.get_version_num() != 7 || uuid.to_string() != id {
        return Err(Issue::Identity);
    }
    Ok(format!("{:x}", Sha256::digest(id)))
}

impl Chats {
    #[cfg(any(target_os = "ios", target_os = "android", test))]
    fn load(
        directory: &std::path::Path,
        profile: &str,
        installation: Uuid,
        user: Uuid,
        item: &dyn super::Item,
    ) -> Result<Self, Issue> {
        use chacha20poly1305::KeyInit;
        use rand::{RngCore, rngs::OsRng};
        use zeroize::Zeroizing;

        if user.is_nil() || installation.is_nil() || profile.is_empty() {
            return Err(Issue::Identity);
        }
        let _guard = lock()?;
        let identity = format!("{profile}/{installation}/{user}");
        let scope = format!("chats-v1-{:x}", Sha256::digest(identity));
        let root = directory.join(&scope);
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut directory, 0o700);
        directory
            .recursive(true)
            .create(&root)
            .map_err(|_| Issue::Storage)?;
        if !fs::symlink_metadata(&root).is_ok_and(|m| m.is_dir()) {
            return Err(Issue::Storage);
        }
        let key = match item.read()? {
            Some(key) => key,
            None => {
                // Never replace a missing key if there is history to recover.
                if fs::read_dir(&root)
                    .map_err(|_| Issue::Storage)?
                    .next()
                    .is_some()
                {
                    return Err(Issue::Storage);
                }
                let mut key = Zeroizing::new(vec![0u8; 32]);
                OsRng.try_fill_bytes(&mut key).map_err(|_| Issue::Storage)?;
                item.add(&key)?;
                key
            }
        };
        let cipher = XChaCha20Poly1305::new_from_slice(&key).map_err(|_| Issue::Storage)?;
        python::prune(&root, python::BUDGET);
        Ok(Self(Arc::new(Files {
            root,
            scope,
            cipher,
        })))
    }

    #[cfg(test)]
    pub(crate) fn temporary(root: &std::path::Path) -> Self {
        use super::Item;
        let key = super::tests::FakeItem::default();
        key.add(&[42; 32]).unwrap();
        Self::load(root, "test", Uuid::from_u128(1), Uuid::from_u128(2), &key).unwrap()
    }

    pub(crate) fn list(&self) -> Result<Vec<Summary>, Issue> {
        let _guard = lock()?;
        let mut summaries = Vec::new();
        for entry in fs::read_dir(&self.0.root).map_err(|_| Issue::Storage)? {
            let path = entry.map_err(|_| Issue::Storage)?.path();
            if path.extension().is_some_and(|ext| ext == "chat") {
                let name = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .ok_or(Issue::Storage)?;
                summaries.push(self.0.manifest(name)?.summary);
            }
        }
        summaries.sort_unstable_by(|a, b| {
            b.updated_ms
                .cmp(&a.updated_ms)
                .then_with(|| b.id.cmp(&a.id))
        });
        Ok(summaries)
    }

    pub(crate) fn instance(&self, id: &str) -> Result<ChatInstance, Issue> {
        let _guard = lock()?;
        let manifest = self.0.manifest(&stem(id)?)?;
        Ok(ChatInstance {
            scope: self.0.scope.clone(),
            id: id.to_owned(),
            generation: manifest.cursor.generation,
            reset: manifest.python_reset,
        })
    }

    pub(crate) fn summary(&self, id: &str) -> Result<Summary, Issue> {
        let _guard = lock()?;
        Ok(self.0.manifest(&stem(id)?)?.summary)
    }

    pub(crate) fn create(
        &self,
        id: &str,
        title: &str,
        model: &str,
    ) -> Result<SessionManager, Issue> {
        let _guard = lock()?;
        let name = stem(id)?;
        if self
            .0
            .path(&name, "chat")
            .try_exists()
            .map_err(|_| Issue::Storage)?
        {
            return Err(Issue::Storage);
        }
        self.0.remove_if_present(&name, "docs")?;
        self.0.remove_if_present(&name, "python")?;
        let cursor = Cursor {
            generation: Uuid::new_v4(),
            bytes: 0,
            entries: 0,
        };
        let manager = SessionManager::create_with_id(id, "/workspace", self.store(&name, cursor));
        let manifest = Manifest {
            summary: Summary {
                id: id.to_owned(),
                title: title.to_owned(),
                model: model.to_owned(),
                updated_ms: manager.header().timestamp,
                users: 0,
                interrupted: false,
            },
            header: manager.header().clone(),
            cursor,
            python_reset: None,
            python_record: None,
        };
        self.0.publish(&name, &manifest)?;
        self.0.sync()?;
        Ok(manager)
    }

    pub(crate) fn open(&self, id: &str) -> Result<SessionManager, Issue> {
        let _guard = lock()?;
        let name = stem(id)?;
        let manifest = self.0.manifest(&name)?;
        let entries = self.0.history(&name, manifest.cursor)?;
        Ok(SessionManager::open(
            manifest.header,
            entries,
            self.store(&name, manifest.cursor),
        ))
    }

    fn store(&self, name: &str, cursor: Cursor) -> Box<dyn SessionStore> {
        Box::new(Journal {
            files: self.0.clone(),
            name: name.to_owned(),
            cursor,
        })
    }

    pub(crate) fn update(&self, id: &str, model: &str, interrupted: bool) -> Result<(), Issue> {
        let _guard = lock()?;
        let name = stem(id)?;
        let mut manifest = self.0.manifest(&name)?;
        manifest.summary.model = model.to_owned();
        manifest.summary.interrupted = interrupted;
        manifest.summary.updated_ms = pi_ai::now_ms();
        self.0.publish(&name, &manifest)?;
        self.0.sync()
    }

    pub(crate) fn delete(&self, id: &str) -> Result<(), Issue> {
        let _guard = lock()?;
        let name = stem(id)?;
        self.0.manifest(&name)?;
        fs::remove_file(self.0.path(&name, "chat")).map_err(|_| Issue::Storage)?;
        // Make the deletion durable before discarding its backing log.
        self.0.sync()?;
        self.0.remove_if_present(&name, "log")?;
        self.0.remove_if_present(&name, "docs")?;
        self.0.remove_if_present(&name, "python")?;
        self.0.remove_if_present(&name, "new")?;
        self.0.sync()
    }
}

struct Journal {
    files: Arc<Files>,
    name: String,
    cursor: Cursor,
}

impl Journal {
    fn commit(
        &mut self,
        header: Option<&SessionHeader>,
        entries: &[SessionEntry],
    ) -> Result<(), Issue> {
        let _guard = lock()?;
        let mut manifest = self.files.manifest(&self.name)?;
        if manifest.cursor != self.cursor {
            return Err(Issue::Storage);
        }
        // Pi calls write_all on the first conversation and when retrying an
        // I/O error. Replay only the missing suffix of its append-only tree.
        let pending = if let Some(header) = header {
            if header != &manifest.header || entries.len() < self.cursor.entries {
                return Err(Issue::Storage);
            }
            let (saved, pending) = entries.split_at(self.cursor.entries);
            // Compare Pi's immutable entry identities. Optional JSON details
            // such as Some(null) can normalize to None on deserialization.
            let committed = self.files.history(&self.name, self.cursor)?;
            if saved
                .iter()
                .zip(committed)
                .any(|(a, b)| a.id != b.id || a.parent_id != b.parent_id)
            {
                return Err(Issue::Storage);
            }
            pending
        } else {
            entries
        };
        if !pending.is_empty() {
            self.files
                .append(&self.name, &mut manifest.cursor, pending)?;
            // Admission and the new cursor must survive a crash together.
            // Model selection, explicit-resume instructions and tool entries
            // must not consume a draft or re-open a previously completed turn.
            for entry in pending {
                let EntryKind::Message {
                    message: SessionMessage::Llm(message),
                } = &entry.kind
                else {
                    continue;
                };
                match message {
                    Message::User(_) => {
                        manifest.summary.users += 1;
                        manifest.summary.interrupted = true;
                    }
                    // A completed answer may be durable before the UI gets its
                    // terminal event, e.g. while displaying a remote machine.
                    Message::Assistant(reply)
                        if reply.stop_reason == pi_ai::StopReason::Stop
                            && reply.tool_calls().next().is_none()
                            && !reply.text().is_empty() =>
                    {
                        manifest.summary.interrupted = false;
                    }
                    _ => {}
                }
            }
            manifest.summary.updated_ms = pi_ai::now_ms();
            self.files.publish(&self.name, &manifest)?;
            // Rename succeeded. If directory sync fails, retry only that sync.
            self.cursor = manifest.cursor;
        }
        self.files.sync()
    }
}

impl SessionStore for Journal {
    fn write_all(&mut self, header: &SessionHeader, entries: &[SessionEntry]) -> io::Result<()> {
        self.commit(Some(header), entries)
            .map_err(|_| io::Error::other("Cannot save phone chat"))
    }

    fn append(&mut self, entry: &SessionEntry) -> io::Result<()> {
        self.commit(None, std::slice::from_ref(entry))
            .map_err(|_| io::Error::other("Cannot save phone chat"))
    }
}
