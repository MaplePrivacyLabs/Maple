use super::*;
use crate::storage::tests::{FakeItem, slot};

const STORE: Uuid = Uuid::from_u128(49);
const USER: Uuid = Uuid::from_u128(3);
const HOST: &str = "abababababababababababababababababababababababababababababababab";
const OTHER: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
const SESSION: &str = "01234567-89AB-7DEF-8123-456789ABCDEF";
const GRANT: Window = [1; 16];

fn open(storage: &Storage, item: &Arc<FakeItem>) -> ControllerStore {
    ControllerStore::open(storage, USER, item.clone()).unwrap()
}

fn pair(store: &mut ControllerStore, host: &str) {
    store.reserve_attempt(host, GRANT).unwrap();
    store.remember_host_proof(host, GRANT).unwrap();
    store.confirm_host(host, GRANT).unwrap();
}

#[test]
#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn no_host_platform_fallback() {
    assert!(matches!(
        slot().0.controller(USER),
        Err(Issue::Configuration)
    ));
}

#[test]
fn a_dev_grant_is_scoped_to_the_packaged_channel() {
    let (mut storage, _) = slot();
    storage.profile = crate::Profile::hosted_dev(crate::Route::Dev).unwrap();
    let item = Arc::new(FakeItem::default());
    pair(&mut open(&storage, &item), HOST);
    assert_eq!(open(&storage, &item).peers()[HOST].host_grant, Some(GRANT));
    storage.profile = crate::Profile::hosted_dev(crate::Route::DevRelay).unwrap();
    assert!(matches!(
        ControllerStore::open(&storage, USER, item),
        Err(Issue::Identity)
    ));
}

#[test]
fn sign_out_only_deletes_the_session_and_scope_is_checked_before_reuse() {
    let (storage, tokens) = slot();
    tokens.add(b"synthetic").unwrap();
    let item = Arc::new(FakeItem::default());
    let mut store = open(&storage, &item);
    pair(&mut store, HOST);
    let key = Zeroizing::new(*store.key());
    drop(store);

    storage.forget().unwrap();
    assert!(tokens.read().unwrap().is_none());
    let store = open(&storage, &item);
    assert!(store.key() == &*key);
    assert_eq!(store.peers()[HOST].host_grant, Some(GRANT));
    drop(store);

    let original = item.read().unwrap().unwrap();
    let mut changed = storage.clone();
    changed.installation = Uuid::from_u128(4);
    assert!(matches!(
        ControllerStore::open(&changed, USER, item.clone()),
        Err(Issue::Identity)
    ));
    changed = storage.clone();
    changed.profile.project = Uuid::from_u128(5);
    assert!(matches!(
        ControllerStore::open(&changed, USER, item.clone()),
        Err(Issue::Identity)
    ));
    changed = storage.clone();
    changed.profile.route = crate::Route::Loopback(3001.try_into().unwrap());
    assert!(matches!(
        ControllerStore::open(&changed, USER, item.clone()),
        Err(Issue::Identity)
    ));
    for user in [Uuid::nil(), Uuid::from_u128(6)] {
        assert!(matches!(
            ControllerStore::open(&storage, user, item.clone()),
            Err(Issue::Identity)
        ));
    }
    assert!(item.read().unwrap().unwrap() == original);
    let fresh = open(&storage, &Arc::new(FakeItem::default()));
    assert!(fresh.key() != &*key && fresh.peers().is_empty());
}

