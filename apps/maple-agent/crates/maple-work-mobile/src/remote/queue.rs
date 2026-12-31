//! Use the same queue hold as desktop. The focused connection owns it,
//! including while the phone waits for the first read under that hold.
use super::{ControllerStore, Issue, Link, Notice, Problem, Session, Update};
use crate::tasks::{self, QueueHold};
use std::{sync::Arc, time::Duration};

impl Link {
    pub(super) async fn release_edit(&mut self) -> Result<(), Issue> {
        if let Some(hold) = &self.hold {
            self.client.request(hold.end()).await?;
            self.hold = None;
        }
        Ok(())
    }

    pub(super) async fn start_edit(
        &mut self,
        store: &ControllerStore,
        task: &str,
        id: &str,
        revision: u64,
    ) -> Result<Update, Issue> {
        let chat = self.active(task)?;
        if self.hold.is_some()
            || chat.queue.revision != revision
            || store.uncertain(&self.host).is_some()
        {
            return Err(Problem::Changed.into());
        }
        let hold = QueueHold::new(&self.account, &chat, id).map_err(|_| Problem::Changed)?;
        let request = hold.begin();
        self.hold = Some(hold);
        let result = async {
            self.client.request(request).await?;
            // The item might have changed while the Edit tap was in flight.
            self.refresh(store, None).await
        }
        .await;
        if result.is_err() {
            let _ = self.release_edit().await;
        }
        result.map(Update::Viewed)
    }

    pub(super) async fn reconcile_edit(
        &mut self,
        notice: &mut Option<Notice>,
    ) -> Result<(), Issue> {
        let Some(hold) = &self.hold else {
            return Ok(());
        };
        let Some(chat) = &mut self.chat else {
            return self.release_edit().await;
        };
        if !hold.current(chat) {
            // A removal or promotion already released the message.
            if chat.queue.items.iter().any(|item| hold.matches(item)) {
                self.release_edit().await?;
            } else {
                self.hold = None;
            }
            notice.get_or_insert(Notice::Changed);
        } else if chat.queue_previews.iter().any(|id| id == hold.id()) {
            let full = self.client.request(hold.full()).await?;
            if !hold.matches(&full) {
                return Err(Problem::Changed.into());
            }
            let chat = Arc::make_mut(chat);
            let item = chat
                .queue
                .items
                .iter_mut()
                .find(|item| hold.matches(item))
                .ok_or(Problem::Changed)?;
            *item = full;
            chat.queue_previews.retain(|id| id != hold.id());
        }
        Ok(())
    }

    pub(super) fn verify_edit(&self, chat: &tasks::TaskDetail, id: &str) -> Result<(), Issue> {
        if self
            .hold
            .as_ref()
            .is_some_and(|hold| hold.id() == id && hold.current(chat))
        {
            Ok(())
        } else {
            Err(Problem::Changed.into())
        }
    }
}

impl super::Controller {
    pub(super) async fn detach(&mut self) {
        if let Some(link) = &mut self.link
            && link.hold.is_some()
        {
            // Don't block suspension or sign-out indefinitely on an unavailable
            // Mac. A disconnected controller must never replay an old edit.
            let _ = tokio::time::timeout(Duration::from_secs(1), link.release_edit()).await;
        }
        self.link = None;
    }
}

impl Session {
    pub(crate) async fn close_focus(&mut self) {
        if let Some(controller) = &mut self.remote {
            controller.detach().await;
        }
    }
}
