//! A device is an execution destination, never an Iroh peer. Only a verified
//! foreground account can mount its library. Swift sees ordinary Work
//! transcripts and sends typed actions to the same application driver.
mod actions;
mod drafts;
pub(super) use drafts::PhoneDraft;
mod engine;
mod presentation;
mod scratchpads;
#[cfg(test)]
mod tests;
mod turn;
mod workspaces;

use super::{model::Model, view::*};
use crate::{
    Issue, Request,
    remote::Problem,
    services::AccountServices,
    storage::{
        chats::{Chats, Summary},
        library::{Focus, Library, PHONE as HERE},
    },
    tasks::TimelineItem,
};
use maple_sdk::ModelCatalogResponse;
use maple_work_session::provider::selectable_catalog_models;
use pi_coding_agent::session::SessionManager;
use std::{future::pending, sync::Arc, time::Duration};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use turn::{End, Turn};
use zeroize::Zeroizing;

const LIBRARY: &str = "chats-v1";
const NEW: &str = "compose";
const CHANGED: Issue = Issue::Remote(Problem::Changed);

#[derive(Default)]
pub(super) struct Device {
    mounted: Option<Box<Home>>,
    // The device survives suspension, but is replaced on sign-out/account
    // change. Only a verified mount can obtain a matching chat instance.
    scratchpads: scratchpads::Scratchpads,
    away: bool,
    all_chats: bool,
    directory: workspaces::Discovery,
    pub(in crate::application) shortcut: Option<workspaces::Shortcut>,
}

struct Home {
    chats: Chats,
    history: Vec<Summary>,
    selection: Selection,
    // The new-chat editor has no journal yet. Keep its picked files in
    // this account's memory while another workspace is in front.
    composition: Option<Page>,
    // Exactly one local turn, retained when browsing older conversations or
    // attached to a remote machine. Parked interpreters have no worker.
    active: Option<Active>,
    client: Arc<dyn engine::Client>,
    authorized: Arc<dyn Fn() -> bool + Send + Sync>,
    lifetime: CancellationToken,
    loading: Option<JoinHandle<Option<Arc<ModelCatalogResponse>>>>,
    catalog: Option<Arc<ModelCatalogResponse>>,
    models: Vec<String>,
}

enum Selection {
    History,
    Chat(Page),
    Active,
}

struct Page {
    desk: Arc<engine::Desk>,
    id: String,
    title: String,
    model: String,
    rows: Vec<TimelineItem>,
    notice: Option<PhoneNotice>,
}

struct Active {
    page: Page,
    turn: Option<Turn>,
    // Retain the only in-memory copy during a recoverable disk failure.
    unsaved: Option<Box<engine::Chat>>,
    outcome: Option<PhoneNotice>,
}

impl Page {
    fn fresh(id: String) -> Self {
        Self {
            id,
            desk: Arc::default(),
            title: String::new(),
            model: String::new(),
            rows: vec![],
            notice: None,
        }
    }

    fn draft_key(&self) -> &str {
        if self.title.is_empty() { NEW } else { &self.id }
    }

    fn users(&self) -> usize {
        self.rows
            .iter()
            .filter(|r| r.role.as_deref() == Some("user"))
            .count()
    }
}

impl Home {
    fn mount(service: &Arc<AccountServices>) -> Result<Box<Self>, Issue> {
        let (client, rotation) = service.phone_lease().ok_or(Issue::Expired)?;
        let chats = rotation.phone_chats()?;
        let service = service.clone();
        let authorized = Arc::new(move || service.phone_lease().is_some());
        Ok(Box::new(Self::new(chats, client, authorized)?))
    }

    fn new(
        chats: Chats,
        client: Arc<dyn engine::Client>,
        authorized: Arc<dyn Fn() -> bool + Send + Sync>,
    ) -> Result<Self, Issue> {
        Ok(Self {
            history: chats.list()?,
            chats,
            client,
            authorized,
            selection: Selection::History,
            composition: None,
            active: None,
            lifetime: CancellationToken::new(),
            catalog: None,
            models: vec![],
            loading: None,
        })
    }

    fn load(&mut self, services: Arc<AccountServices>) {
        if self.loading.is_none() {
            self.loading = Some(tokio::spawn(async move { services.model_catalog().await }));
        }
    }

    fn loaded(&mut self, catalog: Option<Arc<ModelCatalogResponse>>) {
        self.loading = None;
        self.models = catalog
            .as_ref()
            .map(|c| selectable_catalog_models(c))
            .unwrap_or_default();
        self.catalog = catalog.filter(|_| !self.models.is_empty());
        self.select_default();
    }

    fn select_default(&mut self) {
        if let Selection::Chat(page) = &mut self.selection
            && let Some(catalog) = &self.catalog
            && !self.models.contains(&page.model)
        {
            let previous = self.history.first().map(|item| item.model.as_str());
            page.model = engine::default_model(catalog, previous);
        }
    }

