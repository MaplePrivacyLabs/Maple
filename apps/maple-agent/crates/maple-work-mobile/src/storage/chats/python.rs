//! Disposable, device-only Python state. A small public header identifies
//! the runtime and write time so cleanup can run without unlocking accounts.
//! Both are authenticated on read, along with the chat and manifest version.
use super::{ChatInstance, Chats, Issue, Manifest, files::regular, lock, stem};
use chacha20poly1305::{XNonce, aead::AeadInOut};
use maple_work_python::{CHECKPOINT_LIMIT, IMAGE_ID};
use rand::{RngCore, rngs::OsRng};
use std::{
    fs::{self, File, OpenOptions},
    io::Read,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;
use zeroize::Zeroizing;

pub(crate) const PYTHON_TTL: Duration = Duration::from_secs(3 * 24 * 60 * 60);
pub(super) const BUDGET: u64 = 256 * 1024 * 1024;
const HEADER: usize = IMAGE_ID.len() + 8;
const NONCE: usize = 24;
const TAG: usize = 16;
pub(super) const MAX_FILE: u64 = (HEADER + NONCE + CHECKPOINT_LIMIT + TAG) as u64;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn header(file: &mut File, now: u64) -> Option<u64> {
    let mut bytes = [0; HEADER];
    file.read_exact(&mut bytes).ok()?;
    let time = u64::from_le_bytes(bytes.strip_prefix(IMAGE_ID.as_bytes())?.try_into().ok()?);
    (now.checked_sub(time)? < PYTHON_TTL.as_millis() as u64).then_some(time)
}

fn aad(chat: &ChatInstance, name: &str, version: Uuid, time: u64) -> String {
    format!(
        "{}/{name}/python-v2/{}/{version}/{IMAGE_ID}/{time}",
        chat.scope, chat.generation
    )
}

impl Chats {
    fn checked_chat(&self, chat: &ChatInstance) -> Result<(String, Manifest), Issue> {
        let name = stem(&chat.id)?;
        let manifest = self.0.manifest(&name)?;
        if self.0.scope != chat.scope
            || manifest.cursor.generation != chat.generation
            || manifest.python_reset != chat.reset
        {
            return Err(Issue::Identity);
        }
        Ok((name, manifest))
    }

    #[cfg(test)]
    pub(crate) fn save_python(
        &self,
        chat: &ChatInstance,
        data: Zeroizing<Vec<u8>>,
    ) -> Result<(), Issue> {
        self.save_python_if(chat, data, || true)
    }

    // A cheap hint for the system prompt. Only python_data can authorize a restore.
    pub(crate) fn has_python(&self, chat: &ChatInstance) -> bool {
        let Ok(_guard) = lock() else { return false };
        self.checked_chat(chat).is_ok_and(|(name, manifest)| {
            manifest.python_record.is_some()
                && regular(OpenOptions::new().read(true), &self.0.path(&name, "python"))
                    .is_ok_and(|mut file| header(&mut file, now()).is_some())
        })
    }

    pub(crate) fn python_data(
        &self,
        chat: &ChatInstance,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, Issue> {
        let _guard = lock()?;
        let (name, manifest) = self.checked_chat(chat)?;
        let Some(version) = manifest.python_record else {
            return Ok(None);
        };
        let path = self.0.path(&name, "python");
        if !path.try_exists().map_err(|_| Issue::Storage)? {
            return Ok(None);
        }
        let mut file = regular(OpenOptions::new().read(true), &path)?;
        let len = file.metadata().map_err(|_| Issue::Storage)?.len();
        if len > MAX_FILE {
            return Err(Issue::Storage);
        }
        let Some(time) = header(&mut file, now()) else {
            self.0.remove_if_present(&name, "python")?;
            return Ok(None);
        };
        let mut nonce = [0; NONCE];
        file.read_exact(&mut nonce).map_err(|_| Issue::Storage)?;
        let mut data = Zeroizing::new(Vec::with_capacity(len as usize));
        file.take((CHECKPOINT_LIMIT + TAG + 1) as u64)
            .read_to_end(&mut data)
            .map_err(|_| Issue::Storage)?;
        if data.len() > CHECKPOINT_LIMIT + TAG {
            return Err(Issue::Storage);
        }
        self.0
            .cipher
            .decrypt_in_place(
                &XNonce::from(nonce),
                aad(chat, &name, version, time).as_bytes(),
                &mut *data,
            )
            .map_err(|_| Issue::Storage)?;
        Ok(Some(data))
    }

    pub(crate) fn save_python_if(
        &self,
        chat: &ChatInstance,
        mut data: Zeroizing<Vec<u8>>,
        running: impl Fn() -> bool,
    ) -> Result<(), Issue> {
        if data.is_empty() || data.len() > CHECKPOINT_LIMIT {
            return Err(Issue::Storage);
        }
        let version = Uuid::new_v4();
        let time = now();
        let mut nonce = [0; NONCE];
        OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| Issue::Storage)?;
        // Encrypt in place off the disk lock. Re-check authority after the
        // expensive step, immediately before replacing either file.
        self.0
            .cipher
            .encrypt_in_place(
                &XNonce::from(nonce),
                aad(chat, &stem(&chat.id)?, version, time).as_bytes(),
                &mut *data,
            )
            .map_err(|_| Issue::Storage)?;
        let _guard = lock()?;
        if !running() {
            return Ok(());
        }
        let (name, mut manifest) = self.checked_chat(chat)?;
        self.0.replace_parts(
            &name,
            "python",
            &[IMAGE_ID.as_bytes(), &time.to_le_bytes(), &nonce, &data],
        )?;
        manifest.python_record = Some(version);
        self.0.publish(&name, &manifest)?;
        self.0.sync()?;
        prune(&self.0.root, BUDGET);
        Ok(())
    }

    /// Losing a cache entry must not prevent the next cell from running.
    pub(crate) fn discard_python_if(
        &self,
        chat: &ChatInstance,
        running: impl Fn() -> bool,
    ) -> Result<(), Issue> {
        let _guard = lock()?;
        if !running() {
            return Ok(());
        }
        let (name, mut manifest) = self.checked_chat(chat)?;
        self.0.remove_if_present(&name, "python")?;
        if manifest.python_record.take().is_some() {
            self.0.publish(&name, &manifest)?;
            self.0.sync()?;
        }
        Ok(())
    }

    /// Invalidate derived values before committing a document removal.
    pub(crate) fn reset_python(&self, id: &str) -> Result<(), Issue> {
        let _guard = lock()?;
        let name = stem(id)?;
        let mut manifest = self.0.manifest(&name)?;
        manifest.python_reset = Some(Uuid::new_v4());
        manifest.python_record = None;
        self.0.publish(&name, &manifest)?;
        self.0.remove_if_present(&name, "python")?;
        self.0.sync()
    }
}

fn digest(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(any(target_os = "ios", target_os = "android"))]
pub(crate) fn prune_python(directory: &Path) {
    if let Ok(_guard) = lock() {
        prune_at(directory, BUDGET, now());
    }
}

pub(super) fn prune(root: &Path, budget: u64) {
    if let Some(parent) = root.parent() {
        prune_at(parent, budget, now());
    }
}

// Only under the same disk lock as replace/delete. Never open another
// account's key, decrypt data, follow links, or remove chats or documents.
pub(super) fn prune_at(directory: &Path, budget: u64, now: u64) {
    let mut keep = Vec::new();
    let Ok(roots) = fs::read_dir(directory) else {
        return;
    };
    for root in roots.flatten() {
        if !root
            .file_name()
            .to_str()
            .and_then(|s| s.strip_prefix("chats-v1-"))
            .is_some_and(digest)
            || !root.file_type().is_ok_and(|ty| ty.is_dir())
        {
            continue;
        }
        let Ok(entries) = fs::read_dir(root.path()) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !matches!(
                path.extension().and_then(|s| s.to_str()),
                Some("python" | "new")
            ) || !path
                .file_stem()
                .and_then(|s| s.to_str())
                .is_some_and(digest)
                || !entry.file_type().is_ok_and(|ty| ty.is_file())
            {
                continue;
            }
            // A .new file left under the lock is an uncommitted temp file.
            if path.extension().is_some_and(|ext| ext == "new")
                || !path
                    .with_extension("chat")
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file())
            {
                let _ = fs::remove_file(path);
                continue;
            }
            let Ok(mut file) = regular(OpenOptions::new().read(true), &path) else {
                continue;
            };
            let Ok(meta) = file.metadata() else { continue };
            if let Some(time) = header(&mut file, now)
                && meta.len() <= MAX_FILE
            {
                keep.push((time, meta.len(), path));
            } else {
                let _ = fs::remove_file(path);
            }
        }
    }
    keep.sort_unstable_by_key(|row| std::cmp::Reverse(row.0));
    let mut total = 0u64;
    for (_, len, path) in keep {
        total = total.saturating_add(len);
        if total > budget {
            let _ = fs::remove_file(path);
        }
    }
}
