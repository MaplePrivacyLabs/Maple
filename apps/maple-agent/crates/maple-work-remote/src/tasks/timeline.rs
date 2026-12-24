//! Timeline occurrence identities survive the transition from live to stored.
//! The legacy presentation id alone is not unique. A snapshot's revision only
//! fences transcript rows, never queue, question or subscription state.
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Method, Request, TaskDetail, request};

pub fn history_before(account: &str, task: &str, cursor: &str) -> Request<HistoryPage> {
    request(
        Method::HistoryBefore,
        json!([account, {
            "task": task, "cursor": cursor, "limitRows": 100, "limitBytes": 524288
        }]),
    )
}

pub fn history_forward(account: &str, task: &str, cursor: Option<&str>) -> Request<HistoryPage> {
    request(
        Method::HistoryForward,
        json!([account, {
            "task": task, "cursor": cursor, "limitRows": 100, "limitBytes": 524288
        }]),
    )
}

pub fn read_row(account: &str, row: &StoredRow, offset: u64) -> Request<RowRange> {
    request(
        Method::ReadRow,
        json!([account, {
            "task": row.task_id, "rowsEpoch": row.rows_epoch, "rowSeq": row.row_seq,
            "updateSeq": row.update_seq, "offset": offset, "len": 262144
        }]),
    )
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RowRange {
    pub total: u64,
    pub update_seq: i64,
    pub data: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryPage {
    pub rows: Vec<TimelineRow>,
    pub next: Option<String>,
    pub rows_epoch: i64,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineRow {
    pub rows_epoch: i64,
    pub row_seq: i64,
    pub update_seq: i64,
    pub item: TimelineItem,
    pub summary: Option<String>,
    pub summary_truncated: Option<usize>,
}

impl TimelineRow {
    /// Like desktop's persisted_item, restore the envelope identity on older
    /// history rows before displaying them. Check the page's epoch first.
    pub fn into_item(mut self, task: &str) -> TimelineItem {
        self.item.persisted = Some(StoredRow {
            task_id: task.to_owned(),
            rows_epoch: self.rows_epoch,
            row_seq: self.row_seq,
            update_seq: self.update_seq,
        });
        self.item
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineItem {
    pub id: String,
    pub item_type: String,
    pub role: Option<String>,
    pub title: Option<String>,
    pub text: Option<String>,
    pub status: Option<String>,
    pub input: Option<Value>,
    pub output: Option<Value>,
    pub label: Option<Value>,
    pub call_id: Option<String>,
    pub created_ms: u64,
    pub merge: String,
    #[serde(default)]
    pub revision: u64,
    pub truncated: Option<usize>,
    pub persisted: Option<StoredRow>,
    pub live: Option<LiveRow>,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StoredRow {
    pub task_id: String,
    pub rows_epoch: i64,
    pub row_seq: i64,
    pub update_seq: i64,
}

#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LiveRow {
    pub run_id: String,
    pub occurrence: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimelineChange {
    Applied,
    Ignored,
    Refresh,
}

impl TaskDetail {
    /// Use only on the selected account, grant, connection and task generation,
    /// in event-stream order. After lag, overflow or replacement discard the
    /// partial view and request a fresh snapshot. Do not append old deltas to it.
    pub fn apply_timeline_item(&mut self, session_id: &str, item: TimelineItem) -> TimelineChange {
        use TimelineChange::*;
        if session_id != self.session.id {
            return Ignored;
        }
        if let Some(row) = &item.persisted
            && (row.task_id != session_id || row.rows_epoch != self.rows_epoch)
        {
            return Refresh;
        }
        if item.revision > 0 && item.revision <= self.timeline_revision {
            return Ignored;
        }
        if item.live.is_none() && item.persisted.is_none() {
            return Refresh;
        }
        let stored = item.persisted.as_ref().and_then(|identity| {
            self.timeline.iter().position(|row| {
                row.persisted.as_ref().is_some_and(|old| {
                    old.task_id == identity.task_id
                        && old.rows_epoch == identity.rows_epoch
                        && old.row_seq == identity.row_seq
                })
            })
        });
        let live = item.live.as_ref().and_then(|identity| {
            self.timeline
                .iter()
                .position(|row| row.live.as_ref() == Some(identity))
        });
        if stored.is_some() && live.is_some() && stored != live {
            return Refresh;
        }
        let append =
            item.merge == "append" && matches!(item.item_type.as_str(), "message" | "thinking");
        if append && (item.revision == 0 || item.text.is_none()) {
            return Refresh;
        }
        let Some(index) = stored.or(live) else {
            if self.live_has_more || self.timeline.len() >= 500 {
                return Refresh;
            }
            // A late commit for history outside this page must never appear at
            // the tail as if it were a new message.
            if let Some(new) = &item.persisted
                && self
                    .timeline
                    .iter()
                    .filter_map(|row| row.persisted.as_ref())
                    .any(|other| new.row_seq < other.row_seq)
            {
                return Refresh;
            }
            self.timeline.push(item);
            return Applied;
        };
        let old = &mut self.timeline[index];
        if (old.persisted.is_some() && item.persisted.is_some() && stored.is_none())
            || (old.live.is_some() && item.live.is_some() && live.is_none())
        {
            return Refresh;
        }
        if item.revision > 0 && old.revision >= item.revision {
            return Ignored;
        }
        if let (Some(previous), Some(new)) = (&old.persisted, &item.persisted)
            && previous.update_seq > new.update_seq
        {
            return Ignored;
        }
        if item.revision == 0 && old.revision > 0 {
            // Stored rows can have revision zero. Reopen to reconcile an
            // unversioned replacement against an already streamed occurrence.
            return Refresh;
        }
        if append {
            if old.truncated.is_some()
                || old.item_type != item.item_type
                || matches!((&old.role, &item.role), (Some(a), Some(b)) if a != b)
            {
                return Refresh;
            }
            old.text
                .get_or_insert_with(String::new)
                .push_str(item.text.as_deref().unwrap_or_default());
        } else {
            old.text = item.text.or_else(|| old.text.take());
            old.item_type = item.item_type;
            old.created_ms = item.created_ms;
            old.merge = item.merge;
            old.role = item.role.or_else(|| old.role.take());
            old.title = item.title.or_else(|| old.title.take());
            old.status = item.status.or_else(|| old.status.take());
            old.input = item.input.or_else(|| old.input.take());
            old.output = item.output.or_else(|| old.output.take());
        }
        old.id = item.id;
        old.revision = item.revision;
        old.truncated = item.truncated;
        old.persisted = item.persisted.or_else(|| old.persisted.take());
        old.live = item.live.or_else(|| old.live.take());
        old.call_id = item.call_id.or_else(|| old.call_id.take());
        old.label = item.label.or_else(|| old.label.take());
        Applied
    }
}
