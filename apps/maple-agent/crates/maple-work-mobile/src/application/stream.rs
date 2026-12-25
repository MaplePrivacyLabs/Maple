//! The host can stream a turn before it finishes answering the controller.
//! Keep draining the bounded feed even while a request holds the command
//! ticket. Only the frequency of rendering is limited, never reception.
use super::{Change, Model, Paint, Publication, Publisher, Reply, model::PanelState};
use crate::{
    remote::{Page, Update},
    tasks::{Event, RunEvent, TaskDetail, TimelineChange},
};
use std::{sync::Arc, time::Duration};
use tokio::time::Instant;

const FRAME: Duration = Duration::from_millis(16);

#[derive(Default)]
pub(super) struct Stream {
    next: Option<Instant>,
    rows: bool,
    metadata: bool,
    // Only needed while waiting on a host read. The projection itself
    // holds the latest rows, not a second queue of growing replacements.
    advanced: bool,
    unversioned: bool,
    refresh: bool,
    gap: bool,
}

impl Stream {
    /// Once a gap is reported we cannot apply another append until
    /// the recovery read has installed a fresh, revisioned baseline.
    pub fn needs_baseline(&self) -> bool {
        self.gap
    }

    pub fn due(&self) -> Option<Instant> {
        (self.rows || self.metadata).then(|| self.next.unwrap_or_else(Instant::now))
    }

    pub fn publish(&mut self, model: &Model, out: &Publisher, busy: bool) {
        let state = self.metadata.then(|| model.state(busy));
        Publication::publish(out, state, model.rows());
        self.next = Some(Instant::now() + FRAME);
        self.rows = false;
        self.metadata = false;
    }

    pub fn observe(&mut self, model: &mut Model, change: Change) {
        let Some(view) = model.snapshot.as_mut() else {
            return;
        };
        let changes = std::slice::from_ref(&change);
        if let Some(id) = view.task() {
            self.metadata |= model.side.apply(id, changes);
        }
        if self.gap {
            return;
        }
        self.metadata |= view.observe_agents(changes);
        let unversioned = matches!(&change, Change::Event(event) if matches!(event.as_ref(),
            Event::TimelineItem { item, .. }
            | Event::Run { event: RunEvent::TimelineItem(item) | RunEvent::Error(item), .. }
            if item.revision == 0
        ));
        // These notifications require the host's updated metadata but do
        // not invalidate a versioned transcript occurrence. A lost event,
        // question or history replacement still fences further changes.
        let metadata_only = matches!(&change, Change::Event(event) if matches!(event.as_ref(),
            Event::SessionUpdated { .. }
            | Event::Run { event: RunEvent::SessionUpdated(_) | RunEvent::Started
                | RunEvent::Finished(_) | RunEvent::QueueChanged(_)
                | RunEvent::SubagentStarted { .. } | RunEvent::SubagentFinished { .. }, .. }
        ) || matches!(event.as_ref(), Event::RuntimeStatus(status)
            if status.compacting_sessions.is_empty()
                && view.navigation.runtime_status.compacting_sessions.is_empty()
        ));
        match view.fold([change]) {
            Paint::Unchanged => {}
            Paint::Timeline => {
                self.advanced = true;
                self.unversioned |= unversioned;
                self.rows |= model.history.is_none();
                self.metadata |= matches!(model.panel, Some(PanelState::Tool(_)));
            }
            Paint::Refresh => {
                self.refresh = true;
                self.gap = !metadata_only;
            }
        }
    }

    pub fn refresh(&self) -> bool {
        self.refresh
    }

    /// OpenTask's snapshot can precede several more reads. Do not roll a
    /// displayed answer back to that earlier moment. Never merge settings,
    /// queues, permissions, receipts or any data from a different history.
    pub fn reconcile(&mut self, model: &Model, reply: &mut Reply) {
        if self.gap || !self.advanced {
            return;
        }
        let Some(live) = model.snapshot.as_ref().and_then(|s| s.chat()) else {
            return;
        };
        let Reply::Remote(Ok(update)) = reply else {
            return;
        };
        let Update::Viewed(snapshot) = update.as_mut() else {
            return;
        };
        let Page::Chat(host) = &mut snapshot.page else {
            return;
        };
        if live.session.id != host.session.id
            || live.store_incarnation.is_none()
            || live.store_incarnation != host.store_incarnation
            || live.rows_epoch != host.rows_epoch
        {
            return;
        }
        // Stored rows without a revision are valid but cannot be ordered
        // against a concurrent snapshot. Confirm them with a later read.
        self.refresh |= self.unversioned || !retain_newer_rows(live, Arc::make_mut(host));
    }
}

fn retain_newer_rows(live: &TaskDetail, host: &mut TaskDetail) -> bool {
    let fence = host.timeline_revision;
    for item in live.timeline.iter().filter(|i| i.revision > fence) {
        // A folded append already contains its prefix. Replay the full
        // value exactly once under the same occurrence/revision checks.
        let mut replacement = item.clone();
        replacement.merge = "replace".into();
        if host.apply_timeline_item(&live.session.id, replacement) == TimelineChange::Refresh {
            return false;
        }
    }
    true
}
