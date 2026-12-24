//! Fold the high-frequency part of the event feed locally. Never infer an
//! authority change, task settings, approvals or successful delivery from it.
//! Those come from a fresh, host-authored snapshot.
use super::{Page, Snapshot};
use crate::{
    Change,
    tasks::{Event, RunEvent, TaskDetail, TimelineChange},
};
use std::sync::Arc;

#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub enum Paint {
    #[default]
    Unchanged,
    Timeline,
    Refresh,
}

impl Snapshot {
    pub fn chat(&self) -> Option<&Arc<TaskDetail>> {
        match &self.page {
            Page::Chat(chat) => Some(chat),
            _ => None,
        }
    }

    pub fn task(&self) -> Option<&str> {
        self.chat().map(|chat| chat.session.id.as_str())
    }

    pub fn question(&self) -> Option<&Event> {
        let task = self.task()?;
        self.navigation.pending_questions.iter().find(|event| {
            matches!(event,
            Event::Question{session_id,..} if session_id==task)
        })
    }

    pub fn run(&self) -> Option<&str> {
        self.navigation
            .runtime_status
            .active_runs
            .get(self.task()?)
            .map(String::as_str)
    }

    /// Call once per bounded batch. Stop applying deltas as soon as the
    /// projection becomes uncertain, until an authoritative read completes.
    pub fn fold(&mut self, changes: impl IntoIterator<Item = Change>) -> Paint {
        let mut paint = Paint::Unchanged;
        for change in changes {
            let Change::Event(event) = change else {
                return Paint::Refresh;
            };
            match *event {
                Event::TimelineItem {
                    session_id, item, ..
                }
                | Event::Run {
                    session_id,
                    event: RunEvent::TimelineItem(item) | RunEvent::Error(item),
                    ..
                } => {
                    if let Page::Chat(chat) = &mut self.page
                        && chat.session.id == session_id
                    {
                        match Arc::make_mut(chat).apply_timeline_item(&session_id, item) {
                            TimelineChange::Refresh => return Paint::Refresh,
                            TimelineChange::Applied => paint = Paint::Timeline,
                            TimelineChange::Ignored => {}
                        }
                    }
                }
                Event::Run {
                    event: RunEvent::SubagentActivity { .. },
                    ..
                }
                | Event::SideQuestion { .. } => {}
                Event::RuntimeStatus(status)
                    if status.active_runs == self.navigation.runtime_status.active_runs
                        && status.compacting_sessions.is_empty()
                        && self
                            .navigation
                            .runtime_status
                            .compacting_sessions
                            .is_empty() => {}
                Event::SessionUpdated { session_id, .. }
                | Event::Run { session_id, .. }
                | Event::HistoryReplaced { session_id, .. }
                | Event::ThinkingChanged { session_id, .. }
                    if self.task().is_some_and(|id| id != session_id) => {}
                _ => return Paint::Refresh,
            }
        }
        paint
    }
}