#[test]
fn restart_never_reuses_a_window_or_promotes_unconfirmed_authority() {
    let (storage, _) = slot();
    let item = Arc::new(FakeItem::default());
    let mut store = open(&storage, &item);
    assert!(store.reserve_attempt(&HOST.to_uppercase(), GRANT).is_err());
    assert!(store.reserve_attempt("bad", GRANT).is_err());
    assert!(store.reserve_attempt(HOST, [0; 16]).is_err());
    store.reserve_attempt(HOST, GRANT).unwrap();
    drop(store);

    let mut store = open(&storage, &item);
    assert!(store.attempted(HOST, GRANT));
    assert!(store.reserve_attempt(HOST, GRANT).is_err());
    assert!(store.remember_host_proof(HOST, GRANT).is_err());
    assert!(store.peers().is_empty());
    let window = [2; 16];
    store.reserve_attempt(HOST, window).unwrap();
    assert!(store.remember_host_proof(OTHER, window).is_err());
    assert!(store.remember_host_proof(HOST, GRANT).is_err());
    store.remember_host_proof(HOST, window).unwrap();
    drop(store);

    let mut store = open(&storage, &item);
    assert_eq!(store.peers()[HOST].pending_confirmation, Some(window));
    assert_eq!(store.peers()[HOST].host_grant, None);
    assert!(
        store
            .begin_send(HOST, window, SESSION, STORE, Uuid::new_v4())
            .is_err()
    );
    assert!(store.reserve_attempt(HOST, [3; 16]).is_err());
    assert!(store.confirm_host(OTHER, window).is_err());
    assert!(store.confirm_host(HOST, GRANT).is_err());
    store.confirm_host(HOST, window).unwrap();
    assert!(store.confirm_host(HOST, window).is_err());
    assert_eq!(store.peers()[HOST].host_grant, Some(window));
    store.reserve_attempt(HOST, [3; 16]).unwrap();
    store.forget(HOST).unwrap();
    assert!(store.remember_host_proof(HOST, [3; 16]).is_err());
    drop(store);

    let mut store = open(&storage, &item);
    assert!(store.peers().is_empty());
    for used in [GRANT, window, [3; 16]] {
        assert!(store.reserve_attempt(HOST, used).is_err());
    }
}

#[test]
fn one_unresolved_send_per_host_survives_restart_until_exact_acknowledgement() {
    let (storage, _) = slot();
    let item = Arc::new(FakeItem::default());
    let mut store = open(&storage, &item);
    pair(&mut store, HOST);
    pair(&mut store, OTHER);
    assert!(
        store
            .begin_send(HOST, [2; 16], SESSION, STORE, Uuid::new_v4())
            .is_err()
    );
    for invalid in ["", "a title", "/private/example", &SESSION.replace('-', "")] {
        assert!(
            store
                .begin_send(HOST, GRANT, invalid, STORE, Uuid::new_v4())
                .is_err()
        );
    }
    let first = store
        .begin_send(HOST, GRANT, SESSION, STORE, Uuid::new_v4())
        .unwrap();
    assert_eq!(first.get_version_num(), 4);
    drop(store);

    let mut store = open(&storage, &item);
    let saved = store.uncertain(HOST).unwrap();
    assert_eq!(saved.id, first);
    assert_eq!(saved.host, HOST);
    assert_eq!(saved.grant, GRANT);
    assert_eq!(saved.session_id, SESSION);
    assert!(
        store
            .begin_send(HOST, GRANT, SESSION, STORE, Uuid::new_v4())
            .is_err()
    );
    assert!(store.reserve_attempt(HOST, [2; 16]).is_err());
    assert!(store.forget(HOST).is_err());
    let other = store
        .begin_send(OTHER, GRANT, SESSION, STORE, Uuid::new_v4())
        .unwrap();
    assert!(store.resolve_send(HOST, other).is_err());
    assert!(store.resolve_send(OTHER, first).is_err());
    store.resolve_send(HOST, first).unwrap();
    let second = store
        .begin_send(HOST, GRANT, SESSION, STORE, Uuid::new_v4())
        .unwrap();
    assert_ne!(first, second);
    assert!(store.resolve_send(HOST, first).is_err());
    store.resolve_send(HOST, second).unwrap();
    store.forget(HOST).unwrap();
    drop(store);

    let store = open(&storage, &item);
    assert!(!store.peers().contains_key(HOST));
    assert_eq!(store.uncertain(OTHER).unwrap().id, other);
}

#[test]
fn failed_writes_never_publish_a_transition_or_recreate_a_missing_slot() {
    let (storage, _) = slot();
    let item = Arc::new(FakeItem::default());
    let mut store = open(&storage, &item);
    let lock = |issue| *item.failure.lock().unwrap() = issue;
    lock(Some(Issue::Locked));
    assert_eq!(store.reserve_attempt(HOST, GRANT), Err(Issue::Locked));
    assert!(!store.attempted(HOST, GRANT));
    lock(None);
    store.reserve_attempt(HOST, GRANT).unwrap();
    lock(Some(Issue::Locked));
    assert_eq!(store.remember_host_proof(HOST, GRANT), Err(Issue::Locked));
    assert!(store.peers().is_empty());
    lock(None);
    store.remember_host_proof(HOST, GRANT).unwrap();
    lock(Some(Issue::Locked));
    assert_eq!(store.confirm_host(HOST, GRANT), Err(Issue::Locked));
    assert_eq!(store.peers()[HOST].host_grant, None);
    lock(None);
    store.confirm_host(HOST, GRANT).unwrap();
    lock(Some(Issue::Locked));
    assert_eq!(store.forget(HOST), Err(Issue::Locked));
    assert_eq!(
        store.begin_send(HOST, GRANT, SESSION, STORE, Uuid::new_v4()),
        Err(Issue::Locked)
    );
    assert!(store.uncertain(HOST).is_none());
    lock(None);
    let id = store
        .begin_send(HOST, GRANT, SESSION, STORE, Uuid::new_v4())
        .unwrap();
    item.delete().unwrap();
    assert_eq!(store.resolve_send(HOST, id), Err(Issue::Storage));
    assert_eq!(store.uncertain(HOST).unwrap().id, id);
    assert!(item.read().unwrap().is_none());
}

