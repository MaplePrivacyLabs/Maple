//! Fold the high-frequency part of the event feed locally. Never infer an
//! authority change, task settings, approvals or successful delivery from it.
//! Those come from a fresh, host-authored snapshot.
use super::{Details, Page, Snapshot};
use crate::{
    Change,
    tasks::{Event, RunEvent, TaskDetail, TimelineChange},
};
use std::{collections::BTreeMap, sync::Arc};
use zeroize::Zeroizing;

/// One in-memory cache per verified UI session. Only ordinary, unsent text
/// belongs here. A review answer and a pairing code never become a draft.
#[derive(Default)]
pub struct Drafts(BTreeMap<(String, String, String), Zeroizing<String>>);

impl Drafts {
    pub(crate) fn key(host: &str, view: &Snapshot) -> Option<(String, String, String)> {
        let chat = view.chat()?;
        let store = chat
            .store_incarnation
            .as_deref()
            .filter(|v| !v.is_empty())?;
        Some((host.to_owned(), store.to_owned(), chat.session.id.clone()))
    }
    pub fn save(&mut self, host: &str, view: &Snapshot, text: String) {
        let text = Zeroizing::new(text);
        if let Some(key) = Self::key(host, view) {
            if text.is_empty() {
                self.0.remove(&key);
            } else {
                self.0.insert(key, text);
            }
        }
    }

    pub fn take(&mut self, host: &str, view: &Snapshot) -> Option<Zeroizing<String>> {
        self.0.remove(&Self::key(host, view)?)
    }

    pub fn remove(&mut self, host: &str, store: &str, task: &str) {
        self.0
            .remove(&(host.to_owned(), store.to_owned(), task.to_owned()));
    }

    pub fn forget(&mut self, host: &str) {
        self.0.retain(|(key, _, _), _| key != host);
    }
}

#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub enum Paint {
    #[default]
    Unchanged,
    Timeline,
    Refresh,
}

impl Details {
    /// A different model can be previewed without changing the task. An
    /// effort change to the active model must not overwrite that preview.
    pub fn is_current(&self, previous: &Snapshot, next: &Snapshot, preview: Option<&str>) -> bool {
        let Some((old, now)) = previous.chat().zip(next.chat()) else {
            return false;
        };
        let model = now.session.model.as_deref();
        self.task == old.session.id
            && self.task == now.session.id
            && old.store_incarnation == now.store_incarnation
            && old.session.model == now.session.model
            && self.model.as_deref() == preview.or(model)
            && (preview.is_some()
                || old.session.thinking_level == now.session.thinking_level
                || self.thinking.as_ref().map(|state| &state.current)
                    == now.session.thinking_level.as_ref())
    }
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

    /// A host permission can name just a path. Only supplement it with a
    /// complete write from the exact running parent call. Model call IDs
    /// alone can repeat, including within a single turn.
    pub fn proposed_write(&self, request: &str) -> Option<&str> {
        let Event::Question {
            request_id,
            questions,
            ..
        } = self.question()?
        else {
            return None;
        };
        let [question] = questions.as_slice() else {
            return None;
        };
        let prompt = question.permission.as_ref()?;
        let chat = self.chat()?;
        if request_id != request
            || request.is_empty()
            || question.id != "permission"
            || prompt.subagent.is_some()
            || !prompt.has_reviewable_action()
            || prompt.tool != "write"
            || prompt.reason != "changesProject"
            || chat.live_has_more
        {
            return None;
        }
        let call = prompt.call_id.as_deref().filter(|id| !id.is_empty())?;
        let run = self.run().filter(|id| !id.is_empty())?;
        let mut candidates = chat.timeline.iter().filter(|item| {
            item.item_type == "tool"
                && item.call_id.as_deref() == Some(call)
                && item.live.as_ref().is_some_and(|live| live.run_id == run)
        });
        let item = candidates.next()?;
        if candidates.next().is_some()
            || item.truncated.is_some()
            || item.status.as_deref() != Some("running")
        {
            return None;
        }
        let label = item.label.as_ref()?;
        if label.get("kind")?.as_str()? != "tool" || label.get("name")?.as_str()? != prompt.tool {
            return None;
        }
        let input = item.input.as_ref()?.as_object()?;
        if input.len() != 2 || input.get("path")?.as_str()? != prompt.action {
            return None;
        }
        // Keep a review card bounded. Never present a prefix as a complete file.
        let text = input.get("content")?.as_str()?;
        if text.len() > 16 * 1024 {
            return None;
        }
        // Directional formatting can make displayed code read in a different
        // order. Fall back to the action summary instead of altering the text.
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '\n' | '\t' => {}
                '\r' if chars.peek() == Some(&'\n') => {}
                '\u{061c}'
                | '\u{200e}'
                | '\u{200f}'
                | '\u{202a}'..='\u{202e}'
                | '\u{2066}'..='\u{2069}' => return None,
                _ if c.is_control() => return None,
                _ => {}
            }
        }
        Some(text)
    }

    pub fn run(&self) -> Option<&str> {
        self.navigation
            .runtime_status
            .active_runs
            .get(self.task()?)
            .map(String::as_str)
    }

    /// A mode picker or confirmation applies to precisely the snapshot the
    /// user reviewed. A refresh must not silently rebase a decision.
    pub fn same_settings(&self, next: &Self) -> bool {
        self.chat().zip(next.chat()).is_some_and(|(a, b)| {
            a.session.id == b.session.id
                && a.store_incarnation.is_some()
                && a.store_incarnation == b.store_incarnation
                && a.session.config_revision.is_some()
                && a.session.config_revision == b.session.config_revision
                && a.session.permission_mode == b.session.permission_mode
        })
    }

    /// Subagent activity can continue after the parent turn ends. The next
    /// start or finish triggers a fresh host snapshot, even on a different run.
    pub(crate) fn observe_agents(&mut self, changes: &[Change]) -> bool {
        let mut updated = false;
        for change in changes {
            if let Change::Event(event) = change
                && let Event::Run {
                    session_id,
                    event: RunEvent::SubagentActivity { id, tool },
                    ..
                } = event.as_ref()
                && self.task() == Some(session_id)
                && let Some(child) = self
                    .children
                    .as_mut()
                    .and_then(|children| children.iter_mut().find(|child| child.id == *id))
            {
                child.activity = Some(tool.clone());
                updated = true;
            }
        }
        updated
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
                // Activity handles the rest of this host. Don't reload a
                // conversation (and disable its controls) for an unrelated turn.
                Event::Question { session_id, .. }
                    if self.task().is_some_and(|id| id != session_id) => {}
                // A resolution has no task ID. Re-read host authority even
                // if this client never saw the corresponding question.
                Event::QuestionResolved { .. } => return Paint::Refresh,
                Event::RuntimeStatus(status)
                    if self.task().map_or_else(
                        || status.active_runs == self.navigation.runtime_status.active_runs,
                        |id| {
                            status.active_runs.get(id)
                                == self.navigation.runtime_status.active_runs.get(id)
                        },
                    ) && status.compacting_sessions.is_empty()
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
