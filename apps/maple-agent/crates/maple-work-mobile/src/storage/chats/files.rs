use super::{Cursor, Files, Issue, Manifest, SessionEntry, stem};
use chacha20poly1305::{
    XNonce,
    aead::{Aead, Payload},
};
use pi_coding_agent::session::SESSION_VERSION;
use rand::{RngCore, rngs::OsRng};
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use zeroize::Zeroizing;

// Bound allocations before trusting any on-disk length. Also enforce on write
// so a successful save can always be read by this version.
const MAX_MANIFEST: u64 = 32 * 1024;
const MAX_HISTORY: u64 = 64 * 1024 * 1024;
const NONCE: usize = 24;

fn encode(value: &(impl Serialize + ?Sized)) -> Result<Zeroizing<Vec<u8>>, Issue> {
    let mut plaintext = Zeroizing::new(Vec::new());
    serde_json::to_writer(&mut *plaintext, value).map_err(|_| Issue::Storage)?;
    Ok(plaintext)
}

fn regular(options: &mut OpenOptions, path: &Path) -> Result<File, Issue> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| Issue::Storage)?;
    let metadata = file.metadata().map_err(|_| Issue::Storage)?;
    if !metadata.is_file() {
        return Err(Issue::Storage);
    }
    #[cfg(unix)]
    if std::os::unix::fs::MetadataExt::nlink(&metadata) != 1 {
        return Err(Issue::Storage);
    }
    Ok(file)
}

impl Files {
    pub(super) fn path(&self, name: &str, extension: &str) -> PathBuf {
        self.root.join(format!("{name}.{extension}"))
    }

    pub(super) fn remove_if_present(&self, name: &str, extension: &str) -> Result<(), Issue> {
        match fs::remove_file(self.path(name, extension)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(_) => Err(Issue::Storage),
        }
    }

