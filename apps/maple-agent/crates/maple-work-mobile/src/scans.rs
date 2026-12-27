//! Only a copy already admitted to this conversation can reach a native reader.
//! Native readers work in small batches. Keep a bounded cache with the open
//! desk, never a global PDF cache, an external path, or a second file on disk.
use crate::documents::Document;

#[cfg(test)]
mod tests;
use serde::Serialize;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use zeroize::Zeroizing;

const BATCH: u32 = 4;
const MAX_PAGES: u32 = 100;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_PAGE: usize = 512 * 1024;
const MAX_LINES: usize = 4096;

#[derive(uniffi::Record)]
pub struct ScanLine {
    /// Top-left origin. Y is the center line. Use consistent units per page.
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub text: String,
}

#[derive(uniffi::Record)]
pub struct ScannedPage {
    pub page: u32,
    pub page_count: u32,
    /// None when the OS has no native text API. pypdf can then supply it.
    pub native: Option<String>,
    /// False on a failed or incomplete scan, including oversized output.
    pub complete: bool,
    /// Structured Vision output or the observations for geometric grouping.
    pub transcript: String,
    pub tables: Vec<Vec<Vec<String>>>,
    pub lines: Vec<ScanLine>,
}

/// The callback only schedules work. A single-use reply lets the native
/// worker check for cancellation without blocking a Rust or UI thread.
/// UniFFI 0.32 async callback stubs are not Swift 6 concurrency-safe.
#[derive(uniffi::Object)]
pub struct ScanReply(Mutex<Option<tokio::sync::oneshot::Sender<Vec<ScannedPage>>>>);

#[uniffi::export]
impl ScanReply {
    pub fn cancelled(&self) -> bool {
        self.0.lock().map_or(true, |sender| {
            sender.as_ref().is_none_or(|tx| tx.is_closed())
        })
    }

    pub fn finish(&self, pages: Vec<ScannedPage>) {
        if let Ok(mut sender) = self.0.lock()
            && let Some(tx) = sender.take()
        {
            let _ = tx.send(pages);
        }
    }
}

#[uniffi::export(callback_interface)]
pub trait PhonePageReader: Send + Sync {
    /// One-based. Never return more than limit pages. No original file name,
    /// account, file URI, prompt or network client crosses this boundary.
    fn read_pdf(&self, data: Vec<u8>, first: u32, limit: u32, reply: Arc<ScanReply>);
}

static READER: OnceLock<Box<dyn PhonePageReader>> = OnceLock::new();

#[uniffi::export]
pub fn install_page_reader(reader: Box<dyn PhonePageReader>) {
    let _ = READER.set(reader);
}

pub(crate) fn reader() -> Option<&'static dyn PhonePageReader> {
    READER.get().map(Box::as_ref)
}

#[derive(Serialize)]
struct Page {
    page: u32,
    page_count: u32,
    native: Option<String>,
    complete: bool,
    ocr: String,
    tables: Vec<Vec<Vec<String>>>,
    table_source: &'static str,
}

impl From<ScannedPage> for Page {
    fn from(raw: ScannedPage) -> Self {
        let mut page = Page {
            page: raw.page,
            page_count: raw.page_count,
            native: raw.native,
            complete: raw.complete,
            ocr: raw.transcript,
            tables: raw.tables,
            table_source: "document",
        };
        if !raw.lines.is_empty() {
            page.table_source = "geometry";
            if raw.lines.len() > MAX_LINES {
                page.complete = false;
                return page;
            }
            let rows = rows(raw.lines);
            page.ocr = rows
                .iter()
                .map(|r| r.join("\t"))
                .collect::<Vec<_>>()
                .join("\n");
            // Layout candidates, never a claim about the meaning of a column.
            // Keep repeated rows and the original number and order of cells.
            for run in rows.split(|row| row.len() < 2) {
                if run.len() >= 2 {
                    page.tables.push(run.to_vec());
                }
            }
        }
        page
    }
}

fn rows(mut lines: Vec<ScanLine>) -> Vec<Vec<String>> {
    lines.retain(|l| {
        l.x.is_finite()
            && l.y.is_finite()
            && l.height.is_finite()
            && l.height > 0.0
            && !l.text.trim().is_empty()
    });
    if lines.is_empty() {
        return Vec::new();
    }
    let mut heights: Vec<_> = lines.iter().map(|l| l.height).collect();
    heights.sort_unstable_by(f32::total_cmp);
    let tolerance = 0.65 * heights[heights.len() / 2];
    lines.sort_by(|a, b| a.y.total_cmp(&b.y));
    let mut groups: Vec<Vec<ScanLine>> = Vec::new();
    let mut center = 0.0;
    for line in lines {
        if let Some(group) = groups.last_mut()
            && (line.y - center).abs() <= tolerance
        {
            center += (line.y - center) / (group.len() + 1) as f32;
            group.push(line);
        } else {
            center = line.y;
            groups.push(vec![line]);
        }
    }
    groups
        .into_iter()
        .map(|mut group| {
            group.sort_by(|a, b| a.x.total_cmp(&b.x));
            group.into_iter().map(|line| line.text).collect()
        })
        .collect()
}