    fn page(&self) -> Option<&Page> {
        match &self.selection {
            Selection::History => None,
            Selection::Active => self.active.as_ref().map(|work| &work.page),
            Selection::Chat(page) => Some(page),
        }
    }

    fn read(&self, id: &str) -> Result<Selection, Issue> {
        if self.active.as_ref().is_some_and(|work| work.page.id == id) {
            return Ok(Selection::Active);
        }
        let saved = self
            .history
            .iter()
            .find(|row| row.id == id)
            .ok_or(CHANGED)?;
        let manager = self.chats.open(id)?;
        let rows = engine::rows(&manager).into_iter().map(turn::item).collect();
        let mut page = Page {
            desk: Arc::new(engine::Desk::new(self.chats.documents(id)?)),
            id: saved.id.clone(),
            title: saved.title.clone(),
            model: saved.model.clone(),
            rows,
            notice: None,
        };
        if saved.interrupted && page.users() != 0 {
            page.notice = Some(PhoneNotice::Interrupted);
        }
        Ok(Selection::Chat(page))
    }

    fn remember(&self, library: &mut Library) {
        let task = self.page().map(|page| {
            if page.title.is_empty() {
                format!("{NEW}:{}", page.id)
            } else {
                page.id.clone()
            }
        });
        library.remember(Some(Focus {
            host: HERE.into(),
            store: LIBRARY.into(),
            task,
        }));
    }

    fn restore(&mut self, library: &Library) -> Result<(), Issue> {
        // Prefer the active destination. After a cold launch on a Mac,
        // use the page we left on the phone, even if another chat is newer.
        let page = match library
            .focus()
            .filter(|f| f.host == HERE && f.store == LIBRARY)
        {
            Some(focus) => focus.task.as_deref(),
            None => match library.layout(HERE, LIBRARY) {
                Some(layout) => layout.tasks.first().map(String::as_str),
                None => {
                    self.selection = Selection::Chat(Page::fresh(SessionManager::new_id()));
                    self.select_default();
                    return Ok(());
                }
            },
        };
        self.selection = match page {
            None => Selection::History,
            Some(key) => {
                let composing = key.strip_prefix("compose:");
                let id = composing.unwrap_or(key);
                if self.history.iter().any(|s| s.id == id) {
                    self.read(id)?
                } else if composing.is_some() {
                    Selection::Chat(Page::fresh(id.into()))
                } else {
                    Selection::History
                }
            }
        };
        self.select_default();
        Ok(())
    }

    fn update_history(&mut self, id: &str) -> Result<(), Issue> {
        let summary = self.chats.summary(id)?;
        self.history.retain(|entry| entry.id != id);
        self.history.insert(0, summary);
        Ok(())
    }

    fn finish(&mut self, end: End) {
        let Some(work) = self.active.as_mut() else {
            return;
        };
        if let Some(mut turn) = work.turn.take() {
            turn.paint(&mut work.page);
        }
        if let Some(rows) = end.rows {
            work.page.rows = rows;
        }
        work.unsaved = end.unsaved;
        work.outcome = end.notice;
        self.commit()
    }

    fn commit(&mut self) {
        let Some(work) = self.active.as_mut() else {
            return;
        };
        let page = &mut work.page;
        // A user entry and its interrupted bit commit together. Explicit
        // cancellation before admission must not reopen an older turn.
        let updated = || -> Result<Summary, Issue> {
            if work.unsaved.is_some() {
                return Err(Issue::SaveFailed);
            }
            if work.outcome.is_none() {
                self.chats.update(&page.id, &page.model, false)?;
            }
            self.chats.summary(&page.id)
        };
        let Ok(saved) = updated() else {
            page.notice = Some(PhoneNotice::Unsaved);
            return;
        };
        let Some(mut done) = self.active.take() else {
            return;
        };
        done.page.notice = saved.interrupted.then_some(done.outcome).flatten();
        if let Some(entry) = self.history.iter_mut().find(|row| row.id == saved.id) {
            *entry = saved;
        }
        if matches!(self.selection, Selection::Active) {
            self.selection = Selection::Chat(done.page);
        }
    }

    async fn drain(&mut self) {
        self.lifetime.cancel();
        if let Some(turn) = self.active.as_mut().and_then(|a| a.turn.as_mut()) {
            let end = turn.drain().await;
            self.finish(end);
        }
        if let Some(work) = &mut self.active {
            if let Some(chat) = work.unsaved.take() {
                work.unsaved = chat.close().await.err().map(Box::new);
            }
            self.commit();
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        self.lifetime.cancel();
        if let Some(job) = &self.loading {
            job.abort();
        }
    }
}

pub(super) enum Change {
    Directory(Box<crate::Reply>),
    Catalog(Option<Arc<ModelCatalogResponse>>),
    Paint,
    Finished(End),
}

impl Device {
    pub fn visible(&self) -> bool {
        !self.away && self.mounted.is_some()
    }

