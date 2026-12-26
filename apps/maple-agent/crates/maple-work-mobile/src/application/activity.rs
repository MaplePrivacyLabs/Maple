//! Activity is navigation, never a source of task authority. A tap resolves
//! a current row on this account, then the host supplies a fresh task detail.
use std::{collections::BTreeMap, future::pending, time::Instant};

use super::{model::Model, view::*};
use crate::{
    Issue, Request,
    remote::{
        ActivityKind, Operation, PairState, Problem,
        activity::{Board, Inbox},
    },
};

#[derive(Clone, uniffi::Record)]
pub struct ActivityItem {
    pub id: u64,
    pub endpoint: String,
    pub task: String,
    pub title: String,
    pub kind: ActivityKind,
    pub unread: bool,
}

struct Record {
    store: Option<String>,
    key: String,
    item: ActivityItem,
    when: Instant,
}

#[derive(Default)]
pub(super) struct Activity {
    pub inbox: Option<Inbox>,
    serial: u64,
    records: BTreeMap<(String, String), Record>,
    pub connected: Vec<String>,
    #[cfg(any(target_os = "ios", test))]
    pub spaces: BTreeMap<String, (String, WorkspaceHost)>,
}

impl Activity {
    pub async fn changed(&mut self) {
        match self.inbox.as_mut() {
            Some(rx) => {
                if rx.changed().await.is_err() {
                    self.inbox = None
                }
            }
            None => pending().await,
        }
    }

    pub fn refresh(&mut self) {
        let current = self
            .inbox
            .as_mut()
            .map(|rx| rx.borrow_and_update().clone())
            .unwrap_or_default();
        self.update(current);
    }

    pub fn update(&mut self, board: Board) {
        let mut previous = std::mem::take(&mut self.records);
        self.connected = board.keys().cloned().collect();
        #[cfg(any(target_os = "ios", test))]
        self.spaces.retain(|host, (store, _)| {
            board.get(host).and_then(|s| s.store.as_ref()) == Some(store)
        });
        for (host, summary) in board {
            #[cfg(any(target_os = "ios", test))]
            if let Some(store) = summary.store.as_ref().filter(|s| !s.is_empty()) {
                // Ignore stale taps after a reconnect or a host database reset,
                // even if the computer, folder and task names look identical.
                let (_, space) = self.spaces.entry(host.clone()).or_insert_with(|| {
                    self.serial += 1;
                    (
                        store.clone(),
                        WorkspaceHost {
                            endpoint: host.clone(),
                            id: self.serial,
                            projects: Vec::new(),
                            drafts: Vec::new(),
                        },
                    )
                });
                space.projects = summary.projects;
            }
            for entry in summary.entries {
                let address = (host.clone(), entry.task.clone());
                let old = previous.remove(&address).filter(|record| {
                    record.store == summary.store
                        && record.key == entry.key
                        && record.item.kind == entry.kind
                });
                let (id, unread) = old.map_or_else(
                    || {
                        self.serial += 1;
                        (self.serial, entry.kind != ActivityKind::Working)
                    },
                    |record| (record.item.id, record.item.unread),
                );
                self.records.insert(
                    address,
                    Record {
                        store: summary.store.clone(),
                        key: entry.key,
                        when: entry.when,
                        item: ActivityItem {
                            id,
                            unread,
                            endpoint: host.clone(),
                            task: entry.task,
                            title: entry.title,
                            kind: entry.kind,
                        },
                    },
                );
            }
        }
    }

    pub fn read(&mut self, host: &str, task: &str) {
        if let Some(row) = self.records.get_mut(&(host.to_owned(), task.to_owned())) {
            row.item.unread = false;
        }
    }

    pub fn items(&self) -> Vec<ActivityItem> {
        let mut rows: Vec<_> = self
            .records
            .values()
            .filter(|record| {
                record.item.unread
                    || !matches!(
                        record.item.kind,
                        ActivityKind::Completed | ActivityKind::Failed
                    )
            })
            .collect();
        rows.sort_by_key(|record| (!record.item.unread, std::cmp::Reverse(record.when)));
        rows.into_iter().map(|record| record.item.clone()).collect()
    }
}

impl Model {
    pub fn read_visible(&mut self) {
        if self.history.is_none()
            && let Some(host) = &self.selected
            && let Some(task) = self.snapshot.as_ref().and_then(|s| s.task())
        {
            self.activity.read(&host.endpoint, task);
        }
    }

    pub fn jump(&mut self, id: u64) -> Result<Option<Request>, Issue> {
        let changed = Issue::Remote(Problem::Changed);
        let item = self
            .activity
            .items()
            .into_iter()
            .find(|row| row.id == id)
            .ok_or(changed)?;
        self.jump_to(item.endpoint, item.task)
    }
    pub(super) fn jump_to(
        &mut self,
        endpoint: String,
        task: String,
    ) -> Result<Option<Request>, Issue> {
        let changed = Issue::Remote(Problem::Changed);
        let computer = self
            .peers
            .iter()
            .find(|p| p.endpoint() == endpoint && p.state == PairState::Paired)
            .ok_or(changed)?;
        if self.link.is_some()
            && self
                .selected
                .as_ref()
                .is_some_and(|h| h.endpoint == endpoint)
        {
            if self.snapshot.as_ref().and_then(|s| s.task()) == Some(&task) {
                self.history = None;
                self.read_visible();
                return Ok(None);
            }
            return Ok(self.on_link(Operation::Open(task)));
        }
        let target = Peer::new(computer, &self.peers);
        self.detach();
        self.selected = Some(target);
        self.reopen = Some(task);
        self.attempts = 0;
        Ok(self.join(None))
    }
}