    pub(super) fn sync(&self) -> Result<(), Issue> {
        #[cfg(unix)]
        File::open(&self.root)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| Issue::Storage)?;
        Ok(())
    }

    fn seal(&self, aad: &str, plaintext: &[u8]) -> Result<Vec<u8>, Issue> {
        let mut nonce = [0; NONCE];
        OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| Issue::Storage)?;
        let body = self
            .cipher
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: plaintext,
                    aad: aad.as_bytes(),
                },
            )
            .map_err(|_| Issue::Storage)?;
        Ok([nonce.as_slice(), &body].concat())
    }

    fn unseal<T: DeserializeOwned>(&self, aad: &str, bytes: &[u8]) -> Result<T, Issue> {
        let (nonce, body) = bytes.split_first_chunk::<NONCE>().ok_or(Issue::Storage)?;
        let plaintext = Zeroizing::new(
            self.cipher
                .decrypt(
                    &XNonce::from(*nonce),
                    Payload {
                        msg: body,
                        aad: aad.as_bytes(),
                    },
                )
                .map_err(|_| Issue::Storage)?,
        );
        serde_json::from_slice(&plaintext).map_err(|_| Issue::Storage)
    }

    pub(super) fn manifest(&self, name: &str) -> Result<Manifest, Issue> {
        let file = regular(OpenOptions::new().read(true), &self.path(name, "chat"))?;
        let mut bytes = Vec::new();
        file.take(MAX_MANIFEST + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| Issue::Storage)?;
        if bytes.len() as u64 > MAX_MANIFEST {
            return Err(Issue::Storage);
        }
        let manifest: Manifest = self.unseal(&format!("{}/{name}/manifest", self.scope), &bytes)?;
        let cursor = manifest.cursor;
        if manifest.header.version != SESSION_VERSION
            || manifest.header.id != manifest.summary.id
            || stem(&manifest.header.id)? != name
            || cursor.generation.is_nil()
            || manifest.summary.users > cursor.entries
            || (cursor.entries == 0) != (cursor.bytes == 0)
            || cursor.bytes > MAX_HISTORY
        {
            return Err(Issue::Storage);
        }
        Ok(manifest)
    }

    pub(super) fn publish(&self, name: &str, manifest: &Manifest) -> Result<(), Issue> {
        let bytes = self.seal(
            &format!("{}/{name}/manifest", self.scope),
            &encode(manifest)?,
        )?;
        if bytes.len() as u64 > MAX_MANIFEST || manifest.summary.model.is_empty() {
            return Err(Issue::Storage);
        }
        let temp = self.path(name, "new");
        self.remove_if_present(name, "new")?;
        let mut file = regular(OpenOptions::new().create_new(true).write(true), &temp)?;
        file.write_all(&bytes)
            .and_then(|()| file.sync_all())
            .map_err(|_| Issue::Storage)?;
        fs::rename(temp, self.path(name, "chat")).map_err(|_| Issue::Storage)
    }

    fn frame_aad(&self, name: &str, cursor: Cursor, offset: u64) -> String {
        format!(
            "{}/{name}/history/{}/{offset}",
            self.scope, cursor.generation
        )
    }

    pub(super) fn history(&self, name: &str, cursor: Cursor) -> Result<Vec<SessionEntry>, Issue> {
        let mut entries = Vec::new();
        if cursor.bytes == 0 {
            return Ok(entries);
        }
        let mut log = regular(OpenOptions::new().read(true), &self.path(name, "log"))?;
        let mut offset = 0;
        while offset < cursor.bytes {
            let mut len = [0; 4];
            log.read_exact(&mut len).map_err(|_| Issue::Storage)?;
            let len = u32::from_be_bytes(len) as u64;
            let end = offset + 4 + len;
            if end > cursor.bytes {
                return Err(Issue::Storage);
            }
            let mut frame = vec![0; len as usize];
            log.read_exact(&mut frame).map_err(|_| Issue::Storage)?;
            let batch: Vec<SessionEntry> =
                self.unseal(&self.frame_aad(name, cursor, offset), &frame)?;
            entries.extend(batch);
            offset = end;
        }
        if entries.len() != cursor.entries {
            return Err(Issue::Storage);
        }
        Ok(entries)
    }

    pub(super) fn append(
        &self,
        name: &str,
        cursor: &mut Cursor,
        entries: &[SessionEntry],
    ) -> Result<(), Issue> {
        // A tool can supply details nested beyond the JSON reader's limit.
        // Validate just this batch before making it part of a readable chat.
        let encoded = encode(entries)?;
        if cursor.bytes + encoded.len() as u64 > MAX_HISTORY {
            return Err(Issue::Storage);
        }
        serde_json::from_slice::<Vec<SessionEntry>>(&encoded).map_err(|_| Issue::Storage)?;
        let bytes = self.seal(&self.frame_aad(name, *cursor, cursor.bytes), &encoded)?;
        let end = cursor.bytes + 4 + bytes.len() as u64;
        if end > MAX_HISTORY {
            return Err(Issue::Storage);
        }
        let mut log = regular(
            OpenOptions::new().write(true).create(cursor.bytes == 0),
            &self.path(name, "log"),
        )?;
        let len = log.metadata().map_err(|_| Issue::Storage)?.len();
        if len < cursor.bytes {
            return Err(Issue::Storage);
        }
        // Any bytes beyond the authenticated extent were never committed.
        if len > cursor.bytes {
            log.set_len(cursor.bytes).map_err(|_| Issue::Storage)?;
        }
        log.seek(SeekFrom::Start(cursor.bytes))
            .map_err(|_| Issue::Storage)?;
        log.write_all(&(bytes.len() as u32).to_be_bytes())
            .and_then(|()| log.write_all(&bytes))
            .and_then(|()| log.sync_all())
            .map_err(|_| Issue::Storage)?;
        if cursor.bytes == 0 {
            // Persist the new log's directory entry before referring to it.
            self.sync()?;
        }
        cursor.bytes = end;
        cursor.entries += entries.len();
        Ok(())
    }
}
