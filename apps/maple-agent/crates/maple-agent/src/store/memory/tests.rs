use super::*;
use crate::store::{NewTask, StorePaths, TaskKind, keys::LockedKey};
use std::path::Path;

fn open(root: &Path, keyed: bool) -> Store {
    let paths = StorePaths::new(root);
    if keyed {
        Store::open_keyed(paths, LockedKey::from_bytes([7; 32]).unwrap()).unwrap()
    } else {
        Store::open(paths).unwrap()
    }
}

pub(in crate::store) fn enable_notes(store: &Store, account: AccountId) {
    store
        .set_account_setting(
            account,
            TOOLS_SETTING,
            &serde_json::json!({"version":1,"tools":{"global_memory":true,"session_memory":true}}),
            1,
        )
        .unwrap();
}

fn task(store: &Store, account: AccountId, root: &Path) -> String {
    store
        .create_task(
            account,
            &NewTask {
                uuid: Uuid::new_v4().to_string(),
                project_root: root.to_str().unwrap().to_owned(),
                kind: TaskKind::Desktop,
                title: "Memory test".into(),
                provisional: false,
                model: None,
                created_ms: 1,
            },
        )
        .unwrap()
        .uuid
}

#[test]
fn visibility_and_corrections_survive_reopen_in_plain_and_keyed_stores() {
    use MemoryScope::{Global, Session};
    for keyed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let store = open(dir.path(), keyed);
        let account = store.upsert_account("alice", 1).unwrap();
        let other = store.upsert_account("bob", 1).unwrap();
        enable_notes(&store, account);
        enable_notes(&store, other);
        let root = dir.path().join("one");
        let first = task(&store, account, &root);
        let sibling = task(&store, account, &root);
        let unrelated = task(&store, account, &dir.path().join("two"));
        let foreign = task(&store, other, &root);

        let global = store
            .create_memory(account, &first, Global, "Short answers")
            .unwrap();
        let session = store
            .create_memory(account, &first, Session, "# SQLite\nChosen for offline use")
            .unwrap();
        drop(store);
        let store = open(dir.path(), keyed);

        assert_eq!(
            store
                .list_memories(account, &unrelated, Global, "", 1)
                .unwrap(),
            std::slice::from_ref(&global)
        );
        assert_eq!(
            store
                .read_memory(account, &sibling, Session, &session.id)
                .unwrap(),
            Some(session.clone())
        );
        assert_eq!(
            store
                .list_memories(account, &sibling, Session, "sqlite", 1)
                .unwrap(),
            std::slice::from_ref(&session)
        );

        for (actor, caller, scope, id) in [
            (account, &unrelated, Session, &session.id),
            (other, &foreign, Session, &session.id),
            (other, &foreign, Global, &global.id),
            (account, &first, Global, &session.id),
            (account, &first, Session, &global.id),
        ] {
            assert_eq!(store.read_memory(actor, caller, scope, id).unwrap(), None);
            assert_eq!(
                store
                    .update_memory(actor, caller, scope, id, "wrong scope")
                    .unwrap(),
                None
            );
            assert!(!store.delete_memory(actor, caller, scope, id).unwrap());
        }
        assert!(
            store
                .list_memories(other, &foreign, Global, "", 50)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .list_memories(account, &unrelated, Session, "", 50)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .create_memory(other, &first, Global, "wrong caller")
                .unwrap_err(),
            StoreError::NotFound,
        );

        let edited = store
            .update_memory(account, &sibling, Session, &session.id, "ÜBER 100%")
            .unwrap()
            .unwrap();
        assert_eq!(edited.session_id.as_deref(), Some(first.as_str()));
        assert_eq!(
            store
                .list_memories(account, &first, Session, "über 100%", 1)
                .unwrap(),
            [edited]
        );
        assert!(
            store
                .list_memories(account, &first, Session, "sqlite", 1)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .list_memories(account, &first, Session, "_", 1)
                .unwrap()
                .is_empty()
        );
        assert!(
            store
                .delete_memory(account, &sibling, Session, &session.id)
                .unwrap()
        );
        assert!(
            !store
                .delete_memory(account, &sibling, Session, &session.id)
                .unwrap()
        );
        assert!(
            store
                .list_memories(account, &first, Session, "", 1)
                .unwrap()
                .is_empty()
        );
    }
}

