//! One foreground Pi turn. The observer folds tokens into Work rows on the
//! producer side. A slow native renderer can miss paints, never a text delta.
use super::{Change, Page, engine};
use crate::{application::PhoneNotice, tasks::TimelineItem};
use maple_work_session::{
    AgentRunTerminal, AgentTimelineItem,
    timeline::{LiveTimeline, merge_into},
};
use pi_coding_agent::{AgentSessionEvent, session::SessionManager};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::Notify,
    task::JoinHandle,
    time::{Instant, sleep_until},
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// Only the desktop projector knows how to join streaming pieces. The
/// resulting rows use the same presentation protocol as a remote task.
pub(super) fn item(row: AgentTimelineItem) -> TimelineItem {
    TimelineItem {
        id: row.id,
        item_type: row.item_type,
        role: row.role,
        title: row.title,
        text: row.text,
        status: row.status,
        input: row.input,
        output: row.output,
        label: row.label.and_then(|v| serde_json::to_value(v).ok()),
        call_id: row.call_id,
        created_ms: row.created_ms.try_into().unwrap_or_default(),
        merge: row.merge,
        revision: row.revision,
        truncated: row.truncated,
        summary: None,
        persisted: None,
        live: None,
    }
}

#[derive(Default)]
struct Live {
    timeline: LiveTimeline,
    // Only the current turn. Never merge by a provider's call ID across turns.
    rows: Vec<AgentTimelineItem>,
    dirty: Option<usize>,
}

#[derive(Default)]
struct Bridge {
    state: Mutex<Live>,
    wake: Notify,
}

impl Bridge {
    fn observe(&self, event: &AgentSessionEvent) {
        let AgentSessionEvent::Agent(event) = event else {
            return;
        };
        let mut live = self.state.lock().unwrap_or_else(|e| e.into_inner());
        for mut row in live.timeline.rows(event) {
            if !engine::sanitize(&mut row) {
                continue;
            }
            let index = live
                .rows
                .iter()
                .position(|v| v.id == row.id)
                .unwrap_or(live.rows.len());
            live.dirty = Some(live.dirty.unwrap_or(index).min(index));
            merge_into(&mut live.rows, row);
        }
        if live.dirty.is_some() {
            self.wake.notify_one();
        }
    }
}

pub(in crate::application) struct End {
    pub(super) notice: Option<PhoneNotice>,
    pub(super) rows: Option<Vec<TimelineItem>>,
    pub(super) unsaved: Option<Box<engine::Chat>>,
}

impl End {
    fn failed() -> Self {
        Self {
            notice: Some(PhoneNotice::Failed),
            rows: None,
            unsaved: None,
        }
    }

    async fn close(chat: engine::Chat, notice: Option<PhoneNotice>) -> Self {
        let rows = Some(chat.rows().into_iter().map(item).collect());
        let unsaved = chat.close().await.err().map(Box::new);
        Self {
            notice,
            rows,
            unsaved,
        }
    }
}

pub(super) struct Turn {
    pub id: String,
    pub stop: CancellationToken,
    job: JoinHandle<End>,
    bridge: Arc<Bridge>,
    prefix: usize,
    due: Instant,
}

impl Turn {
    pub fn start(
        home: &super::Home,
        catalog: Arc<maple_sdk::ModelCatalogResponse>,
        manager: SessionManager,
        page: &Page,
        text: Option<Zeroizing<String>>,
    ) -> Self {
        let bridge = Arc::new(Bridge::default());
        let host = engine::Host {
            workspace: maple_work_python::Runtime::BUNDLED.then(|| engine::Workspace {
                desk: page.desk.clone(),
                turn: page.users() as u32 + u32::from(text.is_some()),
                chats: home.chats.clone(),
                id: page.id.clone(),
            }),
            client: home.client.clone(),
            catalog,
            lifetime: home.lifetime.clone(),
            authorized: home.authorized.clone(),
        };
        let events = bridge.clone();
        let stop = CancellationToken::new();
        let cancel = stop.clone();
        let model = page.model.clone();
        let job = tokio::spawn(async move {
            let Ok(mut chat) = host.open(manager, &model).await else {
                return End::failed();
            };
            let result = chat
                .submit(text.as_deref().map(String::as_str), &cancel, move |event| {
                    events.observe(event)
                })
                .await;
            let notice = match result {
                Ok(AgentRunTerminal::Completed) => None,
                Ok(AgentRunTerminal::Cancelled) => Some(PhoneNotice::Interrupted),
                Ok(AgentRunTerminal::Failed) | Err(_) => Some(PhoneNotice::Failed),
            };
            End::close(chat, notice).await
        });
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            stop,
            job,
            bridge,
            prefix: page.rows.len(),
            due: Instant::now(),
        }
    }

    pub fn retry(chat: engine::Chat, notice: Option<PhoneNotice>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            stop: CancellationToken::new(),
            job: tokio::spawn(End::close(chat, notice)),
            bridge: Arc::default(),
            prefix: 0,
            due: Instant::now(),
        }
    }

    pub fn paint(&mut self, page: &mut Page) {
        let mut live = self.bridge.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(index) = live.dirty.take() {
            page.rows.truncate(self.prefix + index);
            page.rows
                .extend(live.rows[index..].iter().cloned().map(item));
        }
        self.due = Instant::now() + Duration::from_millis(25);
    }

    /// Both waits are cancel-safe when the driver receives a tap or the
    /// app leaves the foreground.
    pub async fn change(&mut self) -> Change {
        tokio::select! {
            biased;
            result = &mut self.job => Change::Finished(result.unwrap_or_else(|_| End::failed())),
            _ = async {
                sleep_until(self.due).await;
                self.bridge.wake.notified().await;
            } => Change::Paint,
        }
    }

    pub async fn drain(&mut self) -> End {
        self.stop.cancel();
        (&mut self.job).await.unwrap_or_else(|_| End::failed())
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.stop.cancel();
        self.job.abort();
    }
}
