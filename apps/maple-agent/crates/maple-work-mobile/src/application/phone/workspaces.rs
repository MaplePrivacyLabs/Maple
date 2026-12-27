//! Workspaces is a navigation surface. Project rows never carry a send,
//! approval or creation capability. Those require a fresh foreground link.
use super::*;
use crate::{
    Account, Reply,
    remote::{Action, PairState},
};
use std::{future::Future, pin::Pin};
use tokio::time::{Instant, sleep_until};

/// Kept across paint frames, dropped on exit, suspend or account change.
/// The normal account worker owns discovery, but waiting for its reply
/// must not take a local editor's action ticket.
#[derive(Default)]
pub(super) struct Discovery {
    request: Option<Pin<Box<dyn Future<Output = Box<Reply>> + Send>>>,
    next: Option<Instant>,
    pub(super) unpaired: bool,
}

impl Discovery {
    pub(super) async fn receive(&mut self) -> Box<Reply> {
        match self.request.as_mut() {
            Some(request) => request.await,
            None => pending().await,
        }
    }
}

#[derive(Default)]
pub(in crate::application) struct Shortcut {
    // A pending creation is only valid on the original Join's reply.
    create: Option<(String, String)>,
}

impl Device {
    pub(in crate::application) fn discover(&mut self, account: &Account) {
        if !self.visible() || self.directory.unpaired || self.directory.request.is_some() {
            return;
        }
        let next = self.directory.next;
        let request = account.request(Request::PairedComputers);
        self.directory.request = Some(Box::pin(async move {
            if let Some(at) = next {
                sleep_until(at).await;
            }
            Box::new(request.await.unwrap_or(Reply::Blocked(Issue::Unavailable)))
        }));
    }

    pub(in crate::application) fn cancel_shortcut(&mut self) {
        self.shortcut = None;
    }
}

impl Home {
    fn has_draft_files(&self) -> bool {
        self.composition.is_some()
            || self
                .page()
                .is_some_and(|page| page.title.is_empty() && !page.desk.documents().is_empty())
    }

    fn switch_page(&mut self, next: Selection) {
        // A saved chat reloads its documents from its journal. There is
        // only one unsent composition, and no file may follow another chat.
        let previous = std::mem::replace(&mut self.selection, next);
        if let Selection::Chat(page) = &mut self.selection
            && page.title.is_empty()
        {
            if let Some(composition) = self.composition.take() {
                *page = composition;
            }
        } else if let Selection::Chat(page) = previous
            && page.title.is_empty()
            && !page.desk.documents().is_empty()
        {
            self.composition = Some(page);
        }
        self.select_default();
    }
}

impl Model {
    pub(super) fn found_computers(&mut self, reply: Reply) -> Option<Request> {
        self.phone.directory = Discovery {
            next: Some(Instant::now() + Duration::from_secs(60)),
            ..Default::default()
        };
        match reply {
            Reply::Computers(Ok(mut directory)) => {
                // Keep a familiar name for a host that just went offline.
                // Never transfer a route, lease or grant from an older listing.
                for peer in &mut directory.peers {
                    if peer.name.is_empty()
                        && let Some(last) =
                            self.peers.iter().find(|p| p.endpoint() == peer.endpoint())
                    {
                        peer.name.clone_from(&last.name);
                    }
                }
                self.phone.directory.unpaired =
                    !directory.peers.iter().any(|p| p.state == PairState::Paired);
                self.peers = directory.peers;
                self.activity.inbox = Some(directory.inbox);
                self.activity.refresh();
            }
            Reply::SignedOut(_) | Reply::Blocked(_) => {
                return self.received(reply, false, false, false);
            }
            // Discovery failure belongs to the computer picker, not to a
            // local conversation. Leave any existing subscriptions alone.
            _ => {}
        }
        None
    }

