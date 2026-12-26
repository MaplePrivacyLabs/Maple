//! Device-only organization, scoped to the verified account. This lives in
//! its own Keychain item. It is never serialized with credentials, authority,
//! the pending-send ledger, or a remote request.
use super::{Issue, Item, Storage};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_BYTES: usize = 128 * 1024;

/// Device-only layout key. It cannot be a remote endpoint ID.
#[cfg(any(target_os = "ios", test))]
pub(crate) const PHONE: &str = "this-iphone";

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Layout {
    pub store: String,
    pub pins: Vec<String>,
    pub projects: Vec<String>,
    pub tasks: Vec<String>,
    pub collapsed: Vec<String>,
    pub manual: bool,
    pub drafts: BTreeMap<String, Zeroizing<String>>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Preferences {
    names: BTreeMap<String, String>,
    layouts: BTreeMap<String, Layout>,
    #[serde(skip_serializing_if = "Option::is_none")]
    focus: Option<Focus>,
}

/// Navigation hints only. Always intersect these with current pairings
/// and host state before reopening anything after process death.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Focus {
    pub host: String,
    pub store: String,
    pub task: Option<String>,
}

#[derive(Default)]
pub(crate) struct Library {
    data: Preferences,
    item: Option<Arc<dyn Item>>,
    exists: bool,
    pub unsaved: bool,
}

impl Library {
    pub fn focus(&self) -> Option<&Focus> {
        self.data.focus.as_ref()
    }

    pub fn remember(&mut self, focus: Option<Focus>) {
        if self.data.focus != focus {
            self.data.focus = focus;
            self.flush();
        }
    }

    /// The global focus now belongs to Computers. Keep the phone's last
    /// page in its own layout so a process restart on a Mac task does not
    /// lose it. Reuse the per-destination task order with just one entry
    /// (empty for history). Older clients reject new preference fields.
    #[cfg(any(target_os = "ios", test))]
    pub fn leave_phone(&mut self) {
        if let Some(page) = self.data.focus.take_if(|f| f.host == PHONE) {
            self.change(PHONE, &page.store, |layout| {
                layout.tasks = page.task.into_iter().collect();
            });
        }
    }

    pub fn load(profile: crate::Profile, user: Uuid) -> Self {
        let result = Storage::open(profile)
            .and_then(|storage| storage.library_item(user))
            .and_then(Self::read);
        result.unwrap_or_else(|_| Self {
            unsaved: true,
            ..Default::default()
        })
    }

    fn read(item: Arc<dyn Item>) -> Result<Self, Issue> {
        let raw = item.read()?;
        let data = match raw.as_deref() {
            None => Preferences::default(),
            Some(bytes) if bytes.len() <= MAX_BYTES => {
                serde_json::from_slice(bytes).map_err(|_| Issue::Storage)?
            }
            _ => return Err(Issue::Storage),
        };
        Ok(Self {
            data,
            item: Some(item),
            exists: raw.is_some(),
            unsaved: false,
        })
    }

    fn write(&mut self) -> Result<(), Issue> {
        let item = self.item.as_ref().ok_or(Issue::Storage)?;
        let mut bytes = Zeroizing::new(vec![0; MAX_BYTES]);
        let mut out = bytes.as_mut_slice();
        serde_json::to_writer(&mut out, &self.data).map_err(|_| Issue::Storage)?;
        let n = MAX_BYTES - out.len();
        if self.exists {
            item.update(&bytes[..n])?
        } else {
            item.add(&bytes[..n])?;
            self.exists = true;
        }
        Ok(())
    }

    pub fn flush(&mut self) {
        // Keep a locked or malformed record intact. A local save failure
        // cannot change a host action or disable signing out.
        self.unsaved = self.write().is_err();
    }

    pub fn nickname(&self, host: &str) -> Option<&str> {
        self.data.names.get(host).map(String::as_str)
    }

    pub fn name(&mut self, host: &str, value: &str) {
        if value.is_empty() {
            self.data.names.remove(host);
        } else {
            self.data.names.insert(host.to_owned(), value.to_owned());
        }
        self.flush()
    }

    pub fn clear_drafts(&mut self) {
        self.data.focus = None;
        #[cfg(any(target_os = "ios", test))]
        self.data.layouts.remove(PHONE);
        for layout in self.data.layouts.values_mut() {
            layout.drafts.clear();
        }
        self.flush();
    }

    pub fn forget(&mut self, host: &str) {
        if self.focus().is_some_and(|f| f.host == host) {
            self.data.focus = None;
        }
        self.data.names.remove(host);
        self.data.layouts.remove(host);
        self.flush()
    }

    pub fn layout(&self, host: &str, store: &str) -> Option<&Layout> {
        self.data
            .layouts
            .get(host)
            .filter(|r| !store.is_empty() && r.store == store)
    }

    pub fn change(&mut self, host: &str, store: &str, update: impl FnOnce(&mut Layout)) {
        if store.is_empty() {
            return;
        }
        let layout = self.data.layouts.entry(host.to_owned()).or_default();
        if layout.store != store {
            *layout = Layout {
                store: store.to_owned(),
                ..Layout::default()
            };
        }
        update(layout);
        self.flush();
    }

