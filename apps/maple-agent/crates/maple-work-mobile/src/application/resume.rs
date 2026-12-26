//! Warm foreground transitions preserve the renderer's current navigation
//! path and row identities, never the session or a command capability.
use super::{Driver, Issue, Ordering, Publication, Reply, Request, Stage, stream};
use crate::remote::{Drafts, History};
use std::time::Duration;
use uuid::Uuid;

pub(super) struct Resume {
    owner: Uuid,
    endpoint: Option<String>,
    history: Option<Box<History>>,
    draft: Option<PickerDraft>,
}

struct PickerDraft {
    key: (String, String, String),
    epoch: i64,
    scope: u64,
}

impl Driver {
    fn picker_draft(&self) -> Option<PickerDraft> {
        let state = self.model.snapshot.as_ref()?;
        Some(PickerDraft {
            key: Drafts::key(&self.model.selected.as_ref()?.endpoint, state)?,
            epoch: state.chat()?.rows_epoch,
            scope: self.model.draft_scope(),
        })
    }

    pub(super) fn freeze_presentation(&mut self) {
        self.ticket.store(0, Ordering::Release);
        let Some(owner) = self.model.signed_in_as else {
            self.resume = None;
            return;
        };
        // A quick app switch can interrupt any part of a previous resume.
        if self.resume.is_some()
            || !matches!(
                self.model.stage,
                Stage::Computers | Stage::Projects | Stage::Conversation
            )
        {
            return;
        }
        let mut page = self.model.state(true);
        page.ticket = 0;
        page.resuming = true;
        page.panel = None;
        page.connected.clear();
        if let Some(user) = &mut page.account {
            user.services = None;
        }
        // Keep only this bounded projection in the existing frame channel.
        // Unlike the live model it has no SDK, streams or attachment readers.
        Publication::publish(&self.out, Some(page), self.model.rows());
        self.resume = Some(Resume {
            owner,
            endpoint: self
                .model
                .selected
                .as_ref()
                .map(|host| host.endpoint.clone()),
            history: self.model.history.take(),
            draft: self.picker_draft(),
        });
    }

    pub(super) fn hold_presentation(&mut self, busy: bool) -> bool {
        let Some(resume) = self.resume.take() else {
            return false;
        };
        if self.model.signed_in_as == Some(resume.owner) {
            if busy || self.model.retry_at.is_some() {
                self.resume = Some(resume);
                return true;
            }
            if let Some(before) = resume.draft
                && let Some(now) = self.picker_draft()
                && now.key == before.key
                && now.epoch == before.epoch
            {
                // Keep UIKit / Activity result handlers for the same draft.
                // Never accept the prior editor as an action capability.
                self.model.resumed_draft = Some((self.model.editor, before.scope));
            }
            // A history cursor is only good on the original host, store,
            // task and row epoch. Compaction returns us to the live page.
            if self.model.selected.as_ref().map(|host| &host.endpoint) == resume.endpoint.as_ref()
                && let Some(page) = resume.history
                && self
                    .model
                    .snapshot
                    .as_ref()
                    .is_some_and(|view| page.is_current(view))
            {
                self.model.history = Some(page);
            }
        }
        false
    }

    pub(super) async fn request_with_resume(
        &mut self,
        mut request: Request,
        stream: &mut stream::Stream,
    ) -> Option<Reply> {
        // Radios can take a moment to return after wake. Only retry
        // transient verification and directory reads. Joining already has
        // bounded backoff, and writes must never be replayed here.
        for delay in [1, 2] {
            if self.resume.is_none() || !matches!(request, Request::Restore | Request::Discover) {
                break;
            }
            let result = self.request(request, stream).await?;
            request = match result {
                Reply::Blocked(Issue::Unavailable) => Request::Restore,
                Reply::Computers(Err(Issue::Unavailable)) => Request::Discover,
                other => return Some(other),
            };
            tokio::select! {
                biased;
                _ = self.lifecycle.changed() => return None,
                _ = tokio::time::sleep(Duration::from_secs(delay)) => {}
            }
        }
        self.request(request, stream).await
    }
}