#[test]
fn deleting_the_source_task_then_its_account_removes_only_owned_notes() {
    use MemoryScope::{Global, Session};
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path(), false);
    let alice = store.upsert_account("alice", 1).unwrap();
    let bob = store.upsert_account("bob", 1).unwrap();
    enable_notes(&store, alice);
    enable_notes(&store, bob);
    let source = task(&store, alice, dir.path());
    let sibling = task(&store, alice, dir.path());
    let foreign = task(&store, bob, dir.path());
    let global = store
        .create_memory(alice, &source, Global, "Global A")
        .unwrap();
    let session = store
        .create_memory(alice, &source, Session, "Session A")
        .unwrap();
    let survivor = store
        .create_memory(bob, &foreign, Global, "Global B")
        .unwrap();

    store.mark_task_deleted(alice, &source, 2).unwrap();
    assert!(
        store
            .read_memory(alice, &sibling, Session, &session.id)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        store
            .read_memory(alice, &source, Global, &global.id)
            .unwrap_err(),
        StoreError::NotFound,
    );
    while !store.collect_task_step(alice, &source).unwrap().done {}
    assert_eq!(
        store
            .read_memory(alice, &sibling, Global, &global.id)
            .unwrap(),
        Some(global.clone())
    );

    let generation = Uuid::new_v4().to_string();
    store.begin_account_deletion(alice, &generation, 3).unwrap();
    assert_eq!(
        store
            .create_memory(alice, &sibling, Session, "blocked")
            .unwrap_err(),
        StoreError::Conflict
    );
    store.confirm_account_deletion(alice, &generation).unwrap();
    while !store.collect_task_step(alice, &sibling).unwrap().done {}
    while !store.collect_account_step(alice).unwrap().done {}
    assert_eq!(
        store.list_memories(bob, &foreign, Global, "", 50).unwrap(),
        [survivor]
    );
    let count: i64 = store
        .read(|tx| Ok(tx.query_row("SELECT count(*) FROM memories", [], |row| row.get(0))?))
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn validates_markdown_query_and_page_bounds_before_storage() {
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path(), false);
    let account = store.upsert_account("alice", 1).unwrap();
    enable_notes(&store, account);
    let task = task(&store, account, dir.path());
    let scope = MemoryScope::Session;
    for body in [
        "  \n",
        "embedded\0nul",
        &"a".repeat(MAX_MEMORY_BODY_BYTES + 1),
    ] {
        assert_eq!(
            store
                .create_memory(account, &task, scope, body)
                .unwrap_err(),
            StoreError::InvalidInput
        );
    }
    store
        .create_memory(account, &task, scope, &"a".repeat(MAX_MEMORY_BODY_BYTES))
        .unwrap();
    assert_eq!(
        store
            .list_memories(account, &task, scope, "", MAX_MEMORY_ROWS + 1)
            .unwrap_err(),
        StoreError::InvalidInput
    );
    assert_eq!(
        store
            .list_memories(
                account,
                &task,
                scope,
                &"a".repeat(MAX_MEMORY_QUERY_BYTES + 1),
                1
            )
            .unwrap_err(),
        StoreError::InvalidInput
    );
}

#[test]
fn a_revoked_scope_denies_every_operation_and_preserves_saved_notes() {
    use MemoryScope::{Global, Session};
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path(), false);
    let account = store.upsert_account("alice", 1).unwrap();
    let task = task(&store, account, dir.path());
    assert_eq!(
        store.create_memory(account, &task, Global, "default off"),
        Err(StoreError::Conflict)
    );
    enable_notes(&store, account);
    let note = store.create_memory(account, &task, Global, "keep").unwrap();
    store
        .set_account_setting(
            account,
            TOOLS_SETTING,
            &serde_json::json!({"version":1,"tools":{"session_memory":true}}),
            2,
        )
        .unwrap();
    assert_eq!(
        store.create_memory(account, &task, Global, "late"),
        Err(StoreError::Conflict)
    );
    assert_eq!(
        store.read_memory(account, &task, Global, &note.id),
        Err(StoreError::Conflict)
    );
    assert_eq!(
        store.list_memories(account, &task, Global, "", 1),
        Err(StoreError::Conflict)
    );
    assert_eq!(
        store.update_memory(account, &task, Global, &note.id, "late"),
        Err(StoreError::Conflict)
    );
    assert_eq!(
        store.delete_memory(account, &task, Global, &note.id),
        Err(StoreError::Conflict)
    );
    store
        .create_memory(account, &task, Session, "other switch is on")
        .unwrap();

    store
        .set_account_setting(
            account,
            TOOLS_SETTING,
            &serde_json::json!({"version":999,"tools":{"global_memory":true}}),
            3,
        )
        .unwrap();
    assert_eq!(
        store.delete_memory(account, &task, Global, &note.id),
        Err(StoreError::Conflict)
    );
    enable_notes(&store, account);
    assert_eq!(
        store.list_memories(account, &task, Global, "", 50).unwrap(),
        [note]
    );
}
