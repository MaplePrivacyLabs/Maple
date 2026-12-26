//! Account-scoped mobile controller. The account worker serializes changes to
//! its Keychain records. Selecting a computer moves the detailed subscription,
//! never its siblings' grants, task identities, or uncertain send receipts.
pub(crate) mod activity;
pub mod catalog;
mod connections;
pub mod controls;
pub use activity::ActivityKind;
#[cfg(any(target_os = "ios", test))]
pub use activity::{WorkspaceProject, WorkspaceTask};
pub use connections::Directory;
mod display;
pub mod features;
pub mod files;
mod history;
pub mod maintenance;
mod queue;
pub mod search;
pub mod summaries;
#[cfg(test)]
pub(crate) mod tests;
mod work;
pub use display::{Drafts, Paint};
pub use history::{Expansion, History, HistoryRequest, OutputReader};

use std::{
    future::ready,
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey};
use maple_sdk::{
    OpenSecretClient,
    remote::{RemoteAddresses, RemoteAdmissionRequest, RemoteDevice},
};
use maple_work_remote::{
    client::Failure,
    controller::{Checkpoint, Scope},
    network, pairing, tasks,
};
use tokio::time::timeout;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    Computer, DEV_RELAY, Feed, Issue, Profile, Route, Session, Storage,
    storage::controller::ControllerStore,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum PairState {
    New,
    Pending,
    Paired,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Problem {
    Offline,
    Revoked,
    Incompatible,
    Invalid,
    NeedWindow,
    InvalidCode,
    FreshCode,
    Pending,
    Changed,
    Refused,
    NoModel,
    PendingSend,
    CannotSend,
    UnsupportedCommand,
    FilesUnsupported,
    FoldersUnsupported,
    CommandFiles,
    CompactFailed,
}

impl From<Problem> for Issue {
    fn from(problem: Problem) -> Self {
        Self::Remote(problem)
    }
}

impl From<Failure> for Issue {
    fn from(failure: Failure) -> Self {
        match failure {
            Failure::Offline => Problem::Offline,
            Failure::Denied => Problem::Revoked,
            Failure::Incompatible => Problem::Incompatible,
            Failure::Rejected => Problem::Refused,
            Failure::Invalid => Problem::Invalid,
        }
        .into()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct LinkId(pub(crate) Uuid);

pub enum Action {
    Search(search::Query),
    Join {
        host: String,
        code: Option<Zeroizing<String>>,
        reopen: Option<String>,
        expected_store: Option<String>,
    },
    Forget {
        host: String,
    },
    Leave(LinkId),
    On(LinkId, Operation),
}

pub enum Operation {
    Features(features::FeatureAction),
    Maintenance(maintenance::Command),
    Ask {
        task: String,
        request: String,
        question: String,
        prior: Vec<tasks::tools::SideTurn>,
    },
    BeginEdit {
        task: String,
        id: String,
        revision: u64,
    },
    EndEdit {
        task: String,
        id: String,
    },
    Control {
        task: String,
        control: controls::Control,
    },
    Project(controls::ProjectCommand),
    ListTasks {
        shelf: catalog::Shelf,
        pins: Vec<String>,
        more: bool,
    },
    Organize {
        incarnation: String,
        change: catalog::Change,
    },
    Refresh,
    Projects,
    Open(String),
    History(HistoryRequest),
    Expand(tasks::StoredRow),
    Skip {
        task: String,
        request: String,
    },
    NextProjects,
    MoreTasks(String, tasks::Section),
    Cancel {
        task: String,
        run: String,
    },
    Permission {
        task: String,
        request: String,
        decision: tasks::PermissionDecision,
    },
    Answer {
        task: String,
        request: String,
        answers: Vec<Vec<String>>,
    },
    Details {
        task: String,
        next_model: Option<String>,
    },
    Effort {
        task: String,
        model: String,
        level: String,
    },
    Upload {
        task: String,
        picked: Vec<Arc<files::PickedFile>>,
        notify: Arc<tokio::sync::Notify>,
    },
    Discard {
        task: String,
        operation: String,
    },
    Download {
        task: String,
        file: files::FileReference,
    },
    Send {
        task: String,
        attachments: Vec<String>,
        next_model: Option<String>,
        text: String,
        action: tasks::MessageAction,
    },
    RemoveQueued {
        task: String,
        id: String,
    },
    Mode {
        task: String,
        mode: tasks::PermissionMode,
    },
    Resolve,
    NewTask {
        root: String,
        /// None asks for the host's resolved new-task default without changing it.
        model: Option<String>,
    },
    Models,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum Notice {
    Sent,
    Queued,
    Steered,
    Removed,
    Changed,
    Pending,
    NotSent,
    Interrupted,
    Refused,
    Cancelled,
    Answered,
    RequestClosed,
    DefaultUnavailable,
    Updated,
}

pub struct Details {
    pub task: String,
    pub model: Option<String>,
    pub usage: Option<(i64, i64)>,
    pub thinking: Option<tasks::ThinkingState>,
    pub integrations: Option<Vec<tasks::tools::Integration>>,
}

pub enum Update {
    Features(features::ComputerFeatures),
    Maintenance(Box<maintenance::Screen>),
    Matches(search::Results),
    Connected {
        id: LinkId,
        feed: Feed,
        summaries: Box<summaries::Summaries>,
        state: Snapshot,
    },
    Viewed(Snapshot),
    Asked,
    Compacting(controls::Compaction),
    Commands(Vec<tasks::tools::Command>),
    Folders {
        page: tasks::tools::Folders,
        hidden: bool,
        more: bool,
    },
    Trust {
        status: tasks::ProjectTrust,
        selecting: bool,
    },
    Selected {
        view: Snapshot,
        root: String,
    },
    Uploading(Vec<files::Transfer>),
    Discarded,
    Downloading(files::Download),
    Models(Vec<String>, Option<String>),
    Organized {
        view: Snapshot,
        change: catalog::Change,
    },
    Details(Box<Details>),
    History(Box<History>),
    Expanded(Expansion),
    Left,
    Forgotten,
}

pub struct Snapshot {
    pub editing: Option<String>,
    pub children: Option<Vec<tasks::Subagent>>,
    pub navigation: tasks::NavigationBootstrap,
    pub page: Page,
    pub catalog: Option<Arc<catalog::Catalog>>,
    pub notice: Option<Notice>,
    pub unresolved: bool,
    pub can_send: bool,
}

pub enum Page {
    Projects(tasks::GroupPage),
    Chat(Arc<tasks::TaskDetail>),
}

pub(super) struct Controller {
    saved: ControllerStore,
    account: String,
    project: String,
    route: Route,
    link: Option<Link>,
    connections: connections::Connections,
    endpoint: Option<Endpoint>,
    registered: Option<Instant>,
}

struct Link {
    id: LinkId,
    host: String,
    grant: [u8; 16],
    client: connections::Focus,
    hold: Option<tasks::QueueHold>,
    peer: Option<tasks::PeerInfo>,
    account: String,
    runtime_ready: bool,
    chat: Option<Arc<tasks::TaskDetail>>,
    questions: Vec<tasks::Event>,
    groups: Option<tasks::GroupPage>,
    catalog: Option<Arc<catalog::Catalog>>,
}

impl Session {
    /// End the entire controller, including inactive computers. Switching
    /// tasks or computers only releases the focused subscription.
    pub(super) async fn disconnect(&mut self) {
        if let Some(mut controller) = self.remote.take() {
            controller.detach().await;
            let endpoint = controller.endpoint.take();
            drop(controller);
            if let Some(endpoint) = endpoint {
                drain_endpoint(endpoint);
            }
        }
    }

    pub(super) fn controller(&mut self, storage: &Storage) -> Result<&mut Controller, Issue> {
        if self.remote.is_none() {
            self.remote = Some(Controller::new(
                storage.controller(self.id)?,
                self.id,
                storage.profile(),
            ));
        }
        Ok(self.remote.as_mut().unwrap())
    }

    /// Only the explicit computer picker should discover unpaired devices.
    /// For a phone without grants, never list devices or register a controller.
    #[cfg(any(target_os = "ios", test))]
    pub(super) async fn paired_computers(&mut self, storage: &Storage) -> Result<Directory, Issue> {
        #[cfg(target_os = "ios")]
        if self.remote.is_none() && !storage.has_controller(self.id)? {
            return Ok(Directory {
                peers: vec![],
                inbox: tokio::sync::watch::channel(Default::default()).1,
            });
        }
        let ctrl = self.controller(storage)?;
        let mut peers = Vec::new();
        ctrl.mark_saved(&mut peers);
        let saved = Directory {
            peers,
            inbox: ctrl.connections.inbox(),
        };
        if !saved
            .peers
            .iter()
            .any(|peer| peer.state == PairState::Paired)
        {
            return Ok(saved);
        }
        match self.directory(storage).await {
            Ok(mut directory) => {
                directory
                    .peers
                    .retain(|peer| peer.state == PairState::Paired);
                Ok(directory)
            }
            // Keep the offline row and existing live subscriptions during
            // transient discovery failures. Opening still requires a fresh lease.
            Err(Issue::Unavailable | Issue::RateLimited) => Ok(saved),
            Err(issue) => Err(issue),
        }
    }

    pub(super) async fn directory(&mut self, storage: &Storage) -> Result<Directory, Issue> {
        let (mut peers, devices) = self.listed().await?;
        self.controller(storage)?;
        let ctrl = self.remote.as_mut().unwrap();
        ctrl.detach().await;
        ctrl.mark_saved(&mut peers);
        if peers
            .iter()
            .any(|p| p.state == PairState::Paired && !p.remaining().is_zero())
        {
            ctrl.prepare(&self.client).await?;
            self.rotation.check()?;
            for device in &devices {
                if let Some(grant) = ctrl
                    .saved
                    .peers()
                    .get(&device.endpoint)
                    .and_then(|p| p.host_grant)
                    && let Ok((_, address)) = destination(device, ctrl.route)
                {
                    ctrl.watch(address, grant);
                }
            }
        }
        Ok(Directory {
            peers,
            inbox: ctrl.connections.inbox(),
        })
    }

    pub(super) async fn perform(
        &mut self,
        storage: &Storage,
        action: Action,
    ) -> Result<Update, Issue> {
        if !self.client.get_tokens().is_ok_and(|t| t.is_some()) {
            return Err(Issue::Expired);
        }
        self.rotation.check()?;
        let listed = if matches!(action, Action::Join { .. }) {
            self.close_focus().await;
            Some(self.listed().await?)
        } else {
            None
        };
        self.controller(storage)?;
        let ctrl = self.remote.as_mut().unwrap();
        match action {
            Action::Search(query) => ctrl.search(query).await.map(Update::Matches),
            Action::Join {
                host,
                code,
                reopen,
                expected_store,
            } => {
                let (peers, devices) = listed.unwrap();
                if !peers
                    .iter()
                    .any(|p| p.endpoint == host && !p.remaining().is_zero())
                {
                    return Err(Problem::Offline.into());
                }
                let device = devices
                    .into_iter()
                    .find(|d| d.endpoint == host)
                    .ok_or(Problem::Offline)?;
                ctrl.join(&self.client, device, code, reopen, expected_store)
                    .await
            }
            Action::Leave(id) => {
                if ctrl.link.as_ref().is_some_and(|l| l.id == id) {
                    ctrl.detach().await;
                }
                Ok(Update::Left)
            }
            Action::Forget { host } => {
                if ctrl.link.as_ref().is_some_and(|l| l.host == host) {
                    ctrl.detach().await;
                }
                // The view confirms forgetting even when a delivery is uncertain.
                if let Some(pending) = ctrl.saved.uncertain(&host) {
                    ctrl.saved.resolve_send(&host, pending.id)?;
                }
                ctrl.connections.remove(&host);
                ctrl.saved.forget(&host)?;
                Ok(Update::Forgotten)
            }
            Action::On(id, op) => {
                ctrl.renew(&self.client).await?;
                self.rotation.check()?;
                let link = ctrl
                    .link
                    .as_mut()
                    .filter(|l| l.id == id)
                    .ok_or(Problem::Changed)?;
                link.check(&ctrl.saved)?;
                let update = link.perform(&mut ctrl.saved, storage, self.id, op).await?;
                link.check(&ctrl.saved)?;
                Ok(update)
            }
        }
    }
}

impl Controller {
    fn new(saved: ControllerStore, user: Uuid, profile: Profile) -> Self {
        Self {
            saved,
            account: user.to_string(),
            project: profile.project.to_string(),
            route: profile.route,
            link: None,
            connections: connections::Connections::default(),
            endpoint: None,
            registered: None,
        }
    }

    pub(super) fn mark_saved(&self, peers: &mut Vec<Computer>) {
        for peer in peers.iter_mut() {
            if let Some(record) = self.saved.peers().get(&peer.endpoint) {
                peer.state = if record.host_grant.is_some() {
                    PairState::Paired
                } else {
                    PairState::Pending
                };
            }
        }
        // Retain an explicit Forget path even after discovery expires. No
        // device name, route or former account data is kept in the keychain.
        for (endpoint, record) in self.saved.peers() {
            if !peers.iter().any(|p| p.endpoint == *endpoint) {
                peers.push(Computer::saved(
                    endpoint.clone(),
                    if record.host_grant.is_some() {
                        PairState::Paired
                    } else {
                        PairState::Pending
                    },
                ));
            }
        }
    }

    fn scope(&self) -> Scope<'_> {
        Scope {
            account: &self.account,
            project: &self.project,
            deployment: self.route.deployment(),
            channel: self.route.channel(),
        }
    }

    /// Register only as an outbound controller. A listing, even for this
    /// account, confers no authority to start sending task requests.
    async fn renew(&mut self, client: &OpenSecretClient) -> Result<(), Issue> {
        if self
            .registered
            .is_some_and(|t| t.elapsed() < Duration::from_secs(55))
        {
            return Ok(());
        }
        let key = SecretKey::from_bytes(self.saved.key());
        let registration = self
            .scope()
            .registration(
                &key,
                RemoteAddresses::default(),
                if cfg!(target_os = "android") {
                    "Maple Work on Android"
                } else {
                    "Maple Work on iPhone"
                }
                .into(),
                false,
                None,
            )
            .map_err(|_| Issue::Configuration)?;
        let started = Instant::now();
        let lease = timeout(
            Duration::from_secs(12),
            client.register_remote_device(registration),
        )
        .await
        .map_err(|_| Issue::Unavailable)?
        .map_err(|e| {
            super::discovery::failure(
                e.api_status(),
                client.get_tokens().is_ok_and(|x| x.is_some()),
                true,
            )
        })?;
        if lease.endpoint != key.public().to_string()
            || lease.accepting_connections
            || lease.channel != self.route.channel()
            || lease.window.is_some()
            || lease.expires_at <= now()?
        {
            return Err(Issue::InvalidListing);
        }
        self.registered = Some(started);
        Ok(())
    }

    async fn prepare(&mut self, client: &OpenSecretClient) -> Result<(), Issue> {
        self.renew(client).await?;
        if self.endpoint.is_none() {
            let key = SecretKey::from_bytes(self.saved.key());
            self.endpoint = Some(bind_controller(key, self.route).await?);
        }
        Ok(())
    }

    fn watch(&mut self, destination: EndpointAddr, grant: [u8; 16]) {
        self.connections.watch(connections::Target {
            account: self.account.clone(),
            project: self.project.clone(),
            route: self.route,
            endpoint: self.endpoint.as_ref().unwrap().clone(),
            destination,
            grant,
        });
    }

    async fn join(
        &mut self,
        client: &OpenSecretClient,
        device: RemoteDevice,
        code: Option<Zeroizing<String>>,
        reopen: Option<String>,
        expected_store: Option<String>,
    ) -> Result<Update, Issue> {
        let (host, destination) = destination(&device, self.route)?;
        self.prepare(client).await?;
        let endpoint = self.endpoint.as_ref().unwrap();
        let scope = Scope {
            account: &self.account,
            project: &self.project,
            deployment: self.route.deployment(),
            channel: self.route.channel(),
        };
        if let Some(code) = code {
            if self.saved.peers().contains_key(&host) {
                return Err(Problem::Changed.into());
            }
            let code = pairing::Code::parse(&code).map_err(|_| Problem::InvalidCode)?;
            let clock = now()?;
            let window = device
                .window
                .filter(|w| w.expires_at > clock && !w.id.is_nil())
                .ok_or(Problem::NeedWindow)?
                .id;
            let bytes = *window.as_bytes();
            if self.saved.attempted(&host, bytes) {
                return Err(Problem::FreshCode.into());
            }
            let request = RemoteAdmissionRequest {
                controller: endpoint.id().to_string(),
                execution: host.clone(),
                window,
            };
            let admission = timeout(
                Duration::from_secs(12),
                client.request_remote_admission(request),
            )
            .await
            .map_err(|_| Problem::Offline)?
            .map_err(|err| match err.api_status() {
                Some(401) => Issue::Expired,
                Some(429) => Issue::RateLimited,
                Some(400 | 403 | 404 | 409) => Problem::NeedWindow.into(),
                _ => Problem::Offline.into(),
            })?;
            if admission.expires_at <= now()? {
                return Err(Problem::NeedWindow.into());
            }
            let saved = &mut self.saved;
            let mut failure = None;
            let exchange = scope
                .pair(
                    endpoint,
                    destination.clone(),
                    window,
                    admission.handle,
                    code,
                    |step| {
                        let result = match step {
                            Checkpoint::Reserve => saved.reserve_attempt(&host, bytes),
                            Checkpoint::Verified => saved.remember_host_proof(&host, bytes),
                            Checkpoint::Confirmed => saved.confirm_host(&host, bytes),
                        };
                        ready(result.map_err(|issue| {
                            failure = Some(issue);
                            String::from("Could not persist pairing progress")
                        }))
                    },
                )
                .await;
            if let Some(issue) = failure {
                return Err(issue);
            }
            if exchange.is_err() && !saved.peers().contains_key(&host) {
                return Err(if saved.attempted(&host, bytes) {
                    Problem::FreshCode
                } else {
                    Problem::Offline
                }
                .into());
            }
        }
        let saved = self.saved.peers().get(&host).ok_or(Problem::Revoked)?;
        if let Some(window) = saved.pending_confirmation {
            scope
                .confirm(endpoint, destination.clone(), window)
                .await
                .map_err(|_| Problem::Pending)?;
            self.saved.confirm_host(&host, window)?;
        }
        let grant = self
            .saved
            .peers()
            .get(&host)
            .and_then(|peer| peer.host_grant)
            .ok_or(Problem::Revoked)?;
        self.watch(destination, grant);
        let (client, feed) = self.connections.focus(&host, grant).await?;
        let peer = match timeout(Duration::from_secs(5), client.request(tasks::peer_info())).await {
            Ok(Ok(info)) => Some(info),
            Ok(Err(Failure::Rejected)) => None,
            Ok(Err(error)) => return Err(error.into()),
            Err(_) => return Err(Problem::Offline.into()),
        };
        let id = LinkId(Uuid::new_v4());
        let mut link = Link {
            id,
            host,
            grant,
            client,
            peer,
            account: self.account.clone(),
            runtime_ready: false,
            hold: None,
            chat: None,
            questions: Vec::new(),
            groups: None,
            catalog: None,
        };
        link.check(&self.saved)?;
        let notice = link.recover(&mut self.saved).await?;
        let state = match reopen {
            Some(task) => match link.open(&self.saved, task, notice).await {
                Ok(view)
                    if expected_store.is_some()
                        && view.chat().and_then(|chat| chat.store_incarnation.as_ref())
                            != expected_store.as_ref() =>
                {
                    link.overview(&self.saved, notice.or(Some(Notice::Changed)))
                        .await?
                }
                // The desktop can archive or remove a task while the phone
                // is suspended. A stale selection must not strand the user.
                Err(Issue::Remote(Problem::Changed | Problem::Refused)) => {
                    link.overview(&self.saved, notice.or(Some(Notice::Changed)))
                        .await?
                }
                other => other?,
            },
            None => link.overview(&self.saved, notice).await?,
        };
        link.check(&self.saved)?;
        let summaries = Box::new(summaries::Summaries::new(&link));
        self.link = Some(link);
        Ok(Update::Connected {
            id,
            feed,
            summaries,
            state,
        })
    }
}

/// Dropping the last endpoint can discard QUIC close frames. Each rapid
/// resume would then consume another controller slot until the host times
/// out. Only retain the transport while it drains, without making a new
/// login or foreground read wait for a round trip on the old network.
fn drain_endpoint(endpoint: Endpoint) {
    tokio::spawn(async move {
        let _ = timeout(Duration::from_secs(5), endpoint.close()).await;
    });
}

fn now() -> Result<i64, Issue> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .map_err(|_| Issue::Unavailable)
}

async fn bind_controller(key: SecretKey, route: Route) -> Result<Endpoint, Issue> {
    let endpoint = match route {
        Route::Loopback(_) => network::bind_controller(key, RelayMode::Disabled, false, true).await,
        Route::DevRelay | Route::Dev => {
            let relay: iroh::RelayUrl = DEV_RELAY.parse().map_err(|_| Issue::Configuration)?;
            let mode = RelayMode::Custom(iroh::RelayMap::from_iter([relay]));
            network::bind_controller(key, mode, true, false).await
        }
    }
    .map_err(|_| Problem::Offline)?;
    Ok(endpoint)
}

fn destination(device: &RemoteDevice, route: Route) -> Result<(String, EndpointAddr), Issue> {
    let id: EndpointId = device.endpoint.parse().map_err(|_| Issue::InvalidListing)?;
    if device.endpoint != id.to_string()
        || device.addresses.relays.len() > 1
        || device.addresses.direct.len() > 16
        || device.channel != route.channel()
        || !device.accepting_connections
        || device.expires_at <= now()?
    {
        return Err(Issue::InvalidListing);
    }
    let mut addr = EndpointAddr::new(id);
    if route.uses_dev_relay() {
        let [relay] = device.addresses.relays.as_slice() else {
            return Err(Problem::Offline.into());
        };
        if !route.allowed_relay(relay) {
            return Err(Issue::InvalidListing);
        }
        // Ignore every IP hint on the phone and construct the
        // relay from the pinned fleet rather than parsing arbitrary URLs.
        let relay: iroh::RelayUrl = DEV_RELAY.parse().map_err(|_| Issue::Configuration)?;
        return Ok((device.endpoint.clone(), addr.with_relay_url(relay)));
    }
    if !device.addresses.relays.is_empty() {
        return Err(Issue::InvalidListing);
    }
    for hint in &device.addresses.direct {
        let ip: SocketAddr = hint.parse().map_err(|_| Issue::InvalidListing)?;
        if !ip.ip().is_loopback() || ip.port() == 0 {
            return Err(Issue::InvalidListing);
        }
        addr = addr.with_ip_addr(ip);
    }
    if addr.ip_addrs().next().is_none() {
        return Err(Problem::Offline.into());
    }
    Ok((device.endpoint.clone(), addr))
}
