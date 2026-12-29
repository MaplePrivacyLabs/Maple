//! Device-owned copies. A name is only for display and export. Python sees
//! an opaque alias plus extension. Neither name is ever opened as a path.
use crate::{Issue, tasks::files::valid_leaf};
use std::sync::Arc;
use uuid::Uuid;
use zeroize::Zeroizing;

const MB: usize = 1024 * 1024;
const MAX_FILE: usize = 6 * MB;
const MAX_FILES: usize = 12;
const MAX_TOTAL: usize = 12 * MB;
pub(crate) const MAX_RECORD: usize = MAX_TOTAL + 64 * 1024;
const FORMATS: [&str; 8] = ["txt", "md", "json", "csv", "docx", "xlsx", "pdf", "jpg"];

// Reserve the alias namespace so an old reference to a removed copy can
// never resolve to a new draft simply because the model reused its name.
fn looks_like_handle(name: &str) -> bool {
    name.split_once('.').is_some_and(|(stem, _)| {
        stem.strip_prefix('f').is_some_and(|suffix| {
            suffix.len() == 8 && suffix.bytes().all(|c| c.is_ascii_hexdigit())
        })
    })
}

#[derive(uniffi::Record)]
pub struct PhoneSource {
    pub name: String,
    pub data: Vec<u8>,
    /// Earlier iOS copies include a bounded text layer. New PDFs are read on demand.
    pub pages: Vec<String>,
}

#[derive(Clone, uniffi::Record)]
pub struct PhoneDocument {
    pub id: String,
    pub name: String,
    pub handle: String,
    pub size: u64,
    pub generated: bool,
    /// Ordinal in the full visible conversation, independent of folded steps
    /// or the model's current context. Zero means there is no known owner.
    pub turn: u32,
    /// Only a selection for an upcoming message belongs in the composer.
    pub pending: bool,
}

impl PhoneDocument {
    pub fn link(&self) -> String {
        format!("file:///maple/{}", self.id)
    }
}

#[derive(Clone)]
pub(crate) struct Document {
    pub info: PhoneDocument,
    pub data: Zeroizing<Vec<u8>>,
    pub pages: Zeroizing<Vec<u8>>,
}

#[derive(Default, Clone)]
pub(crate) struct Documents(Vec<Arc<Document>>);

impl Documents {
    pub fn list(&self) -> Vec<PhoneDocument> {
        self.0.iter().map(|d| d.info.clone()).collect()
    }

    pub fn handles(&self) -> Vec<&str> {
        self.0.iter().map(|d| d.info.handle.as_str()).collect()
    }

    pub fn photos(&self, turn: u32) -> impl Iterator<Item = &Document> {
        self.0
            .iter()
            .map(AsRef::as_ref)
            .filter(move |doc: &&Document| {
                doc.info.turn == turn && doc.info.handle.ends_with(".jpg")
            })
    }

    pub fn by_id(&self, id: &str) -> Option<Arc<Document>> {
        self.0.iter().find(|d| d.info.id == id).cloned()
    }

    pub fn by_handle(&self, key: &str) -> Option<&Document> {
        self.0
            .iter()
            // Python chose the name of a generated copy. It can re-open that
            // copy immediately. Picker names are never a lookup key.
            .find(|d| d.info.handle == key || (d.info.generated && d.info.name == key))
            .map(AsRef::as_ref)
    }

