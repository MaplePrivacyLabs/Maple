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
