//! A slow or suspended renderer retains at most one publication. Consecutive
//! readers get one contiguous splice. After a gap the next read is a reset.
use std::sync::Arc;
use tokio::sync::watch;

use super::view::WorkState;
use crate::tasks::TimelineItem;

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum RowKind {
    User,
    Assistant,
    Thinking,
    Tool,
    Notice,
    Error,
    Stopped,
    Cancelled,
}

impl RowKind {
    fn identify(item: &TimelineItem) -> Self {
        let label = |key: &str| item.label.as_ref()?.get(key)?.as_str();
        match item.item_type.as_str() {
            "message" if item.role.as_deref() == Some("user") => Self::User,
            "message" => Self::Assistant,
            "thinking" | "reasoning" => Self::Thinking,
            "tool" | "toolCall" => Self::Tool,
            "system" if label("kind") == Some("stopped") => Self::Stopped,
            "error" if label("name") == Some("cancelled") => Self::Cancelled,
            "error" => Self::Error,
            _ => Self::Notice,
        }
    }
}

#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct TranscriptRow {
    pub id: String,
    /// UTF-8 offset within this item. The stable view identity is (id, offset).
    pub offset: u64,
    pub more: bool,
    pub kind: RowKind,
    pub blocks: Option<Vec<super::RichBlock>>,
    pub expandable: bool,
    pub text: String,
    pub title: Option<String>,
    pub summary: Option<String>,
    pub status: Option<String>,
    pub shortened: bool,
    pub files: Vec<crate::remote::files::FileReference>,
}

impl TranscriptRow {
    pub(super) fn key(index: usize, item: &TimelineItem) -> String {
        // The legacy item ID can repeat for tool invocations.
        if let Some(live) = &item.live {
            format!("run:{}:{}", live.run_id, live.occurrence)
        } else if let Some(stored) = &item.persisted {
            format!("row:{}:{}", stored.rows_epoch, stored.row_seq)
        } else {
            format!("legacy:{index}:{}", item.id)
        }
    }
    fn project(rows: &mut Vec<Self>, index: usize, item: &TimelineItem, phone: bool) {
        let id = Self::key(index, item);
        let kind = RowKind::identify(item);
        let source = match kind {
            RowKind::Thinking | RowKind::Stopped | RowKind::Cancelled => "",
            // Details come from the original item on demand. Don't ship
            // invisible layout rows for thousands of lines of tool output.
            RowKind::Tool => super::text::first(item.text.as_deref().unwrap_or_default()),
            _ => item.text.as_deref().unwrap_or_default(),
        };
        let mut title = if kind == RowKind::Tool {
            // The same tool can be titled "Web Search: …" or "web_search".
            // Keep input-bearing titles for the explicit details sheet.
            match item
                .label
                .as_ref()
                .and_then(|label| label.get("name"))
                .and_then(|name| name.as_str())
            {
                name @ Some("web_search" | "open_url" | "open_urls" | "python") => name,
                _ => super::report::tool_title(item),
            }
        } else {
            item.title.as_deref().or(item.role.as_deref())
        };
        let mut status = item.status.as_deref();
        let start = rows.len();
        let mut remaining = source;
        loop {
            let piece = super::text::first(remaining);
            let offset = (source.len() - remaining.len()) as u64;
            remaining = &remaining[piece.len()..];
            let more = !remaining.is_empty();
            rows.push(Self {
                id: id.clone(),
                offset,
                more,
                kind,
                blocks: None,
                expandable: !more && item.truncated.is_some() && item.persisted.is_some(),
                text: piece.to_owned(),
                // One heading per source. Links can refer to text in an
                // earlier piece, so resolve those just once on the full item.
                summary: (start == rows.len() && matches!(kind, RowKind::Tool | RowKind::Thinking))
                    .then(|| {
                        item.summary
                            .as_deref()
                            .map(|s| s.chars().take(300).collect())
                    })
                    .flatten(),
                title: title.take().map(str::to_owned),
                status: status.take().map(str::to_owned),
                shortened: !more && item.truncated.is_some(),
                files: if more || phone {
                    Vec::new()
                } else {
                    super::files::references(item)
                },
            });
            if !more {
                break;
            }
        }
        if kind == RowKind::Assistant {
            super::markdown::project(source, &mut rows[start..], phone);
        }
    }
}