#[test]
fn corrupt_or_locked_records_are_never_replaced() {
    let (storage, _) = slot();
    let item = Arc::new(FakeItem::default());
    *item.failure.lock().unwrap() = Some(Issue::Locked);
    assert!(matches!(
        ControllerStore::open(&storage, USER, item.clone()),
        Err(Issue::Locked)
    ));
    *item.failure.lock().unwrap() = None;
    let mut store = open(&storage, &item);
    pair(&mut store, HOST);
    store
        .begin_send(HOST, GRANT, SESSION, STORE, Uuid::new_v4())
        .unwrap();
    let original = store.record;
    let reject = |bytes: &[u8]| {
        item.update(bytes).unwrap();
        assert!(matches!(
            ControllerStore::open(&storage, USER, item.clone()),
            Err(Issue::Identity)
        ));
        assert!(item.read().unwrap().unwrap().as_slice() == bytes);
    };
    reject(b"{");
    reject(&vec![0; MAX_BYTES + 1]);
    let mut incomplete = original.encode().unwrap();
    let field = "\"pending_confirmation\":null,";
    let start = std::str::from_utf8(&incomplete)
        .unwrap()
        .find(field)
        .unwrap();
    incomplete.drain(start..start + field.len());
    reject(&incomplete);

    fn send(record: &mut Record) -> &mut UncertainSend {
        record
            .peers
            .get_mut(HOST)
            .unwrap()
            .uncertain
            .as_mut()
            .unwrap()
    }
    for corrupt in [
        |r: &mut Record| r.version += 1,
        |r: &mut Record| r.channel = "dev".into(),
        |r: &mut Record| r.key.fill(0),
        |r: &mut Record| r.attempts.clear(),
        |r: &mut Record| r.attempts.get_mut(HOST).unwrap().push(GRANT),
        |r: &mut Record| r.peers.get_mut(HOST).unwrap().pending_confirmation = Some(GRANT),
        |r: &mut Record| send(r).host = OTHER.into(),
        |r: &mut Record| send(r).grant = [2; 16],
        |r: &mut Record| send(r).id = Uuid::nil(),
    ] {
        let mut damaged = original.clone();
        corrupt(&mut damaged);
        reject(&damaged.encode().unwrap());
    }
}

#[test]
fn full_attempt_history_fails_closed_but_leaves_room_for_confirmations_and_sends() {
    let (storage, _) = slot();
    let item = Arc::new(FakeItem::default());
    let mut store = open(&storage, &item);
    let mut windows = vec![[255; 16]; MAX_ATTEMPTS / MAX_HOSTS];
    for (i, window) in windows.iter_mut().enumerate() {
        window[0] -= i as u8;
    }
    let hosts: Vec<_> = (0..MAX_HOSTS).map(|i| format!("{i:064x}")).collect();
    for host in &hosts {
        for &window in &windows {
            store.reserve_attempt(host, window).unwrap();
        }
        store
            .remember_host_proof(host, *windows.last().unwrap())
            .unwrap();
    }
    let grant = *windows.last().unwrap();
    for host in &hosts {
        store.confirm_host(host, grant).unwrap();
        store
            .begin_send(host, grant, SESSION, STORE, Uuid::new_v4())
            .unwrap();
    }
    drop(store);
    let mut store = open(&storage, &item);
    let first = &hosts[0];
    store
        .resolve_send(first, store.uncertain(first).unwrap().id)
        .unwrap();
    store.forget(first).unwrap();
    assert!(store.reserve_attempt(first, [42; 16]).is_err());
    assert!(store.reserve_attempt(HOST, [42; 16]).is_err());
    assert!(store.attempted(first, windows[0]));
    assert!(!store.attempted(first, [42; 16]));
}
