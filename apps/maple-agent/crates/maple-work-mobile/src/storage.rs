//! The selected profile's atomic token pair is independent of each account's
//! device authority. Sign-out deletes only the token pair.
use std::sync::{Arc, Mutex};

use maple_sdk::{OpenSecretClient, TokenPair};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{Issue, Profile};

pub(crate) mod chats;
pub(super) mod controller;
pub(crate) mod library;
pub(crate) mod updates;

#[cfg(target_os = "ios")]
mod keychain;
#[cfg(target_os = "android")]
#[path = "storage/android.rs"]
mod keychain;

type Secret = Zeroizing<Vec<u8>>;

trait Item: Send + Sync {
    fn read(&self) -> Result<Option<Secret>, Issue>;
    fn add(&self, value: &[u8]) -> Result<(), Issue>;
    fn update(&self, value: &[u8]) -> Result<(), Issue>;
    fn delete(&self) -> Result<(), Issue>;
}

#[derive(Clone)]
pub(super) struct Storage {
    profile: Profile,
    installation: Uuid,
    item: Arc<dyn Item>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    version: u8,
    installation: Uuid,
    origin: String,
    project: Uuid,
    channel: String,
    user: Uuid,
    access: Zeroizing<String>,
    refresh: Zeroizing<String>,
}

impl Storage {
    pub(super) fn profile(&self) -> Profile {
        self.profile
    }
    #[cfg(any(target_os = "ios", target_os = "android"))]
    pub fn open(profile: Profile) -> Result<Self, Issue> {
        // Reclaim old interpreter state even when opening signed out or
        // directly into a remote task. Cleanup never needs a chat key.
        if let Ok(root) = keychain::private_directory() {
            chats::prune_python(&root);
        }
        Ok(Self {
            profile,
            installation: keychain::installation()?,
            item: Arc::new(keychain::Keychain::new(profile)),
        })
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    pub fn open(_: Profile) -> Result<Self, Issue> {
        Err(Issue::Configuration)
    }

    fn encode(&self, user: Uuid, pair: TokenPair) -> Result<Secret, Issue> {
        let access = Zeroizing::new(pair.access_token);
        let refresh = Zeroizing::new(pair.refresh_token.ok_or(Issue::Storage)?);
        if user.is_nil() || access.is_empty() || refresh.is_empty() {
            return Err(Issue::Storage);
        }
        serde_json::to_vec(&Saved {
            version: 1,
            installation: self.installation,
            origin: self.profile.origin(),
            project: self.profile.project,
            channel: self.profile.route.channel().to_owned(),
            user,
            access,
            refresh,
        })
        .map(Zeroizing::new)
        .map_err(|_| Issue::Storage)
    }

    fn read(&self) -> Result<Option<Saved>, Issue> {
        let Some(bytes) = self.item.read()? else {
            return Ok(None);
        };
        let saved: Saved = serde_json::from_slice(&bytes).map_err(|_| Issue::Identity)?;
        if saved.version != 1
            || saved.origin != self.profile.origin()
            || saved.project != self.profile.project
            || saved.channel != self.profile.route.channel()
            || saved.user.is_nil()
            || saved.access.is_empty()
            || saved.refresh.is_empty()
        {
            return Err(Issue::Identity);
        }
        if saved.installation != self.installation {
            // Treat a normal reinstall as signed out.
            self.forget()?;
            return Ok(None);
        }
        Ok(Some(saved))
    }

    pub fn save(&self, user: Uuid, client: &OpenSecretClient) -> Result<(), Issue> {
        let pair = client.get_tokens().ok().flatten().ok_or(Issue::Storage)?;
        self.item.add(&self.encode(user, pair)?)
    }

    /// Scope is checked before the SDK receives anything. Set the original
    /// pair before installing the callback, so loading never rewrites a slot.
    pub fn load(&self) -> Result<Option<(Uuid, OpenSecretClient)>, Issue> {
        let Some(mut saved) = self.read()? else {
            return Ok(None);
        };
        let client = self.profile.client()?;
        client
            .set_tokens(
                std::mem::take(&mut *saved.access),
                Some(std::mem::take(&mut *saved.refresh)),
            )
            .map_err(|_| Issue::Storage)?;
        Ok(Some((saved.user, client)))
    }

    pub fn forget(&self) -> Result<(), Issue> {
        self.item.delete().map_err(|_| Issue::ClearFailed)
    }
}

/// The SDK invokes the callback synchronously after a refresh has committed,
/// including during get_user. Only this worker uses the client. Serialize
/// writes with closing so a late notification cannot survive sign-out.
pub(super) struct Rotation {
    storage: Storage,
    user: Uuid,
    state: Mutex<Result<(), Issue>>,
}

impl Rotation {
    pub(super) fn route(&self) -> crate::Route {
        self.storage.profile.route
    }

    pub(crate) fn phone_chats(&self) -> Result<chats::Chats, Issue> {
        self.check()?;
        self.storage.chats(self.user)
    }

