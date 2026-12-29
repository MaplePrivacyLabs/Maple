//! One connection per confirmed, advertised host. All connections publish
//! activity. Only the focused one forwards detailed events to the UI. The
//! account worker still holds the only handle used for task mutations.
use std::{collections::HashMap, ops::Deref, sync::Arc};

use iroh::{Endpoint, EndpointAddr};
use maple_work_remote::{
    client::{Change, Client, Failure, Feed},
    controller::Scope,
    tasks,
};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
};

use super::{Issue, Problem, Route, activity};

pub struct Directory {
    pub(crate) peers: Vec<super::Computer>,
    pub(crate) inbox: activity::Inbox,
}

pub(super) struct Connections {
    live: HashMap<String, Host>,
    board: watch::Sender<activity::Board>,
}

impl Default for Connections {
    fn default() -> Self {
        Self {
            live: HashMap::new(),
            board: watch::channel(Default::default()).0,
        }
    }
}

pub(super) struct Target {
    pub account: String,
    pub project: String,
    pub route: Route,
    pub destination: EndpointAddr,
    pub endpoint: Endpoint,
    pub grant: [u8; 16],
}

type Ready = Option<Result<Arc<Client>, Failure>>;

struct Host {
    grant: [u8; 16],
    ready: watch::Receiver<Ready>,
    select: mpsc::Sender<Selection>,
    task: JoinHandle<()>,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Connections {
    pub fn inbox(&self) -> activity::Inbox {
        self.board.subscribe()
    }

    /// A directory read can only use an already admitted, live connection.
    pub(super) fn reader(&self, host: &str, grant: [u8; 16]) -> Option<Arc<Client>> {
        let live = self
            .live
            .get(host)
            .filter(|h| h.grant == grant && !h.task.is_finished())?;
        live.ready
            .borrow()
            .as_ref()?
            .as_ref()
            .ok()
            .filter(|c| c.is_open())
            .cloned()
    }

    pub fn remove(&mut self, host: &str) {
        self.live.remove(host);
        self.board
            .send_if_modified(|all| all.remove(host).is_some());
    }

    pub fn watch(&mut self, target: Target) {
        let host = target.destination.id.to_string();
        if self
            .live
            .get(&host)
            .is_some_and(|live| live.grant == target.grant && !live.task.is_finished())
        {
            return;
        }
        self.remove(&host);
        let grant = target.grant;
        let (send, ready) = watch::channel(None);
        let (select, selection) = mpsc::channel(8);
        let board = self.board.clone();
        let name = host.clone();
        let task = tokio::spawn(async move {
            let result = target.run(&name, &send, selection, &board).await;
            board.send_if_modified(|all| all.remove(&name).is_some());
            send.send_replace(Some(Err(result.err().unwrap_or(Failure::Offline))));
        });
        self.live.insert(
            host,
            Host {
                grant,
                ready,
                select,
                task,
            },
        );
    }

    pub async fn focus(&self, host: &str, grant: [u8; 16]) -> Result<(Focus, crate::Feed), Issue> {
        let live = self
            .live
            .get(host)
            .filter(|v| v.grant == grant)
            .ok_or(Problem::Revoked)?;
        let mut ready = live.ready.clone();
        let client = ready
            .wait_for(Option::is_some)
            .await
            .map_err(|_| Problem::Offline)?
            .as_ref()
            .ok_or(Problem::Offline)?
            .clone()?;
        let (output, feed) = mpsc::channel(8);
        let select = live.select.clone();
        select
            .send(Selection::Attach(output))
            .await
            .map_err(|_| Problem::Offline)?;
        Ok((Focus { client, select }, feed))
    }
}

pub(super) struct Focus {
    client: Arc<Client>,
    select: mpsc::Sender<Selection>,
}

impl Deref for Focus {
    type Target = Client;
    fn deref(&self) -> &Client {
        &self.client
    }
}

impl Focus {
    pub fn transport(&self) -> Arc<Client> {
        self.client.clone()
    }
    pub async fn subscribe(&self, task: Option<&str>) -> Result<(), Issue> {
        let (ack, reply) = oneshot::channel();
        self.select
            .send(Selection::Show {
                task: task.map(str::to_owned),
                ack,
            })
            .await
            .map_err(|_| Problem::Offline)?;
        reply.await.map_err(|_| Problem::Offline)??;
        Ok(())
    }
}

impl Drop for Focus {
    fn drop(&mut self) {
        // Ordered with the next Attach. No blocking disconnect on a slow
        // host when the user switches to a different computer.
        let _ = self.select.try_send(Selection::Release);
    }
}

enum Selection {
    Attach(mpsc::Sender<Change>),
    Show {
        task: Option<String>,
        ack: oneshot::Sender<Result<(), Failure>>,
    },
    Release,
}

impl Target {
    async fn run(
        self,
        host: &str,
        ready: &watch::Sender<Ready>,
        selection: mpsc::Receiver<Selection>,
        board: &watch::Sender<activity::Board>,
    ) -> Result<(), Failure> {
        let scope = Scope {
            account: &self.account,
            project: &self.project,
            deployment: self.route.deployment(),
            channel: self.route.channel(),
        };
        let (client, feed) = Client::connect(scope, &self.endpoint, self.destination).await?;
        let client = Arc::new(client);
        client
            .request(tasks::subscribe(&self.account, 1, None))
            .await?;
        let (updates, changes) = watch::channel(activity::Changes::default());
        ready.send_replace(Some(Ok(client.clone())));
        tokio::select! {
            result = pump(&client,&self.account,feed,selection,updates) => result,
            result = activity::follow(&client,&self.account,host,changes,board) => result,
        }
    }
}

async fn pump(
    client: &Client,
    account: &str,
    mut feed: Feed,
    mut selection: mpsc::Receiver<Selection>,
    updates: watch::Sender<activity::Changes>,
) -> Result<(), Failure> {
    let mut intent = 1u64;
    let mut output: Option<mpsc::Sender<Change>> = None;
    let mut overflow = false;
    loop {
        tokio::select! {
            command = selection.recv() => {
                let (task,ack) = match command {
                    Some(Selection::Attach(tx)) => {
                        output = Some(tx);
                        overflow = false;
                        continue;
                    }
                    Some(Selection::Release) => {
                        output = None;
                        overflow = false;
                        (None,None)
                    }
                    Some(Selection::Show{task,ack}) => (task,Some(ack)),
                    None => return Ok(()),
                };
                intent = intent.checked_add(1).ok_or(Failure::Invalid)?;
                let result = client.request(tasks::subscribe(account,intent,task.as_deref())).await;
                if let Some(ack) = ack {
                    let _ = ack.send(result);
                } else {
                    result?;
                }
            }
            change = feed.next() => {
                let change = change.ok_or(Failure::Offline)?;
                updates.send_if_modified(|events|events.observe(&change));
                if !overflow && let Some(tx) = &output {
                    overflow = !deliver(tx, change).await;
                }
            }
            _ = async {
                if let Some(tx) = &output { let _ = tx.send(Change::Resync).await; }
            }, if overflow => overflow = false,
        }
    }
}

/// Let the view drain a burst before discarding anything. Selection
/// commands share this pump, so a paused view cannot hold it indefinitely.
/// On sustained lag the pump sends one resync before any further deltas.
async fn deliver(tx: &mpsc::Sender<Change>, change: Change) -> bool {
    use std::time::Duration;
    !matches!(
        tx.send_timeout(change, Duration::from_millis(32)).await,
        Err(mpsc::error::SendTimeoutError::Timeout(_))
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_full_focus_queue_has_a_bounded_chance_to_drain() {
        let (tx, mut rx) = mpsc::channel(1);
        tx.try_send(Change::Resync).unwrap();
        let (delivered, _) = tokio::join!(deliver(&tx, Change::Resync), async {
            rx.recv().await.unwrap()
        });
        assert!(delivered);
        assert_eq!(rx.len(), 1);
        assert!(!deliver(&tx, Change::Resync).await);
        assert_eq!(rx.len(), 1);
    }
}
