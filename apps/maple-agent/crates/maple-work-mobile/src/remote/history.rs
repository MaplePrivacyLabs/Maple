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

    pub(crate) fn finish(self, page: tasks::HistoryPage) -> Result<History, Issue> {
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

/// A full output belongs to the current sheet. Closing it cancels the
/// transfer without delaying an approval or Stop on the account worker.
pub struct Expansion {
    pub row: tasks::StoredRow,
    pub reader: Arc<OutputReader>,
    worker: tokio::task::JoinHandle<()>,
}
impl Drop for Expansion {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

#[derive(uniffi::Object)]
pub struct OutputReader(tokio::sync::Mutex<tokio::sync::mpsc::Receiver<tasks::TimelineItem>>);

#[uniffi::export]
impl OutputReader {
    pub async fn read(&self) -> Option<crate::application::ToolReport> {
        let item = self.0.lock().await.recv().await?;
        Some(crate::application::ToolReport::from(&item))
    }
}

impl Expansion {
    pub(super) fn start(
        client: Arc<maple_work_remote::client::Client>,
        account: String,
        row: tasks::StoredRow,
    ) -> Self {
        let (send, receive) = tokio::sync::mpsc::channel(1);
        let target = row.clone();
        let worker = tokio::spawn(async move {
            if let Ok(item) = tasks::full_row(&client, &account, &target).await {
                let _ = send.send(item).await;
            }
        });
        Self {
            row,
            worker,
            reader: Arc::new(OutputReader(tokio::sync::Mutex::new(receive))),
        }
    }
}