    pub fn attach(
        storage: &Storage,
        user: Uuid,
        client: &OpenSecretClient,
    ) -> Result<Arc<Self>, Issue> {
        let rotation = Arc::new(Self {
            storage: storage.clone(),
            user,
            state: Mutex::new(Ok(())),
        });
        let writer = rotation.clone();
        client
            .set_on_tokens_updated(Arc::new(move |pair| writer.write(pair)))
            .map_err(|_| Issue::Storage)?;
        Ok(rotation)
    }

    fn write(&self, pair: TokenPair) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.is_ok() {
            // Update only. Even if the item disappeared, never recreate it.
            *state = self
                .storage
                .encode(self.user, pair)
                .and_then(|bytes| self.storage.item.update(&bytes))
                .map_err(|_| Issue::SaveFailed);
        }
    }

    pub fn check(&self) -> Result<(), Issue> {
        *self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn close(&self) {
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = Err(Issue::Expired);
    }
}

#[cfg(test)]
pub(super) fn simulated_store() -> Storage {
    tests::slot().0
}

#[cfg(test)]
pub(super) fn test_slot(profile: Profile) -> Storage {
    let mut slot = tests::slot().0;
    slot.profile = profile;
    slot
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    pub(super) struct FakeItem {
        value: Mutex<Option<Secret>>,
        pub(super) failure: Mutex<Option<Issue>>,
    }

    impl FakeItem {
        fn access(&self) -> Result<std::sync::MutexGuard<'_, Option<Secret>>, Issue> {
            if let Some(issue) = *self.failure.lock().unwrap() {
                return Err(issue);
            }
            Ok(self.value.lock().unwrap())
        }
    }

    impl Item for FakeItem {
        fn read(&self) -> Result<Option<Secret>, Issue> {
            Ok(self.access()?.clone())
        }

        fn add(&self, value: &[u8]) -> Result<(), Issue> {
            let mut slot = self.access()?;
            if slot.is_some() {
                return Err(Issue::Storage);
            }
            *slot = Some(Zeroizing::new(value.to_owned()));
            Ok(())
        }

        fn update(&self, value: &[u8]) -> Result<(), Issue> {
            let mut slot = self.access()?;
            if slot.is_none() {
                return Err(Issue::Storage);
            }
            *slot = Some(Zeroizing::new(value.to_owned()));
            Ok(())
        }

        fn delete(&self) -> Result<(), Issue> {
            *self.access()? = None;
            Ok(())
        }
    }

    pub(super) fn slot() -> (Storage, Arc<FakeItem>) {
        let item = Arc::new(FakeItem::default());
        let storage = Storage {
            profile: Profile {
                route: crate::Route::Loopback(3000.try_into().unwrap()),
                project: Uuid::from_u128(1),
            },
            installation: Uuid::from_u128(2),
            item: item.clone(),
        };
        (storage, item)
    }

    fn pair(label: &str) -> TokenPair {
        TokenPair {
            access_token: format!("access-{label}"),
            refresh_token: Some(format!("refresh-{label}")),
        }
    }

    #[test]
    fn missing_locked_and_damaged_items_are_distinct() {
        let (store, item) = slot();
        assert!(store.read().unwrap().is_none());
        *item.failure.lock().unwrap() = Some(Issue::Locked);
        assert!(matches!(store.read(), Err(Issue::Locked)));
        assert_eq!(store.forget(), Err(Issue::ClearFailed));
        *item.failure.lock().unwrap() = None;
        item.add(b"{").unwrap();
        assert!(matches!(store.read(), Err(Issue::Identity)));
        store.forget().unwrap();
        store.forget().unwrap();
        assert!(store.read().unwrap().is_none());
    }

    #[test]
    fn reinstall_discards_only_the_prior_installations_item() {
        let (mut store, item) = slot();
        item.add(&store.encode(Uuid::from_u128(3), pair("previous")).unwrap())
            .unwrap();
        store.installation = Uuid::from_u128(4);
        assert!(store.load().unwrap().is_none());
        assert!(item.read().unwrap().is_none());
    }

    #[test]
    fn a_packaged_session_cannot_be_restored_by_an_unpackaged_dev_client() {
        let (mut store, item) = slot();
        store.profile = Profile::hosted_dev(crate::Route::Dev).unwrap();
        item.add(&store.encode(Uuid::from_u128(3), pair("dev")).unwrap())
            .unwrap();
        assert_eq!(store.read().unwrap().unwrap().channel, "dev");
        store.profile = Profile::hosted_dev(crate::Route::DevRelay).unwrap();
        assert!(matches!(store.read(), Err(Issue::Identity)));
    }

    #[test]
    fn saved_credentials_are_bound_before_network_access() {
        let (store, item) = slot();
        let bytes = store.encode(Uuid::from_u128(3), pair("initial")).unwrap();
        item.add(&bytes).unwrap();
        assert!(store.read().unwrap().is_some());
        for (key, value) in [
            ("version", serde_json::json!(2)),
            ("project", serde_json::json!(Uuid::from_u128(5))),
            ("origin", serde_json::json!("http://127.0.0.1:3001")),
            ("channel", serde_json::json!("dev")),
            ("user", serde_json::json!(Uuid::nil())),
            ("access", serde_json::json!("")),
            ("refresh", serde_json::json!("")),
        ] {
            let mut map: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            map[key] = value;
            item.update(&serde_json::to_vec(&map).unwrap()).unwrap();
            assert!(matches!(store.load(), Err(Issue::Identity)));
        }
    }

