//! File selections belong to one draft. A task with the same name or ID on
//! another host, or in a replacement store, cannot inherit the selection.
use crate::{
    remote::{
        Drafts, Snapshot,
        files::{FileReference, Transfer},
    },
    tasks::{
        TimelineItem,
        files::{valid_id, valid_leaf},
    },
};
use pulldown_cmark::{Event, Parser, Tag};
use std::{collections::BTreeMap, sync::Arc};
use tokio::sync::Notify;

#[derive(Default)]
pub(super) struct Transfers {
    pub active: Vec<Transfer>,
    pub notify: Arc<Notify>,
    saved: BTreeMap<(String, String, String), Vec<Transfer>>,
}

impl Transfers {
    pub fn save(&mut self, host: &str, state: &Snapshot) {
        let items = std::mem::take(&mut self.active);
        if !items.is_empty()
            && let Some(key) = Drafts::key(host, state)
        {
            self.saved.insert(key, items);
        }
    }
    pub fn restore(&mut self, host: &str, state: &Snapshot) {
        self.active = Drafts::key(host, state)
            .and_then(|key| self.saved.remove(&key))
            .unwrap_or_default();
    }
    pub fn forget(&mut self, host: &str) {
        self.saved.retain(|(key, _, _), _| key != host);
    }
    pub fn interrupt(&self) {
        for item in self.saved.values().flatten().chain(&self.active) {
            item.interrupt();
        }
    }
}

/// The host owns path resolution. Never prefetch a model-supplied link.
/// Recognize Markdown destinations, excluding network links, fragment-only
/// links, arbitrary URI schemes and links inside code spans or blocks.
fn local(link: &str) -> bool {
    if link.is_empty()
        || link.len() > 4096
        || link.starts_with('#')
        || link.starts_with("//")
        || link.chars().any(char::is_control)
    {
        return false;
    }
    let Some((scheme, rest)) = link.split_once(':') else {
        return true;
    };
    (scheme.eq_ignore_ascii_case("file") && rest.starts_with("//"))
        || (scheme.len() == 1
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && rest.starts_with(['/', '\\']))
}

pub(super) fn references(item: &TimelineItem) -> Vec<FileReference> {
    const LIMIT: usize = 32;
    let mut files = Vec::new();
    let mut pictures = Vec::new();
    for key in ["attachments", "markdownImages"] {
        let Some(entries) = item
            .input
            .as_ref()
            .and_then(|v| v.get(key))
            .and_then(|v| v.as_array())
        else {
            continue;
        };
        for entry in entries.iter().take(LIMIT) {
            let (Some(id), Some(name), Some(size), Some(mime)) = (
                entry["id"].as_str(),
                entry["name"].as_str(),
                entry["size"].as_u64(),
                entry["mimeType"].as_str(),
            ) else {
                continue;
            };
            if !valid_id(id) || !valid_leaf(name) || mime.len() > 128 || files.len() >= LIMIT {
                continue;
            }
            if let Some(src) = entry["source"].as_str() {
                pictures.push(src)
            }
            if !files.iter().any(|f: &FileReference| f.key == id) {
                files.push(FileReference {
                    key: id.into(),
                    name: name.into(),
                    size: Some(size),
                    mime: Some(mime.into()),
                });
            }
        }
    }
    if item.item_type != "message" || item.role.as_deref() != Some("assistant") {
        return files;
    }
    if let Some(text) = item.text.as_deref().filter(|s| s.contains('[')) {
        for event in Parser::new(text) {
            if files.len() >= LIMIT {
                break;
            }
            let Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. }) = event
            else {
                continue;
            };
            let link = dest_url.as_ref();
            if !local(link) || pictures.contains(&link) || files.iter().any(|f| f.key == link) {
                continue;
            }
            let name = link
                .rsplit(['/', '\\'])
                .next()
                .filter(|n| valid_leaf(n))
                .unwrap_or("File");
            files.push(FileReference {
                key: link.into(),
                name: name.into(),
                size: None,
                mime: None,
            });
        }
    }
    files
}

/// Attach selections to the question. If the assistant chose deliverables
/// with file links, keep other versions in Files. Fall back to cards for
/// replies with no file links. Derive this before folding the timeline.
/// Never use model-supplied paths as attachments on the phone.
pub(super) fn attach_phone_copies(
    rows: &mut [super::TranscriptRow],
    files: &[crate::documents::PhoneDocument],
    live: bool,
) {
    use super::RowKind;
    let active_turn = if live {
        rows.iter()
            .filter(|r| r.kind == RowKind::User && r.offset == 0)
            .count() as u32
    } else {
        0
    };
    let mut turn = 0;
    for group in rows.chunk_by_mut(|_, row| row.kind != RowKind::User || row.offset != 0) {
        if group[0].kind != RowKind::User {
            continue;
        }
        turn += 1;
        let mut copies = files
            .iter()
            .filter(|f| f.turn == turn && !f.pending)
            .peekable();
        if copies.peek().is_none() {
            continue;
        }
        let has_links = group
            .iter()
            .filter(|r| r.kind == RowKind::Assistant)
            .filter_map(|r| r.blocks.as_ref())
            .flatten()
            .flat_map(|b| &b.spans)
            .filter_map(|s| s.link.as_deref())
            .any(|link| link.starts_with("maple-file://chat/"));
        for file in copies {
            let row = if !file.generated {
                group
                    .iter_mut()
                    .find(|r| r.kind == RowKind::User && !r.more)
            } else {
                if has_links || turn == active_turn {
                    continue;
                }
                group
                    .iter_mut()
                    .rfind(|r| r.kind == RowKind::Assistant && !r.more)
            };
            if let Some(row) = row {
                row.files.push(FileReference {
                    key: file.id.clone(),
                    name: file.name.clone(),
                    size: Some(file.size),
                    mime: None,
                });
            }
        }
    }
}