#[derive(uniffi::Record)]
pub struct RowPatch {
    pub reset: bool,
    pub start: u32,
    pub remove: u32,
    pub insert: Vec<TranscriptRow>,
}

#[derive(uniffi::Record)]
pub struct WorkFrame {
    pub sequence: u64,
    pub state: Option<WorkState>,
    pub rows: Option<RowPatch>,
}

pub(super) struct Publication {
    sequence: u64,
    state: Arc<WorkState>,
    state_changed: bool,
    rows: Vec<TranscriptRow>,
    edit: Option<(usize, usize, usize)>,
}

pub(super) type Receiver = watch::Receiver<Option<Arc<Publication>>>;
pub(super) type Publisher = watch::Sender<Option<Arc<Publication>>>;

pub(super) async fn next(mut receiver: Receiver, after: u64) -> Option<WorkFrame> {
    let latest = receiver
        .wait_for(|page| page.as_ref().is_some_and(|v| v.sequence != after))
        .await
        .ok()?
        .clone()?;
    Some(latest.frame(after))
}

impl Publication {
    pub fn editor(&self) -> Option<u64> {
        self.state
            .chat
            .as_ref()
            .filter(|_| !self.state.resuming)
            .map(|chat| chat.editor)
    }

    pub fn publish(tx: &Publisher, state: Option<WorkState>, items: &[TimelineItem]) {
        let last = tx.borrow().clone();
        let view = state
            .as_ref()
            .or_else(|| last.as_ref().map(|p| p.state.as_ref()));
        let phone = view.and_then(|v| v.phone.as_ref());
        let mut rows = Vec::with_capacity(items.len());
        for (index, item) in items
            .iter()
            .enumerate()
            // The Mac can report both the provider cancellation and the
            // user's stop. Collapse only an adjacent, explicitly labeled
            // pair. Keep standalone cancellations and every other error.
            .filter(|(i, item)| {
                RowKind::identify(item) != RowKind::Cancelled
                    || items.get(i + 1).map(RowKind::identify) != Some(RowKind::Stopped)
            })
        {
            TranscriptRow::project(&mut rows, index, item, phone.is_some());
        }
        if let Some(phone) = phone.filter(|p| !p.documents.is_empty()) {
            let live = view
                .and_then(|v| v.chat.as_ref())
                .is_some_and(|c| c.run.is_some());
            super::files::attach_phone_copies(&mut rows, &phone.documents, live);
        }
        let previous = last.as_ref().map(|p| &p.rows[..]).unwrap_or_default();
        let start = previous
            .iter()
            .zip(&rows)
            .take_while(|(a, b)| a == b)
            .count();
        let tail = previous[start..]
            .iter()
            .rev()
            .zip(rows[start..].iter().rev())
            .take_while(|(a, b)| a == b)
            .count();
        let remove = previous.len() - start - tail;
        let end = rows.len() - tail;
        let edit = (remove != 0 || end != start).then_some((start, remove, end));
        if edit.is_none() && state.is_none() {
            return;
        }
        let state_changed = state.is_some();
        let state = match (state, &last) {
            (Some(state), _) => Arc::new(state),
            (None, Some(last)) => last.state.clone(),
            (None, None) => return,
        };
        tx.send_replace(Some(Arc::new(Self {
            sequence: last.map_or(1, |v| v.sequence + 1),
            state,
            state_changed,
            rows,
            edit,
        })));
    }

    fn frame(&self, after: u64) -> WorkFrame {
        let reset = after == 0 || after.checked_add(1) != Some(self.sequence);
        let rows = if reset {
            Some(RowPatch {
                reset,
                start: 0,
                remove: 0,
                insert: self.rows.clone(),
            })
        } else {
            self.edit.map(|(start, remove, end)| RowPatch {
                reset,
                start: start as u32,
                remove: remove as u32,
                insert: self.rows[start..end].to_vec(),
            })
        };
        WorkFrame {
            sequence: self.sequence,
            state: (reset || self.state_changed).then(|| (*self.state).clone()),
            rows,
        }
    }
}