    #[tokio::test]
    async fn the_sdk_persists_a_coherent_replacement_pair_after_restore() {
        let (store, _) = slot();
        let user = Uuid::from_u128(27);
        let client = store.profile.client().unwrap();
        client
            .set_tokens("first".into(), Some("refresh".into()))
            .unwrap();
        store.save(user, &client).unwrap();
        let (id, restored) = store.load().unwrap().unwrap();
        assert_eq!(id, user);
        let rotation = Rotation::attach(&store, id, &restored).unwrap();
        restored
            .set_tokens("second".into(), Some("replacement".into()))
            .unwrap();
        rotation.check().unwrap();
        let current = store.read().unwrap().unwrap();
        assert_eq!(&*current.access, "second");
        assert_eq!(&*current.refresh, "replacement");
    }

    #[tokio::test]
    async fn sign_out_blocks_account_switching_until_local_deletion_succeeds() {
        use crate::{Reply, Worker};
        let (store, item) = slot();
        item.add(&store.encode(Uuid::from_u128(3), pair("first")).unwrap())
            .unwrap();
        let mut worker = Worker {
            profile: store.profile,
            storage: Some(store),
            session: None,
            clear_pending: false,
        };
        *item.failure.lock().unwrap() = Some(Issue::Locked);
        assert!(matches!(
            worker.sign_out(None).await,
            Reply::Blocked(Issue::ClearFailed)
        ));
        *item.failure.lock().unwrap() = None;
        // Returning to the foreground after unlocking the device cannot
        // restore the account that we just tried to remove.
        let (mut sender, _receiver) = tokio::sync::oneshot::channel();
        assert!(matches!(
            worker.handle(crate::Request::Restore, &mut sender).await,
            Reply::Blocked(Issue::ClearFailed)
        ));
        // No valid session for server logout. Local deletion is still required.
        item.update(b"invalid").unwrap();
        assert!(matches!(
            worker.sign_out(None).await,
            Reply::SignedOut(Some(Issue::LocalSignOut))
        ));
        assert!(item.read().unwrap().is_none());
        assert!(!worker.clear_pending);
    }

    #[tokio::test]
    async fn a_rate_limited_session_cannot_send_an_early_retry() {
        use crate::{AccountInfo, Session};
        use std::time::{Duration, Instant};
        let (store, _) = slot();
        let client = store.profile.client().unwrap();
        let rotation = Rotation::attach(&store, Uuid::from_u128(1), &client).unwrap();
        let mut session = Session::verified(
            client,
            AccountInfo {
                id: Uuid::from_u128(1),
                services: None,
                email: None,
                verified: true,
            },
            rotation,
        );
        session.retry_after = Some(Instant::now() + Duration::from_secs(60));
        assert!(matches!(session.listed().await, Err(Issue::RateLimited)));
    }

    #[test]
    fn rotations_are_atomic_and_old_callbacks_cannot_write_a_new_account() {
        let (store, item) = slot();
        let user = Uuid::from_u128(3);
        item.add(&store.encode(user, pair("initial")).unwrap())
            .unwrap();
        let writer = Rotation {
            storage: store.clone(),
            user,
            state: Mutex::new(Ok(())),
        };
        writer.write(pair("next"));
        writer.check().unwrap();
        let current = store.read().unwrap().unwrap();
        assert_eq!(&*current.access, "access-next");
        assert_eq!(&*current.refresh, "refresh-next");
        writer.close();
        store.forget().unwrap();
        let next_user = Uuid::from_u128(4);
        item.add(&store.encode(next_user, pair("second")).unwrap())
            .unwrap();
        writer.write(pair("late"));
        let current = store.read().unwrap().unwrap();
        assert_eq!(current.user, next_user);
        assert_eq!(&*current.refresh, "refresh-second");
    }

    #[test]
    fn interrupted_writes_fail_closed_and_do_not_recreate_missing_data() {
        for locked in [false, true] {
            let (store, item) = slot();
            let user = Uuid::from_u128(3);
            if locked {
                item.add(&store.encode(user, pair("initial")).unwrap())
                    .unwrap();
                *item.failure.lock().unwrap() = Some(Issue::Locked);
            }
            let writer = Rotation {
                storage: store.clone(),
                user,
                state: Mutex::new(Ok(())),
            };
            writer.write(pair("interrupted"));
            assert_eq!(writer.check(), Err(Issue::SaveFailed));
            *item.failure.lock().unwrap() = None;
            writer.write(pair("too-late"));
            let saved = store.read().unwrap();
            if locked {
                let saved = saved.unwrap();
                assert_eq!(&*saved.access, "access-initial");
                assert_eq!(&*saved.refresh, "refresh-initial");
            } else {
                assert!(saved.is_none());
            }
        }
    }
}
