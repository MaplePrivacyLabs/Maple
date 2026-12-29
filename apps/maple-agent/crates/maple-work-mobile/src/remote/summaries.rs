//! Optional, host-authored activity labels. One foreground visit owns its
//! work. Leaving the task drops the jobs, including on suspend or reconnect.
//! Nothing here can select a computer, start a turn or decide delivery.
use super::{Link, Page, Snapshot};
use crate::tasks::{self, LiveRow, StoredRow, TaskDetail, TimelineItem};
use maple_work_remote::client::Client;
use serde_json::Value;
use std::{
    future::pending,
    sync::{Arc, Weak},
};
use tokio::task::JoinSet;

// Match the desktop's last-page and concurrency limits. Watch the latest
// turn only, so opening an old thread can't backfill a whole conversation.
const TAIL: usize = 40;
const SLOTS: usize = 3;

#[cfg(test)]
mod tests;

struct Host {
    account: String,
    client: Weak<Client>,
    from_input: bool,
}

#[derive(Default)]
pub struct Summaries {
    host: Option<Host>,
    visit: Option<Visit>,
}

struct Visit {
    task: String,
    store: String,
    epoch: i64,
    sequence: u64,
    rows: Vec<Label>,
    jobs: JoinSet<Completion>,
}

enum Completion {
    Saved,
    Label {
        token: u64,
        text: Option<String>,
        provisional: bool,
    },
}

#[derive(Default)]
struct Label {
    token: u64,
    live: Option<LiveRow>,
    stored: Option<StoredRow>,
    pending: bool,
    early: bool,
    final_attempt: bool,
    save: bool,
    text: Option<String>,
}

impl Label {
    // Presentation IDs can repeat. Follow the live occurrence through
    // its commit, then use the assigned row in this exact task and epoch.
    fn matches(&self, item: &TimelineItem) -> bool {
        match (&self.stored, &item.persisted) {
            (Some(a), Some(b)) => {
                a.task_id == b.task_id && a.rows_epoch == b.rows_epoch && a.row_seq == b.row_seq
            }
            _ => self.live.is_some() && self.live == item.live,
        }
    }

    fn bind(&mut self, item: &TimelineItem) {
        if self.live.is_none() {
            self.live.clone_from(&item.live);
        }
        if self.stored.is_none() {
            self.stored.clone_from(&item.persisted);
        }
    }

    fn finish(&mut self, text: Option<String>, provisional: bool) {
        self.pending = false;
        if let Some(text) = text
            .as_deref()
            .and_then(|s| s.lines().next())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.text = Some(text.chars().take(100).collect());
            self.save = !provisional;
        }
    }

    fn prepare(
        &mut self,
        account: &str,
        task: &str,
        item: &TimelineItem,
        streaming: bool,
        from_input: bool,
    ) -> Option<(tasks::Request<Option<String>>, bool)> {
        if self.pending || self.final_attempt {
            return None;
        }
        let thought = matches!(item.item_type.as_str(), "thinking" | "reasoning");
        let provisional = thought && streaming;
        let request = if thought {
            if provisional && self.early {
                return None;
            }
            let text = item.text.as_deref()?.trim();
            let minimum = if provisional { 300 } else { 200 };
            text.chars().nth(minimum - 1)?;
            tasks::summarize_thinking(account, task, text)
        } else {
            if !from_input && item.status.as_deref() != Some("completed") {
                return None;
            }
            let input = item
                .input
                .as_ref()
                .filter(|v| !v.is_null() && v.get("todos").is_none())?;
            if item
                .output
                .as_ref()
                .and_then(|v| v.get("structuredContent"))
                .is_some_and(|v| v.get("mapleExternalAgent").is_some())
            {
                return None;
            }
            let output = if from_input {
                None
            } else {
                Some(output_text(item.output.as_ref()?)?)
            };
            let name = item.title.as_deref().unwrap_or(&item.item_type);
            // Skip large tool inputs. A local caption is still available.
            if name.len() > 256 || serde_json::to_vec(input).ok()?.len() > 16 * 1024 {
                self.final_attempt = true;
                return None;
            }
            tasks::summarize_tool(account, task, name, input, output)
        };
        self.pending = true;
        self.early |= provisional;
        self.final_attempt = !provisional;
        Some((request, provisional))
    }
}