#[derive(Clone)]
struct Entry {
    id: String,
    page: u32,
    count: u32,
    bytes: Arc<Zeroizing<Vec<u8>>>,
}

#[derive(Default)]
pub(crate) struct PageCache(Mutex<VecDeque<Entry>>);

type Error = &'static [u8];
const BAD_PAGE: Error = b"?Select a valid PDF page from 1 to 100.";
const TOO_LARGE: Error =
    b"!Too much PDF text. Read individual pages with maple.pdf_page(alias, page).";
const UNAVAILABLE: Error =
    b"!Page could not be read. Try one page or use pypdf on maple.read(alias).";
const STOPPED: Error = b"!Stopped.";

impl PageCache {
    fn get(&self, id: &str, page: u32) -> Option<Entry> {
        self.0
            .lock()
            .ok()?
            .iter()
            .find(|e| e.id == id && e.page == page)
            .cloned()
    }

    fn keep(&self, entry: Entry) {
        let Ok(mut entries) = self.0.lock() else {
            return;
        };
        let mut used: usize = entries.iter().map(|e| e.bytes.len()).sum();
        while entries.len() >= MAX_PAGES as usize || used + entry.bytes.len() > MAX_BYTES {
            let Some(old) = entries.pop_front() else {
                break;
            };
            used -= old.bytes.len();
        }
        entries.push_back(entry);
    }

    /// Empty selection reads all pages. Never return a prefix as a whole PDF.
    /// A native worker can disappear under memory pressure. Fall back to
    /// the existing layer or let the guest try pypdf on the admitted copy.
    /// Selection errors, budget limits and cancellation must stay errors.
    pub async fn read(
        &self,
        file: &Document,
        selection: Option<u32>,
        reader: &dyn PhonePageReader,
        active: impl Fn() -> bool,
    ) -> Result<Vec<u8>, Error> {
        if !file.info.handle.ends_with(".pdf")
            || selection.is_some_and(|p| !(1..=MAX_PAGES).contains(&p))
        {
            return Err(BAD_PAGE);
        }
        let mut cursor = selection.unwrap_or(1);
        let mut total = None;
        let mut result = b"+[".to_vec();
        let id = &file.info.id;
        while total.is_none_or(|n| cursor <= n) {
            if !active() {
                return Err(STOPPED);
            }
            let mut batch = Vec::new();
            if let Some(hit) = self.get(id, cursor) {
                batch.push(hit);
            } else {
                let limit = if selection.is_some() {
                    1
                } else {
                    let end = (cursor + BATCH).min(total.unwrap_or(MAX_PAGES) + 1);
                    (cursor + 1..end)
                        .find(|p| self.get(id, *p).is_some())
                        .unwrap_or(end)
                        - cursor
                };
                let (tx, rx) = tokio::sync::oneshot::channel();
                reader.read_pdf(
                    file.data.to_vec(),
                    cursor,
                    limit,
                    Arc::new(ScanReply(Mutex::new(Some(tx)))),
                );
                let raw = tokio::time::timeout(Duration::from_secs(45), rx).await;
                if !active() {
                    return Err(STOPPED);
                }
                let raw = raw.ok().and_then(Result::ok).unwrap_or_default();
                if raw.is_empty() {
                    let mut fallback = vec![b'+'];
                    fallback.extend_from_slice(&file.pages);
                    return Ok(fallback);
                }
                if raw.len() > limit as usize {
                    return Err(UNAVAILABLE);
                }
                let mut retained = Vec::new();
                let count = total.unwrap_or(raw[0].page_count);
                for (offset, page) in raw.into_iter().enumerate() {
                    if page.page_count != count {
                        return Err(UNAVAILABLE);
                    }
                    if page.page != cursor + offset as u32
                        || !(page.page..=MAX_PAGES).contains(&page.page_count)
                    {
                        return Err(BAD_PAGE);
                    }
                    let page = Page::from(page);
                    let bytes = serde_json::to_vec(&page).map_err(|_| UNAVAILABLE)?;
                    if bytes.len() > MAX_PAGE {
                        return Err(b"!Page contains too much text for the phone reader.");
                    }
                    let entry = Entry {
                        id: id.clone(),
                        page: page.page,
                        count: page.page_count,
                        bytes: Arc::new(Zeroizing::new(bytes)),
                    };
                    if page.complete {
                        retained.push(entry.clone());
                    }
                    batch.push(entry);
                }
                for entry in retained {
                    self.keep(entry);
                }
            }
            for entry in batch {
                if total.replace(entry.count).is_some_and(|n| n != entry.count) {
                    return Err(UNAVAILABLE);
                }
                if result.len() + entry.bytes.len() + 2 > MAX_BYTES {
                    return Err(TOO_LARGE);
                }
                if result.len() > 2 {
                    result.push(b',');
                }
                result.extend_from_slice(&entry.bytes);
                cursor += 1;
            }
            if selection.is_some() {
                break;
            }
        }
        result.push(b']');
        Ok(result)
    }
}
