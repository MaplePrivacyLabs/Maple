//! A tap and Pi's first durable user entry cannot be one disk transaction.
//! Keep the text in the account's existing draft store across that interval.
//! A saved draft never triggers a request, including after a process death.
use super::*;

const SENDING: &str = "submitting:";

impl Home {
    pub(super) fn save_submit(&self, library: &mut Library, old: &str, text: String) {
        let Some(s) = self.history.first() else {
            return;
        };
        let key = format!("{SENDING}{}:{}", s.users, s.id);
        library.change(HERE, LIBRARY, |layout| {
            layout.drafts.remove(old);
            layout.drafts.insert(key, Zeroizing::new(text));
        });
    }

    /// Compare counts rather than text. Sending the same message twice is
    /// intentional if and only if both user entries made it to the journal.
    pub(super) fn reconcile(&self, library: &mut Library) -> Option<String> {
        if self.active.is_some() {
            return None;
        }
        let drafts = &library.layout(HERE, LIBRARY)?.drafts;
        let key = drafts.keys().find(|k| k.starts_with(SENDING))?.clone();
        let (n, id) = key.strip_prefix(SENDING)?.split_once(':')?;
        let missing = self
            .history
            .iter()
            .any(|r| r.id == id && Some(r.users) == n.parse().ok());
        library.change(HERE, LIBRARY, |layout| {
            if let Some(original) = layout.drafts.remove(&key)
                && missing
            {
                layout.drafts.entry(id.to_owned()).or_insert(original);
            }
        });
        missing.then(|| id.into())
    }
}

impl Model {
    pub(super) fn recover_submit(&mut self) {
        let Some(home) = self.phone.mounted.as_ref() else {
            return;
        };
        if let Some(id) = home.reconcile(&mut self.library)
            && !self.phone.away
            && home.page().is_some_and(|page| page.id == id)
        {
            if self.text.is_empty()
                && let Some(text) = self
                    .library
                    .layout(HERE, LIBRARY)
                    .and_then(|l| l.drafts.get(&id))
            {
                self.text = text.clone();
                self.editor += 1;
            }
            self.issue = Some(Issue::Unavailable);
        }
    }
}

/// Android's document picker backgrounds Work. Preserve only the unsubmitted
/// copies and the picker identity in memory until this account is revalidated.
/// An existing chat reloads its encrypted copies. Neither path carries a
/// session, permission or provider URL. Idle Python state belongs to the chat.
pub(in crate::application) struct PhoneDraft {
    id: String,
    scope: u64,
    unsent: Option<crate::documents::Documents>,
}

impl Model {
    pub(in crate::application) fn freeze_phone_draft(&self) -> Option<PhoneDraft> {
        let Selection::Chat(page) = &self.phone.view()?.selection else {
            return None;
        };
        Some(PhoneDraft {
            id: page.id.clone(),
            scope: self.draft_scope(),
            unsent: page.title.is_empty().then(|| page.desk.documents()),
        })
    }

    pub(in crate::application) fn thaw_phone_draft(&mut self, draft: PhoneDraft) {
        if self.phone.away || self.stage != Stage::Conversation {
            return;
        }
        let Some(home) = self.phone.mounted.as_mut() else {
            return;
        };
        if let Selection::Chat(page) = &mut home.selection
            && page.id == draft.id
            && page.title.is_empty() == draft.unsent.is_some()
        {
            if let Some(files) = draft.unsent {
                page.desk = Arc::new(engine::Desk::new(files));
            }
            self.resumed_draft = Some((self.editor, draft.scope));
        }
    }
}