    pub fn remove(&mut self, id: &str) -> bool {
        let size = self.0.len();
        self.0.retain(|d| d.info.id != id);
        size > self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn include_pending(&mut self, current: u32) -> bool {
        let mut changed = false;
        for doc in &mut self.0 {
            if !doc.info.generated && doc.info.turn > current {
                Arc::make_mut(doc).info.turn = current;
                changed = true;
            }
        }
        changed
    }

    pub fn add(
        &mut self,
        source: PhoneSource,
        generated: bool,
        turn: u32,
    ) -> Result<&PhoneDocument, Issue> {
        let PhoneSource { name, data, pages } = source;
        let layer = if pages.is_empty() {
            vec![]
        } else {
            if pages.len() > 100 || pages.iter().map(String::len).sum::<usize>() > MB {
                return Err(Issue::Storage);
            }
            serde_json::to_vec(&pages).map_err(|_| Issue::Storage)?
        };
        self.insert(Uuid::new_v4(), name, generated, turn, data, layer)
    }

    fn insert(
        &mut self,
        id: Uuid,
        name: String,
        generated: bool,
        turn: u32,
        data: Vec<u8>,
        pages: Vec<u8>,
    ) -> Result<&PhoneDocument, Issue> {
        let (_, ext) = name.rsplit_once('.').ok_or(Issue::Storage)?;
        let ext = ext.to_ascii_lowercase();
        let size = data.len();
        let used: usize = self.0.iter().map(|f| f.data.len() + f.pages.len()).sum();
        if !valid_leaf(&name)
            || name.starts_with('.')
            || !FORMATS.contains(&ext.as_str())
            || size == 0
            || size > MAX_FILE
            || pages.len() > 2 * MB
            || (ext != "pdf" && !pages.is_empty())
            || (generated && matches!(ext.as_str(), "pdf" | "jpg"))
            || self.0.len() >= MAX_FILES
            || used + size + pages.len() > MAX_TOTAL
            || id.is_nil()
            || self.by_id(&id.to_string()).is_some()
            || self
                .0
                .iter()
                .any(|d| d.info.name.eq_ignore_ascii_case(&name))
        {
            return Err(Issue::Storage);
        }
        match ext.as_str() {
            "docx" | "xlsx" if !data.starts_with(b"PK\x03\x04") => return Err(Issue::Storage),
            "jpg" if !data.starts_with(b"\xff\xd8\xff") || !data.ends_with(b"\xff\xd9") => {
                return Err(Issue::Storage);
            }
            "pdf" if !data.starts_with(b"%PDF-") => return Err(Issue::Storage),
            "md" | "json" | "csv" | "txt"
                if std::str::from_utf8(&data).is_err() || data.contains(&0) =>
            {
                return Err(Issue::Storage);
            }
            _ => {}
        }
        // Stable per-copy IDs keep old cells from silently targeting a different
        // input after removal. No user-supplied filename is added to the prompt.
        let handle = format!("f{:08x}.{ext}", id.as_fields().0);
        if self.by_handle(&handle).is_some()
            || (generated && (self.by_handle(&name).is_some() || looks_like_handle(&name)))
        {
            return Err(Issue::Storage);
        }
        let info = PhoneDocument {
            id: id.to_string(),
            handle,
            name,
            size: size as u64,
            generated,
            turn,
            pending: false,
        };
        self.0.push(Arc::new(Document {
            info,
            data: Zeroizing::new(data),
            pages: Zeroizing::new(pages),
        }));
        Ok(&self.0.last().expect("just inserted").info)
    }

    // Length-prefixed byte slices avoid a JSON array or a base64 copy of
    // every workbook. Authenticate the entire record before decoding it.
    pub fn encode(&self) -> Zeroizing<Vec<u8>> {
        let mut bytes = Zeroizing::new(Vec::new());
        for file in &self.0 {
            bytes.extend(file.info.id.as_bytes());
            // Bit 1 adds an ordinal. Earlier copies (0/1) remain browsable
            // in Files without guessing which message they belonged to.
            bytes.push(2 | u8::from(file.info.generated));
            bytes.extend(file.info.turn.to_le_bytes());
            for part in [file.info.name.as_bytes(), &file.data, &file.pages] {
                bytes.extend((part.len() as u32).to_le_bytes());
                bytes.extend(part);
            }
        }
        bytes
    }

    pub fn decode(mut bytes: &[u8]) -> Result<Self, Issue> {
        fn part(bytes: &mut &[u8]) -> Result<Vec<u8>, Issue> {
            let length = bytes
                .split_off(..4)
                .ok_or(Issue::Storage)?
                .try_into()
                .map_err(|_| Issue::Storage)?;
            Ok(bytes
                .split_off(..u32::from_le_bytes(length) as usize)
                .ok_or(Issue::Storage)?
                .to_vec())
        }
        let mut docs = Self::default();
        while !bytes.is_empty() {
            let key = bytes.split_off(..36).ok_or(Issue::Storage)?;
            let id = Uuid::try_parse_ascii(key).map_err(|_| Issue::Storage)?;
            let flags = *bytes.split_off_first().ok_or(Issue::Storage)?;
            let generated = flags & 1 != 0;
            let turn = match flags {
                0 | 1 => 0,
                2 | 3 => u32::from_le_bytes(
                    bytes
                        .split_off(..4)
                        .ok_or(Issue::Storage)?
                        .try_into()
                        .map_err(|_| Issue::Storage)?,
                ),
                _ => return Err(Issue::Storage),
            };
            let name = String::from_utf8(part(&mut bytes)?).map_err(|_| Issue::Storage)?;
            docs.insert(
                id,
                name,
                generated,
                turn,
                part(&mut bytes)?,
                part(&mut bytes)?,
            )?;
        }
        Ok(docs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn photos_are_picker_only_and_follow_their_original_turn() {
        let mut files = Documents::default();
        let photo = || PhoneSource {
            name: "Location.JPG".into(),
            data: b"\xff\xd8\xffimage\xff\xd9".to_vec(),
            pages: vec![],
        };
        assert!(files.add(photo(), true, 1).is_err());
        let id = files.add(photo(), false, 3).unwrap().id.clone();
        let mut reopened = Documents::decode(&files.encode()).unwrap();
        let handle = reopened.handles()[0].to_owned();
        assert!(handle.ends_with(".jpg"));
        assert!(reopened.by_handle("Location.JPG").is_none());
        assert_eq!(reopened.photos(3).count(), 1);
        assert_eq!(reopened.photos(4).count(), 0);
        assert!(reopened.remove(&id));
        reopened.add(photo(), false, 5).unwrap();
        assert!(reopened.by_handle(&handle).is_none());
        assert_eq!(reopened.photos(3).count(), 0);
    }

    #[test]
    fn reject_invalid_copies_and_corrupt_records() {
        let mut files = Documents::default();
        let source = |name: &str| PhoneSource {
            name: name.into(),
            data: b"a,b".to_vec(),
            pages: vec![],
        };
        for name in [
            "../a.csv",
            ".a.csv",
            "a/b.csv",
            "a.pdf",
            "a.jpg",
            "a.xlsx",
            "a.docx",
            "app",
            "a.sh",
            "a.csv\u{200b}",
        ] {
            assert!(files.add(source(name), false, 1).is_err());
        }
        files.add(source("one.csv"), false, 1).unwrap();
        assert!(files.add(source("ONE.csv"), true, 1).is_err());
        let frame = files.encode();
        for n in 1..frame.len() {
            assert!(Documents::decode(&frame[..n]).is_err());
        }
        let copy = Documents::decode(&frame).unwrap();
        assert_eq!(copy.handles(), files.handles());
        assert_eq!(copy.list()[0].turn, 1);
        let mut old = frame.to_vec();
        old[36] = 0;
        old.drain(37..41);
        assert_eq!(Documents::decode(&old).unwrap().list()[0].turn, 0);
        let mut continued = copy.clone();
        assert!(continued.include_pending(0));
        assert_eq!(continued.list()[0].turn, 0);
        assert_eq!(copy.list()[0].turn, 1);
        assert!(copy.handles()[0].ends_with(".csv"));
        assert!(!copy.handles()[0].contains("one"));
        assert!(copy.by_handle("one.csv").is_none());
        assert!(files.add(source("f12345678.csv"), true, 1).is_err());
        files.add(source("edited.csv"), true, 2).unwrap();
        assert_eq!(
            files.by_handle("edited.csv").unwrap().info.handle,
            files.handles()[1]
        );
    }
}
