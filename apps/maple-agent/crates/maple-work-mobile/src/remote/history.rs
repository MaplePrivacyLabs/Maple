//! Read one bounded page at a time. Browsing old messages must never replace
//! a live snapshot, replay its queue, or rewind the current streaming message.
use super::{Issue, Problem, Snapshot, tasks};
use std::sync::Arc;

#[derive(Clone)]
pub struct HistoryRequest {
    pub(super) task: String,
    store: String,
    epoch: i64,
    pub(super) cursor: String,
    // Keep host cursors for the return trip, never a stack of transcript pages.
    newer: Vec<String>,
}

pub struct History {
    address: HistoryRequest,
    before: Option<String>,
    pub items: Arc<[tasks::TimelineItem]>,
}

impl HistoryRequest {
    pub fn first(view: &Snapshot) -> Option<Self> {
        let chat = view.chat()?;
        Some(Self {
            task: chat.session.id.clone(),
            store: chat.store_incarnation.clone().filter(|id| !id.is_empty())?,
            epoch: chat.rows_epoch,
            cursor: chat.before.clone()?,
            newer: Vec::new(),
        })
    }

    pub(super) fn matches(&self, task: &tasks::TaskDetail) -> bool {
        self.task == task.session.id
            && Some(&self.store) == task.store_incarnation.as_ref()
            && self.epoch == task.rows_epoch
    }

    pub(super) fn finish(self, page: tasks::HistoryPage) -> Result<History, Issue> {
        if page.rows_epoch != self.epoch
            || page.rows.iter().any(|row| row.rows_epoch != self.epoch)
            || page
                .rows
                .windows(2)
                .any(|pair| pair[0].row_seq >= pair[1].row_seq)
            || page.next.as_ref().is_some_and(|next| {
                next == &self.cursor || self.newer.contains(next) || page.rows.is_empty()
            })
        {
            return Err(Problem::Changed.into());
        }
        let items = page
            .rows
            .into_iter()
            .map(|row| row.into_item(&self.task))
            .collect();
        Ok(History {
            address: self,
            before: page.next,
            items,
        })
    }
}

impl History {
    pub fn is_current(&self, view: &Snapshot) -> bool {
        view.chat().is_some_and(|chat| self.address.matches(chat))
    }

    pub fn has_older(&self) -> bool {
        self.before.is_some()
    }

    pub fn has_newer(&self) -> bool {
        !self.address.newer.is_empty()
    }

    pub fn older(&self) -> Option<HistoryRequest> {
        let mut address = self.address.clone();
        address
            .newer
            .push(std::mem::replace(&mut address.cursor, self.before.clone()?));
        Some(address)
    }

    pub fn newer(&self) -> Option<HistoryRequest> {
        let mut address = self.address.clone();
        address.cursor = address.newer.pop()?;
        Some(address)
    }
}