    pub(in crate::application) fn workspaces(&self) -> WorkspaceState {
        let home = self
            .phone
            .mounted
            .as_deref()
            .filter(|home| (home.authorized)());
        WorkspaceState {
            hosts: self
                .activity
                .spaces
                .values()
                .map(|(store, host)| {
                    let mut space = host.clone();
                    if let Some(layout) = self.library.layout(&host.endpoint, store) {
                        // A freshly created task can have a draft on this device
                        // before the desktop includes it in its recent tasks.
                        // Never copy draft text into the navigation model.
                        let mut missing = layout
                            .drafts
                            .keys()
                            .collect::<std::collections::BTreeSet<_>>();
                        for task in space.projects.iter_mut().flat_map(|p| &mut p.tasks) {
                            task.draft = missing.remove(&task.id);
                        }
                        space.drafts = missing.into_iter().cloned().collect();
                    }
                    space
                })
                .collect(),
            compose_draft: self
                .library
                .layout(HERE, LIBRARY)
                .is_some_and(|l| l.drafts.contains_key(NEW))
                || home.is_some_and(Home::has_draft_files),
            direct: self.phone.shortcut.is_some(),
            // Three visible recent chats plus one to indicate more.
            phone_recents: home
                .filter(|_| self.phone.away)
                .map(|home| home.summaries(&self.library, 4))
                .unwrap_or_default(),
        }
    }

    pub(in crate::application) fn show_phone(
        &mut self,
        intent: Intent,
    ) -> Result<Option<Request>, Issue> {
        let local = self.phone.visible();
        if !local && self.account.is_none() {
            return Err(CHANGED);
        }
        if let Err(issue) = self.mount_phone(false) {
            // A locked local library should still allow switching computers.
            if matches!(intent, Intent::Workspaces) && self.selected.is_some() {
                return self.command(Intent::Computers);
            }
            return if issue == Issue::Expired {
                Ok(Some(Request::Restore))
            } else {
                Err(issue)
            };
        }
        // Validate and read before detaching. A stale sidebar row must
        // leave the current conversation, editor and link intact.
        let home = self.phone.mounted.as_ref().ok_or(CHANGED)?;
        let selection = match &intent {
            Intent::OpenPhoneChat { id: Some(id) } | Intent::OpenTask { id } => {
                if local && home.page().is_some_and(|page| page.id == *id) {
                    return Ok(None);
                }
                Some(home.read(id)?)
            }
            // Opening a computer leaves the composition mounted. Reuse
            // the page on return, but issue a new editor ticket below.
            Intent::OpenPhoneChat { id: None }
                if home.page().is_some_and(|page| page.title.is_empty()) =>
            {
                None
            }
            Intent::OpenPhoneChat { id: None } | Intent::NewPhoneChat => {
                Some(Selection::Chat(Page::fresh(SessionManager::new_id())))
            }
            Intent::Projects | Intent::Workspaces | Intent::AllPhoneChats => {
                Some(Selection::History)
            }
            _ => return Err(CHANGED),
        };
        let link = self.link;
        if local {
            if selection.is_none() {
                return Ok(None);
            }
            self.persist_editor();
        } else {
            self.detach();
            self.selected = None;
            self.reopen = None;
            self.matches = None;
            self.attempts = 0;
            self.restore_focus = false;
            self.phone.away = false;
        }
        self.phone.all_chats = match intent {
            Intent::Workspaces | Intent::OpenPhoneChat { .. } => false,
            Intent::AllPhoneChats => true,
            _ => self.phone.all_chats,
        };
        if let Some(selection) = selection {
            self.phone
                .mounted
                .as_mut()
                .ok_or(CHANGED)?
                .switch_page(selection);
        }
        self.move_editor();
        Ok(link.map(|id| Request::Remote(Action::Leave(id))))
    }