fn output_text(output: &Value) -> Option<&str> {
    output
        .as_str()
        .or_else(|| {
            ["text", "stdout", "stderr", "output"]
                .iter()
                .find_map(|k| output[*k].as_str())
        })
        .or_else(|| {
            output["content"]
                .as_array()?
                .iter()
                .find_map(|v| v["text"].as_str())
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

impl Summaries {
    pub(super) fn new(link: &Link) -> Self {
        Self {
            host: Some(Host {
                client: Arc::downgrade(&link.client.transport()),
                account: link.account.clone(),
                from_input: link
                    .peer
                    .as_ref()
                    .is_some_and(|peer| peer.supports_tool_summary_start()),
            }),
            visit: None,
        }
    }

    pub(crate) fn update(&mut self, view: Option<&mut Snapshot>) {
        let Some(host) = &self.host else { return };
        let Some(view) = view.filter(|v| v.chat().is_some()) else {
            self.visit = None;
            return;
        };
        let active = view.run().is_some();
        let Page::Chat(detail) = &mut view.page else {
            return;
        };
        let Some(store) = detail
            .store_incarnation
            .as_deref()
            .filter(|s| !s.is_empty())
        else {
            self.visit = None;
            return;
        };
        if self.visit.as_ref().is_some_and(|v| {
            v.task != detail.session.id || v.store != store || v.epoch != detail.rows_epoch
        }) {
            self.visit = None;
        }
        let visit = self.visit.get_or_insert_with(|| Visit {
            task: detail.session.id.clone(),
            store: store.into(),
            epoch: detail.rows_epoch,
            sequence: 0,
            rows: Vec::new(),
            jobs: JoinSet::new(),
        });
        visit.update(host, detail, active);
    }

    pub(crate) async fn changed(&mut self) {
        let Some(visit) = self.visit.as_mut().filter(|v| !v.jobs.is_empty()) else {
            return pending().await;
        };
        if let Some(Ok(Completion::Label {
            token,
            text,
            provisional,
        })) = visit.jobs.join_next().await
            && let Some(label) = visit.rows.iter_mut().find(|l| l.token == token)
        {
            label.finish(text, provisional);
        }
    }
}

impl Visit {
    fn update(&mut self, host: &Host, detail: &mut Arc<TaskDetail>, active: bool) {
        let end = detail.timeline.len();
        let last = end.saturating_sub(TAIL);
        let start = detail.timeline[last..]
            .iter()
            .rposition(|i| i.item_type == "message" && i.role.as_deref() == Some("user"))
            .map_or(last, |i| last + i + 1);
        self.rows
            .retain(|label| detail.timeline[start..].iter().any(|i| label.matches(i)));
        for index in (start..end).rev() {
            let item = &detail.timeline[index];
            if !matches!(
                item.item_type.as_str(),
                "thinking" | "reasoning" | "tool" | "toolCall"
            ) || item.live.is_none() && item.persisted.is_none()
                || item
                    .persisted
                    .as_ref()
                    .is_some_and(|r| r.task_id != self.task || r.rows_epoch != self.epoch)
                || detail.stored_summary(item).is_some()
            {
                continue;
            }
            let label = if let Some(pos) = self.rows.iter().position(|l| l.matches(item)) {
                &mut self.rows[pos]
            } else {
                if item.summary.is_some() {
                    continue;
                }
                self.sequence += 1;
                self.rows.push(Label {
                    token: self.sequence,
                    ..Default::default()
                });
                self.rows.last_mut().unwrap()
            };
            label.bind(item);
            if self.jobs.len() < SLOTS
                && let Some(client) = host.client.upgrade()
            {
                if label.save
                    && let (Some(row), Some(text)) = (item.persisted.as_ref(), &label.text)
                {
                    label.save = false;
                    let save = tasks::store_summary(&host.account, row, text);
                    self.jobs.spawn(async move {
                        let _ = client.request(save).await;
                        Completion::Saved
                    });
                } else if let Some((request, provisional)) = label.prepare(
                    &host.account,
                    &self.task,
                    item,
                    active && index + 1 == end,
                    host.from_input,
                ) {
                    let token = label.token;
                    self.jobs.spawn(async move {
                        let text = client.request(request).await.ok().flatten();
                        Completion::Label {
                            token,
                            text,
                            provisional,
                        }
                    });
                }
            }
            if label.text.is_some() && item.summary != label.text {
                Arc::make_mut(detail).timeline[index]
                    .summary
                    .clone_from(&label.text);
            }
        }
    }
}
