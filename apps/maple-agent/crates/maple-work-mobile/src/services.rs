//! Independent, bounded account operations. A long voice request must not
//! block stop, approvals or incoming transcript deltas. Swift retains only
//! the mailbox. The owner stops the worker on suspend or account change.
use super::{AccountInfo, OpenSecretClient, Rotation, Session};
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    sync::{mpsc, oneshot, watch},
    task::JoinHandle,
    time::timeout,
};

mod account;
mod billing;
mod catalog;
mod voice;

type Work = Box<
    dyn FnOnce(Arc<OpenSecretClient>, Arc<Rotation>) -> Pin<Box<dyn Future<Output = ()> + Send>>
        + Send,
>;

#[derive(uniffi::Object)]
pub struct AccountServices {
    route: crate::Route,
    user: uuid::Uuid,
    verified: std::sync::atomic::AtomicBool,
    queue: mpsc::Sender<Work>,
    voice: watch::Sender<u64>,
    catalog: tokio::sync::OnceCell<Arc<maple_sdk::ModelCatalogResponse>>,
    #[cfg(any(target_os = "ios", test))]
    phone: (std::sync::Weak<OpenSecretClient>, std::sync::Weak<Rotation>),
}

pub(super) struct Worker(JoinHandle<()>);

impl Worker {
    pub(super) async fn stop(&mut self) {
        self.0.abort();
        let _ = (&mut self.0).await;
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl AccountInfo {
    pub(crate) fn email_verified(&self) -> bool {
        self.services.as_ref().map_or(self.verified, |s| {
            s.verified.load(std::sync::atomic::Ordering::Relaxed)
        })
    }
}

impl Session {
    pub(super) fn verified(
        client: OpenSecretClient,
        mut info: AccountInfo,
        rotation: Arc<Rotation>,
    ) -> Self {
        let client = Arc::new(client);
        let (service, worker) = AccountServices::start(client.clone(), rotation.clone(), &info);
        info.services = Some(Arc::new(service));
        Self {
            id: info.id,
            client,
            info,
            rotation,
            worker,
            retry_after: None,
            remote: None,
        }
    }
}

impl AccountServices {
    fn start(
        client: Arc<OpenSecretClient>,
        rotation: Arc<Rotation>,
        info: &AccountInfo,
    ) -> (Self, Worker) {
        let route = rotation.route();
        #[cfg(any(target_os = "ios", test))]
        let phone = (Arc::downgrade(&client), Arc::downgrade(&rotation));
        let (queue, mut incoming) = mpsc::channel::<Work>(4);
        let worker = tokio::spawn(async move {
            while let Some(job) = incoming.recv().await {
                if rotation.check().is_err()
                    || !client.get_tokens().is_ok_and(|tokens| tokens.is_some())
                {
                    break;
                }
                job(client.clone(), rotation.clone()).await;
            }
        });
        (
            Self {
                queue,
                #[cfg(any(target_os = "ios", test))]
                phone,
                user: info.id,
                route,
                verified: info.verified.into(),
                voice: watch::channel(0).0,
                catalog: tokio::sync::OnceCell::new(),
            },
            Worker(worker),
        )
    }

    // Rust-only. The exported mailbox cannot keep a client or the rotation
    // writer alive, nor can an old handle acquire a new account's authority.
    #[cfg(any(target_os = "ios", test))]
    pub(crate) fn phone_lease(&self) -> Option<(Arc<OpenSecretClient>, Arc<Rotation>)> {
        let (client, rotation) = (self.phone.0.upgrade()?, self.phone.1.upgrade()?);
        if self.queue.is_closed()
            || rotation.check().is_err()
            || client.get_tokens().ok()?.is_none()
        {
            return None;
        }
        Some((client, rotation))
    }

    async fn run<T: Send + 'static, F: Future<Output = T> + Send + 'static>(
        &self,
        seconds: u64,
        work: impl FnOnce(Arc<OpenSecretClient>) -> F + Send + 'static,
    ) -> Option<T> {
        let (mut reply, receive) = oneshot::channel();
        let job: Work = Box::new(move |client, rotation| {
            Box::pin(async move {
                // Avoid starting a queued side effect after its caller left.
                if reply.is_closed() {
                    return;
                }
                let result = tokio::select! {
                    biased;
                    _ = reply.closed() => return,
                    result = timeout(Duration::from_secs(seconds), work(client.clone())) => result,
                };
                if let Ok(result) = result
                    && rotation.check().is_ok()
                    && client.get_tokens().is_ok_and(|tokens| tokens.is_some())
                {
                    let _ = reply.send(result);
                }
            })
        });
        self.queue.try_send(job).ok()?;
        receive.await.ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::simulated_store;
    use std::future::pending;
    use uuid::Uuid;

    fn verified() -> (Session, Arc<AccountServices>) {
        let storage = simulated_store();
        let id = Uuid::from_u128(1);
        let client = storage.profile().client().unwrap();
        client
            .set_tokens("first".into(), Some("refresh".into()))
            .unwrap();
        storage.save(id, &client).unwrap();
        let rotation = Rotation::attach(&storage, id, &client).unwrap();
        let session = Session::verified(
            client,
            AccountInfo {
                id,
                services: None,
                email: None,
                verified: true,
            },
            rotation,
        );
        let service = session.info.services.clone().unwrap();
        (session, service)
    }

    #[tokio::test]
    async fn closing_session_cancels_inflight_work_and_old_handles() {
        let (mut session, service) = verified();
        let old = service.clone();
        let (signal, started) = oneshot::channel();
        let job = tokio::spawn(async move {
            old.run(60, move |_| async move {
                signal.send(()).unwrap();
                pending::<()>().await
            })
            .await
        });
        started.await.unwrap();
        session.worker.stop().await;
        assert!(job.await.unwrap().is_none());
        assert_eq!(service.run(3, |_| async { 7 }).await, None);
    }

    #[tokio::test]
    async fn abandoning_a_call_releases_the_worker_without_signing_out() {
        let (_session, service) = verified();
        let caller = service.clone();
        let (signal, started) = oneshot::channel();
        let job = tokio::spawn(async move {
            caller
                .run(60, move |_| async move {
                    signal.send(()).unwrap();
                    pending::<()>().await
                })
                .await
        });
        started.await.unwrap();
        job.abort();
        let _ = job.await;
        assert_eq!(
            timeout(Duration::from_secs(2), service.run(1, |_| async { 7 }))
                .await
                .unwrap(),
            Some(7)
        );
    }

    #[tokio::test]
    async fn closing_rotation_during_a_call_suppresses_its_result() {
        let (session, service) = verified();
        let rotation = session.rotation.clone();
        assert_eq!(
            service
                .run(1, move |_| async move {
                    rotation.close();
                    42
                })
                .await,
            None
        );
        assert_eq!(
            service.run(1, |_| async { panic!("stale service") }).await,
            None::<()>
        );
    }
}