    fn view(&self) -> Option<&Home> {
        self.mounted.as_deref().filter(|_| !self.away)
    }

    pub fn rows(&self) -> Option<&[TimelineItem]> {
        Some(&self.view()?.page()?.rows)
    }

    pub fn persist(&self, library: &mut Library, text: &str) -> bool {
        let Some(page) = self.view().and_then(Home::page) else {
            return false;
        };
        library.draft(HERE, LIBRARY, page.draft_key(), text);
        true
    }

    pub async fn drain(&mut self) {
        if let Some(home) = self.mounted.as_mut() {
            // The durable marker was set before dispatch. Suspension may
            // interrupt even this grace period; never wait on the network.
            let _ = tokio::time::timeout(Duration::from_millis(800), home.drain()).await;
        }
    }

    pub fn trim_idle(&self) {
        self.scratchpads.trim();
    }

    pub fn suspend(&mut self) {
        self.directory = Default::default();
        self.mounted = None;
    }

    pub async fn changed(&mut self) -> Change {
        let Some(home) = self.mounted.as_mut() else {
            return pending().await;
        };
        tokio::select! {
            reply = self.directory.receive() => Change::Directory(reply),
            result = async {match &mut home.loading {
                Some(job) => job.await.ok().flatten(),
                None => pending().await,
            }} => Change::Catalog(result),
            result = async { match home.active.as_mut().and_then(|a| a.turn.as_mut()) {
                Some(turn) => turn.change().await,
                None => pending().await,
            }} => result,
        }
    }
}

impl Model {
    pub(super) fn launch_phone(&mut self) -> bool {
        self.phone.scratchpads.expire();
        if self.restore_focus && self.library.focus().is_some_and(|f| f.host != HERE) {
            self.phone.away = true;
        }
        if self.selected.is_some() || self.phone.away {
            // A restored remote detail can have a visible local sidebar.
            // Read the local index only. A locked library cannot block a host.
            self.phone.away = true;
            let _ = self.mount_index();
            return false;
        }
        if self
            .account
            .as_ref()
            .is_none_or(|info| info.services.is_none())
        {
            return false;
        }
        self.restore_focus = false;
        if let Err(issue) = self.enter_phone() {
            // A locked phone library must not block access to remote machines.
            self.issue = Some(issue);
            self.stage = Stage::Computers;
        }
        true
    }

    fn enter_phone(&mut self) -> Result<(), Issue> {
        self.mount_phone(true)?;
        self.phone.away = false;
        self.move_editor();
        Ok(())
    }

    fn mount_index(&mut self) -> Result<(), Issue> {
        if self.phone.mounted.is_none() {
            let service = self
                .account
                .as_ref()
                .and_then(|user| user.services.as_ref())
                .ok_or(CHANGED)?;
            let home = Home::mount(service)?;
            home.reconcile(&mut self.library);
            self.phone.mounted = Some(home);
        }
        Ok(())
    }

    fn mount_phone(&mut self, restore: bool) -> Result<(), Issue> {
        self.mount_index()?;
        let home = self.phone.mounted.as_mut().ok_or(CHANGED)?;
        if !(home.authorized)() {
            return Err(Issue::Expired);
        }
        if restore && matches!(home.selection, Selection::History) {
            home.restore(&self.library)?;
        }
        if home.catalog.is_none()
            && let Some(service) = self.account.as_ref().and_then(|user| user.services.clone())
        {
            home.load(service);
        }
        Ok(())
    }

    fn move_editor(&mut self) {
        let Some(home) = self.phone.view() else {
            return;
        };
        self.panel = None;
        self.resumed_draft = None;
        self.editor += 1;
        self.text = Zeroizing::default();
        self.stage = Stage::Projects;
        if let Some(page) = home.page() {
            self.stage = Stage::Conversation;
            if let Some(text) = self
                .library
                .layout(HERE, LIBRARY)
                .and_then(|l| l.drafts.get(page.draft_key()))
            {
                self.text = text.clone();
            }
        }
        home.remember(&mut self.library);
    }

    pub(super) fn phone_changed(&mut self, change: Change) -> Option<Request> {
        let home = self.phone.mounted.as_mut()?;
        match change {
            Change::Directory(reply) => return self.found_computers(*reply),
            Change::Catalog(value) => home.loaded(value),
            Change::Paint => {
                if let Some(work) = &mut home.active
                    && let Some(turn) = &mut work.turn
                {
                    turn.paint(&mut work.page);
                }
            }
            Change::Finished(end) => {
                home.finish(end);
                self.recover_submit();
            }
        }
        // Let the serialized account worker distinguish a closed rotation
        // writer from an expired login and clear native authority as usual.
        self.phone
            .mounted
            .as_ref()
            .filter(|h| !(h.authorized)())
            .map(|_| Request::Restore)
    }
}
