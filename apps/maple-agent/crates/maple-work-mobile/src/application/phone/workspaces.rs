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
                .is_some_and(|l| l.drafts.contains_key(NEW)),
            direct: self.phone.shortcut.is_some(),
        }
    }

    pub(in crate::application) fn show_workspaces(&mut self) -> Result<Option<Request>, Issue> {
        if self.phone.visible() {
            self.phone.all_chats = false;
            return self.on_phone(Intent::Projects);
        }
        if self.account.is_none() {
            return Err(CHANGED);
        }
        if let Err(issue) = self.mount_phone(false) {
            // A locked local library should still allow switching computers.
            if self.selected.is_some() {
                return self.command(Intent::Computers);
            }
            return Err(issue);
        }
        let link = self.link;
        self.detach();
        self.selected = None;
        self.reopen = None;
        self.matches = None;
        self.attempts = 0;
        self.restore_focus = false;
        self.phone.away = false;
        self.phone.mounted.as_mut().ok_or(CHANGED)?.selection = Selection::History;
        self.move_editor();
        Ok(link.map(|id| Request::Remote(Action::Leave(id))))
    }

    pub(super) fn leave_phone(&mut self) {
        self.phone.away = true;
        self.phone.all_chats = false;
        self.phone.directory = Default::default();
        self.restore_focus = false;
        self.library.leave_phone();
    }

    pub(super) fn open_workspace(&mut self, intent: Intent) -> Result<Option<Request>, Issue> {
        if !self.phone.view().is_some_and(|h| (h.authorized)()) {
            return Err(CHANGED);
        }
        if let Intent::OpenActivity { id } = intent {
            let request = self.jump(id)?;
            self.leave_phone();
            self.phone.shortcut = Some(Shortcut::default());
            return Ok(request);
        }
        if self.stage != Stage::Projects {
            return Err(CHANGED);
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