    pub fn draft(&mut self, host: &str, store: &str, task: &str, text: &str) {
        let saved = self
            .layout(host, store)
            .and_then(|l| l.drafts.get(task))
            .map(|s| s.as_str())
            .unwrap_or_default();
        if text == saved {
            return;
        }
        self.change(host, store, |layout| {
            if text.is_empty() {
                layout.drafts.remove(task);
            } else {
                layout
                    .drafts
                    .insert(task.to_owned(), Zeroizing::new(text.to_owned()));
            }
        })
    }
}

impl Storage {
    #[cfg(any(target_os = "ios", target_os = "android"))]
    fn library_item(&self, user: Uuid) -> Result<Arc<dyn Item>, Issue> {
        Ok(Arc::new(super::keychain::Keychain::library(
            self.profile,
            self.installation,
            user,
        )))
    }
    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    fn library_item(&self, _: Uuid) -> Result<Arc<dyn Item>, Issue> {
        Err(Issue::Configuration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_organization_and_text_survive_only_their_own_host_and_store() {
        let (_, item) = super::super::tests::slot();
        let mut local = Library::read(item.clone()).unwrap();
        local.name("a", "Server");
        local.change("a", "store", |l| l.pins.push("task".into()));
        local.draft("a", "store", "task", "Do not send");
        assert!(!local.unsaved);
        let mut next = Library::read(item.clone()).unwrap();
        assert!(next.layout("b", "store").is_none() && next.layout("a", "restored").is_none());
        assert_eq!(next.nickname("a"), Some("Server"));
        let layout = next.layout("a", "store").unwrap();
        assert_eq!(layout.pins, ["task"]);
        assert_eq!(layout.drafts["task"].as_str(), "Do not send");
        next.draft("a", "store", "task", "");
        assert!(
            Library::read(item.clone())
                .unwrap()
                .layout("a", "store")
                .unwrap()
                .drafts
                .is_empty()
        );
        next.change("a", "replacement", |l| l.manual = true);
        assert!(next.layout("a", "replacement").unwrap().pins.is_empty());
        next.forget("a");
        let forgotten = Library::read(item).unwrap();
        assert!(
            forgotten.nickname("a").is_none() && forgotten.layout("a", "replacement").is_none()
        );
    }
    #[test]
    fn navigation_survives_process_death_without_surviving_forget_or_sign_out() {
        let (_, item) = super::super::tests::slot();
        let mut library = Library::read(item.clone()).unwrap();
        library.name("a", "Desktop");
        for forget in [false, true] {
            library.remember(Some(Focus {
                host: "a".into(),
                store: "store".into(),
                task: Some("task".into()),
            }));
            let mut reopened = Library::read(item.clone()).unwrap();
            let at = reopened.focus().unwrap();
            assert_eq!(
                (at.host.as_str(), at.store.as_str(), at.task.as_deref()),
                ("a", "store", Some("task"))
            );
            if forget {
                reopened.forget("b");
                assert!(reopened.focus().is_some());
                reopened.forget("a");
            } else {
                reopened.clear_drafts();
            }
            library = Library::read(item.clone()).unwrap();
            assert!(library.focus().is_none());
        }
    }

    #[test]
    fn parking_a_phone_chat_keeps_the_desktop_focus_and_both_drafts_until_sign_out() {
        let (_, item) = super::super::tests::slot();
        let mut library = Library::read(item.clone()).unwrap();
        library.remember(Some(Focus {
            host: PHONE.into(),
            store: "chats".into(),
            task: Some("chat".into()),
        }));
        library.draft(PHONE, "chats", "chat", "phone text");
        library.leave_phone();
        assert!(library.focus().is_none());
        library.remember(Some(Focus {
            host: "mac".into(),
            store: "store".into(),
            task: Some("task".into()),
        }));
        library.draft("mac", "store", "task", "computer text");
        let mut opened = Library::read(item.clone()).unwrap();
        assert_eq!(opened.focus().unwrap().host, "mac");
        assert_eq!(
            opened.layout("mac", "store").unwrap().drafts["task"].as_str(),
            "computer text"
        );
        let phone = opened.layout(PHONE, "chats").unwrap();
        assert_eq!(phone.tasks, ["chat"]);
        assert_eq!(phone.drafts["chat"].as_str(), "phone text");
        opened.clear_drafts();
        let signed_out = Library::read(item).unwrap();
        assert!(signed_out.focus().is_none());
        assert!(signed_out.layout(PHONE, "chats").is_none());
        assert!(signed_out.layout("mac", "store").unwrap().drafts.is_empty());
    }

    #[test]
    fn oversized_draft_never_overwrites_device_state() {
        let (_, item) = super::super::tests::slot();
        let mut local = Library::read(item.clone()).unwrap();
        local.name("host", "Desktop");
        local.draft("host", "store", "task", &"a".repeat(MAX_BYTES));
        assert!(local.unsaved);
        assert_eq!(
            Library::read(item).unwrap().nickname("host"),
            Some("Desktop")
        );
        local.draft("host", "store", "task", "");
        assert!(!local.unsaved);
    }
}