    pub(in crate::application) fn delete_phone_chat(
        &mut self,
        id: String,
    ) -> Result<Option<Request>, Issue> {
        let local = self.phone.visible();
        let home = self.phone.mounted.as_mut().ok_or(CHANGED)?;
        if !(home.authorized)()
            || !home.history.iter().any(|s| s.id == id)
            || home.active.as_ref().is_some_and(|a| a.page.id == id)
        {
            return Err(CHANGED);
        }
        home.chats.delete(&id)?;
        self.phone.scratchpads.forget(&id);
        home.history.retain(|s| s.id != id);
        self.library.change(HERE, LIBRARY, |layout| {
            layout.drafts.remove(&id);
            layout.tasks.retain(|task| task != &id);
        });
        if home.page().is_some_and(|page| page.id == id) {
            home.selection = Selection::History;
            if local {
                home.switch_page(Selection::Chat(Page::fresh(SessionManager::new_id())));
                self.phone.all_chats = false;
                // Never save the deleted chat's editor as the compose draft.
                self.move_editor();
            }
        }
        Ok(None)
    }

    pub(super) fn leave_phone(&mut self) {
        self.phone.away = true;
        self.phone.all_chats = false;
        self.phone.directory = Default::default();
        self.restore_focus = false;
        self.library.leave_phone();
    }

    pub(in crate::application) fn open_workspace(
        &mut self,
        intent: Intent,
    ) -> Result<Option<Request>, Issue> {
        if self.phone.visible() {
            if !self.phone.view().is_some_and(|h| (h.authorized)()) {
                return Err(CHANGED);
            }
        } else if self.account.is_none()
            || !matches!(
                self.stage,
                Stage::Projects | Stage::Conversation | Stage::Computers | Stage::Disconnected
            )
        {
            return Err(CHANGED);
        }
        if let Intent::OpenActivity { id } = intent {
            let request = self.jump(id)?;
            self.leave_phone();
            self.phone.shortcut = Some(Shortcut::default());
            return Ok(request);
        }
        let (endpoint, task, shortcut) = match intent {
            Intent::Connect { endpoint } => (endpoint, None, None),
            Intent::OpenWorkspaceTask { workspace, task } => {
                let (store, host) = self.space(workspace)?;
                let draft = self
                    .library
                    .layout(&host.endpoint, store)
                    .is_some_and(|layout| layout.drafts.contains_key(&task));
                if !draft
                    && !host
                        .projects
                        .iter()
                        .flat_map(|p| &p.tasks)
                        .any(|t| t.id == task)
                {
                    return Err(CHANGED);
                }
                (host.endpoint.clone(), Some(task), Some(Shortcut::default()))
            }
            Intent::NewWorkspaceTask { workspace, project } => {
                let (store, host) = self.space(workspace)?;
                if !host.projects.iter().any(|p| p.root == project) {
                    return Err(CHANGED);
                }
                let shortcut = Shortcut {
                    create: Some((store.clone(), project)),
                };
                (host.endpoint.clone(), None, Some(shortcut))
            }
            _ => return Err(CHANGED),
        };
        let peer = self
            .peers
            .iter()
            .find(|p| p.endpoint() == endpoint && p.state == PairState::Paired)
            .ok_or(CHANGED)?;
        let target = Peer::new(peer, &self.peers);
        self.detach();
        self.leave_phone();
        self.phone.shortcut = shortcut;
        self.selected = Some(target);
        self.reopen = task;
        self.attempts = 0;
        Ok(self.join(None))
    }

    fn space(&self, id: u64) -> Result<&(String, WorkspaceHost), Issue> {
        self.activity
            .spaces
            .values()
            .find(|(_, host)| host.id == id)
            .ok_or(CHANGED)
    }

    pub(in crate::application) fn finish_shortcut(&mut self) -> Option<Request> {
        let shortcut = self.phone.shortcut.as_mut()?;
        if let Some((store, project)) = shortcut.create.take() {
            if self
                .snapshot
                .as_ref()
                .is_some_and(|s| s.navigation.store_incarnation.as_ref() == Some(&store))
            {
                // Reuse the regular Projects path. It validates that this
                // exact, untruncated root still exists and sends are allowed.
                if let Some(job) = self.accept(Intent::StartTask { project }) {
                    return Some(job);
                }
            } else {
                self.issue = Some(CHANGED);
            }
        }
        if self.stage != Stage::Conversation {
            self.phone.shortcut = None;
        }
        None
    }
}
