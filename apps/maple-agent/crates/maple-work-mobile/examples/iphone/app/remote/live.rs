use super::*;
use gpui::FollowMode;
use maple_work_mobile::{Change, Feed, remote::Paint};

use gpui::SharedString;
use maple_work_mobile::tasks::{TaskDetail, TimelineItem};
use maple_work_ui::ios::Label;

// Keep native elements and shaped-text keys stable between paints. An update
// can target an earlier tool call while another row streams at the tail.
#[derive(Clone)]
pub(super) struct Row {
    pub(super) label: Label,
    pub(super) text: SharedString,
    revision: u64,
    updated: Option<i64>,
}

impl Row {
    pub(super) fn new(item: &TimelineItem, window: &Window) -> Self {
        Self {
            label: Label::text(window),
            text: item.text.clone().unwrap_or_default().into(),
            revision: item.revision,
            updated: item.persisted.as_ref().map(|r| r.update_seq),
        }
    }
}

fn same_occurrence(a: &TimelineItem, b: &TimelineItem) -> bool {
    match (&a.persisted, &b.persisted) {
        (Some(first), Some(second)) => {
            first.task_id == second.task_id
                && first.rows_epoch == second.rows_epoch
                && first.row_seq == second.row_seq
        }
        _ => a.live.is_some() && a.live == b.live,
    }
}

fn sync_rows(
    list: &ListState,
    rows: &mut Rc<Vec<Row>>,
    chat: &TaskDetail,
    window: &Window,
    snapshot: bool,
) {
    let rows = Rc::make_mut(rows);
    let count = chat.timeline.len();
    let old = list.item_count();
    if old != count {
        list.splice(old.min(count)..old, count.saturating_sub(old));
    }
    rows.truncate(count);
    for (index, item) in chat.timeline.iter().enumerate() {
        let Some(row) = rows.get_mut(index) else {
            rows.push(Row::new(item, window));
            continue;
        };
        let updated = item.persisted.as_ref().map(|r| r.update_seq);
        if snapshot || row.revision != item.revision || row.updated != updated || item.revision == 0
        {
            if row.text.as_ref() != item.text.as_deref().unwrap_or_default() {
                row.text = item.text.clone().unwrap_or_default().into();
            }
            row.revision = item.revision;
            row.updated = updated;
            list.remeasure_items(index..index + 1);
        }
    }
}

impl Remote {
    pub(super) fn update_list(&mut self, state: &Snapshot, switched: bool, window: &Window) {
        let Some(detail) = state.chat() else {
            self.rows = Rc::default();
            self.list.reset(0);
            return;
        };
        let count = detail.timeline.len();
        let old = self.list.item_count();
        let previous = self.snapshot.as_ref().and_then(Snapshot::chat);
        if switched
            || previous.is_none_or(|p| {
                p.rows_epoch != detail.rows_epoch || p.store_incarnation != detail.store_incarnation
            })
        {
            self.rows = Rc::default();
            self.list.reset(count);
            self.list.set_follow_mode(FollowMode::Tail);
        } else if old < count
            && let Some(first) = previous.and_then(|p| p.timeline.first())
            && let Some(pos) = detail
                .timeline
                .iter()
                .position(|row| same_occurrence(row, first))
            && pos > 0
            && pos <= count - old
        {
            self.list.splice(0..0, pos);
            Rc::make_mut(&mut self.rows).splice(
                0..0,
                detail.timeline[..pos]
                    .iter()
                    .map(|item| Row::new(item, window)),
            );
        }
        sync_rows(&self.list, &mut self.rows, detail, window, true);
    }

    pub(super) fn listen(
        &mut self,
        id: LinkId,
        mut feed: Feed,
        window: &mut Window,
        cx: &mut Context<Work>,
    ) {
        self.feed = Some(cx.spawn_in(window, async move |this, cx| {
            while let Some(first) = feed.next().await {
                // Drain while waiting for the frame. Sleeping on the first
                // token would overflow an eight-event feed at just 80 Hz.
                let timer = cx.background_executor().timer(Duration::from_millis(64));
                tokio::pin!(timer);
                let mut batch = vec![first];
                while batch.len() < 128 {
                    tokio::select! {
                        biased;
                        _ = &mut timer => break,
                        change = feed.next() => match change {
                            Some(change) => batch.push(change),
                            None => break,
                        }
                    }
                }
                if this
                    .update_in(cx, |this, window, cx| this.observe(id, batch, window, cx))
                    .ok()
                    != Some(true)
                {
                    return;
                }
            }
            let _ = this.update_in(cx, |this, window, cx| {
                if this.remote.as_ref().and_then(|remote| remote.link) == Some(id) {
                    this.lost(Problem::Offline.into(), window, cx);
                }
            });
        }));
        self.heartbeat = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                if this
                    .update_in(cx, |this, window, cx| {
                        if this.remote.as_ref().and_then(|r| r.link) != Some(id) {
                            return false;
                        }
                        if window.is_window_active() {
                            this.refresh_remote(window, cx);
                        }
                        true
                    })
                    .ok()
                    != Some(true)
                {
                    return;
                }
            }
        }));
    }
}

impl Work {
    fn observe(
        &mut self,
        id: LinkId,
        batch: Vec<Change>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(remote) = self.remote.as_mut().filter(|r| r.link == Some(id)) else {
            return false;
        };
        if remote.busy != Wait::Idle {
            remote.dirty = true;
            return true;
        }
        let Some(state) = remote.snapshot.as_mut() else {
            return false;
        };
        match state.fold(batch) {
            Paint::Unchanged => {}
            Paint::Timeline => {
                if let Some(chat) = state.chat() {
                    sync_rows(&remote.list, &mut remote.rows, chat, window, false);
                }
                cx.notify();
            }
            Paint::Refresh => self.refresh_remote(window, cx),
        }
        true
    }

    pub(in super::super) fn refresh_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        if remote.link.is_none() {
            return;
        }
        if remote.busy != Wait::Idle {
            remote.dirty = true;
            return;
        }
        self.perform(Operation::Refresh, window, cx);
    }

    pub(super) fn lost(&mut self, issue: Issue, window: &mut Window, cx: &mut Context<Self>) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        self.generation += 1;
        // Drop the waiter too. A mutation may have reached the host before
        // close. Only a new read and a receipt lookup can resolve that.
        self.task = None;
        remote.reset_link();
        remote.pane = Pane::Lost;
        remote.issue = Some(issue);
        if remote.peer.state != PairState::New
            && remote.attempts < 3
            && matches!(issue, Issue::Remote(Problem::Offline) | Issue::Unavailable)
        {
            let delay = Duration::from_secs(2 << remote.attempts);
            remote.attempts += 1;
            let generation = self.generation;
            remote.reconnect = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(delay).await;
                let _ = this.update_in(cx, |this, window, cx| {
                    if this.generation == generation
                        && this
                            .remote
                            .as_ref()
                            .is_some_and(|r| matches!(r.pane, Pane::Lost))
                    {
                        this.join(None, window, cx);
                    }
                });
            }));
        }
        cx.notify();
    }
}
