use std::sync::Arc;

use pi_ai::{Content, Message, UserMessage};
use pi_coding_agent::SessionMessage;

use super::*;

const PARENT: &str = "00000000-0000-7000-8000-000000000001";
const CHILD: &str = "00000000-0000-7000-8000-000000000002";
const OTHER: &str = "00000000-0000-7000-8000-000000000003";
const NOTE: &str = "Child history";

struct Fixture {
    directory: tempfile::TempDir,
    store: Arc<Store>,
    account: AccountId,
    root: String,
}

impl Fixture {
    fn new() -> Self {
        Self::open(false)
    }

    fn open(keyed: bool) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().to_str().unwrap().to_owned();
        let store = Self::open_store(&directory, keyed);
        let account = store.upsert_account("child-task-fixture", 1).unwrap();
        store
            .create_task(
                account,
                &NewTask {
                    uuid: PARENT.into(),
                    project_root: root.clone(),
                    kind: TaskKind::Desktop,
                    title: "Parent".into(),
                    provisional: false,
                    model: None,
                    created_ms: 1,
                },
            )
            .unwrap();
        store
            .create_child_task(account, PARENT, CHILD, "fixture-model", 2)
            .unwrap();
        let mut child = store
            .load_child_session(account, PARENT, CHILD, SessionLoad::Full)
            .unwrap()
            .into_manager(&root);
        child.append_message(SessionMessage::Llm(Message::User(UserMessage {
            content: vec![Content::text(NOTE)],
            timestamp: 3,
        })));
        child.flush().unwrap();
        Self {
            directory,
            store,
            account,
            root,
        }
    }

    fn open_store(directory: &tempfile::TempDir, keyed: bool) -> Arc<Store> {
        let paths = StorePaths::new(directory.path().join("store"));
        let store = if keyed {
            Store::open_keyed(paths, keys::LockedKey::from_bytes([0x51; 32]).unwrap())
        } else {
            Store::open(paths)
        };
        Arc::new(store.unwrap())
    }

    fn state(&self, state: TaskState) {
        self.store
            .update_task(
                self.account,
                PARENT,
                &TaskPatch {
                    state: Some(state),
                    ..Default::default()
                },
            )
            .unwrap()
            .unwrap();
    }

    fn expose_parent_history(&self) {
        self.store
            .refresh_task_facts(
                self.account,
                PARENT,
                &TaskFacts {
                    message_count: 1,
                    ..Default::default()
                },
            )
            .unwrap();
    }
}

#[test]
fn compatibility_task_pages_and_explicit_batches_hide_children() {
    let f = Fixture::new();
    let all = f.store.all_tasks_page(f.account, None, None, 10).unwrap();
    assert_eq!(
        all.tasks
            .into_iter()
            .map(|task| task.uuid)
            .collect::<Vec<_>>(),
        [PARENT]
    );
    let page = f
        .store
        .list_tasks(
            f.account,
            &TaskQuery {
                section: TaskSection::Recent,
                project: None,
                pins: PinFilter::Ignore,
                cursor: None,
                limit: 10,
            },
        )
        .unwrap();
    assert_eq!(
        page.tasks
            .into_iter()
            .map(|task| task.uuid)
            .collect::<Vec<_>>(),
        [PARENT]
    );
    let fetched = f
        .store
        .get_tasks(f.account, &[CHILD.into(), PARENT.into()])
        .unwrap();
    assert_eq!(
        fetched
            .into_iter()
            .map(|task| task.uuid)
            .collect::<Vec<_>>(),
        [PARENT]
    );
}

#[test]
fn local_and_paired_navigation_hide_children_in_pages_groups_and_explicit_batches() {
    let f = Fixture::new();
    f.expose_parent_history();
    let query = NavigationTaskQuery {
        section: TaskSection::State(TaskState::Active),
        project: Some(f.root.clone()),
        pins: PinFilter::Ignore,
        cursor: None,
        limit: 10,
    };
    for transport in [PageTransport::Local, PageTransport::Remote] {
        let page = f
            .store
            .list_task_summaries(f.account, &query, transport)
            .unwrap();
        assert_eq!(
            page.tasks
                .into_iter()
                .map(|task| task.uuid)
                .collect::<Vec<_>>(),
            [PARENT]
        );
        let page = f
            .store
            .get_task_summaries(f.account, &[CHILD.into(), PARENT.into()], transport)
            .unwrap();
        assert_eq!(
            page.tasks
                .into_iter()
                .map(|task| task.uuid)
                .collect::<Vec<_>>(),
            [PARENT]
        );
        let group = f
            .store
            .list_project_group_summaries(
                f.account,
                &NavigationGroupQuery {
                    limit_groups: 10,
                    per_project: 10,
                    cursor: None,
                },
                transport,
            )
            .unwrap();
        assert_eq!(group.groups.len(), 1);
        assert_eq!(group.groups[0].tasks.len(), 1);
        assert_eq!(group.groups[0].tasks[0].uuid, PARENT);
    }
}

#[test]
fn searches_hide_children_even_when_their_title_or_project_matches() {
    let f = Fixture::new();
    f.expose_parent_history();
    let tasks = f
        .store
        .search_tasks(f.account, "subagent", std::slice::from_ref(&f.root), 10)
        .unwrap();
    assert_eq!(
        tasks.into_iter().map(|task| task.uuid).collect::<Vec<_>>(),
        [PARENT]
    );
    let query = NavigationSearchQuery {
        text: "subagent".into(),
        project: None,
        project_roots: vec![f.root.clone()],
        cursor: None,
        limit: 10,
    };
    let tasks = f
        .store
        .search_task_summaries(f.account, &query, PageTransport::Remote)
        .unwrap()
        .tasks;
    assert_eq!(
        tasks.into_iter().map(|task| task.uuid).collect::<Vec<_>>(),
        [PARENT]
    );
}

#[test]
fn hidden_history_does_not_list_a_project_without_visible_history() {
    let f = Fixture::new();
    assert!(
        f.store
            .listed_project(f.account, &f.root)
            .unwrap()
            .is_none()
    );
    assert!(f.store.recent_projects(f.account, 10).unwrap().is_empty());
    assert!(
        f.store
            .project_groups(f.account, None, 10)
            .unwrap()
            .projects
            .is_empty()
    );
    assert!(
        f.store
            .navigation_projects(f.account, None, 10, PageTransport::Remote)
            .unwrap()
            .projects
            .is_empty()
    );
}

#[test]
fn archive_queries_exclude_children_and_restore_follows_the_parent() {
    let f = Fixture::new();
    f.expose_parent_history();
    let candidates = f
        .store
        .archive_project_candidates(f.account, &f.root, None, 10)
        .unwrap();
    assert_eq!(candidates.task_ids, [PARENT]);
    f.state(TaskState::Archived);
    let child_state = || {
        f.store
            .read(|tx| {
                Ok(
                    tx.query_row("SELECT state FROM tasks WHERE uuid=?1", [CHILD], |row| {
                        row.get::<_, String>(0)
                    })?,
                )
            })
            .unwrap()
    };
    assert_eq!(child_state(), "archived");
    assert_eq!(
        f.store
            .project_groups(f.account, None, 10)
            .unwrap()
            .archived_count,
        1
    );
    let groups = f
        .store
        .list_project_group_summaries(
            f.account,
            &NavigationGroupQuery {
                limit_groups: 10,
                per_project: 10,
                cursor: None,
            },
            PageTransport::Remote,
        )
        .unwrap();
    assert_eq!(groups.archived_count, 1);
    let archived = f
        .store
        .list_tasks(
            f.account,
            &TaskQuery {
                section: TaskSection::State(TaskState::Archived),
                project: None,
                pins: PinFilter::Ignore,
                cursor: None,
                limit: 10,
            },
        )
        .unwrap();
    assert_eq!(
        archived
            .tasks
            .into_iter()
            .map(|task| task.uuid)
            .collect::<Vec<_>>(),
        [PARENT]
    );
    f.state(TaskState::Settled);
    assert_eq!(child_state(), "active");
}

#[test]
fn child_tasks_require_a_live_top_level_parent_in_the_same_account() {
    let f = Fixture::new();
    let other_account = f.store.upsert_account("other", 1).unwrap();
    for (account, parent) in [
        (f.account, CHILD),
        (f.account, OTHER),
        (other_account, PARENT),
    ] {
        assert_eq!(
            f.store
                .create_child_task(account, parent, OTHER, "model", 1),
            Err(StoreError::NotFound)
        );
    }
    f.state(TaskState::Archived);
    assert_eq!(
        f.store
            .create_child_task(f.account, PARENT, OTHER, "model", 1),
        Err(StoreError::NotFound)
    );
    f.store.mark_task_deleted(f.account, PARENT, 4).unwrap();
    assert_eq!(
        f.store
            .create_child_task(f.account, PARENT, OTHER, "model", 1),
        Err(StoreError::NotFound)
    );
}

#[test]
fn an_acp_task_cannot_have_children() {
    let f = Fixture::new();
    f.store
        .create_task(
            f.account,
            &NewTask {
                uuid: OTHER.into(),
                project_root: f.root.clone(),
                kind: TaskKind::Acp,
                title: "ACP session".into(),
                provisional: false,
                model: None,
                created_ms: 1,
            },
        )
        .unwrap();
    let child = "00000000-0000-7000-8000-000000000004";
    assert_eq!(
        f.store
            .create_child_task(f.account, OTHER, child, "model", 2),
        Err(StoreError::NotFound)
    );
    assert!(!f.store.child_task_exists(f.account, OTHER, child).unwrap());
}

#[test]
fn erasing_an_account_keeps_its_children_until_confirmed_then_collects_them() {
    const GENERATION: &str = "erase-children";
    let f = Fixture::new();
    f.store
        .begin_account_deletion(f.account, GENERATION, 5)
        .unwrap();
    assert_eq!(
        f.store
            .create_child_task(f.account, PARENT, OTHER, "model", 6),
        Err(StoreError::Conflict)
    );
    assert_eq!(
        f.store.discard_child_task(f.account, PARENT, CHILD),
        Err(StoreError::Conflict)
    );
    assert!(f.store.child_task_exists(f.account, PARENT, CHILD).unwrap());

    f.store
        .confirm_account_deletion(f.account, GENERATION)
        .unwrap();
    assert!(!f.store.child_task_exists(f.account, PARENT, CHILD).unwrap());
    let deleted = f.store.deleted_tasks(10).unwrap();
    assert_eq!(
        deleted
            .iter()
            .map(|row| row.uuid.as_str())
            .collect::<Vec<_>>(),
        [CHILD, PARENT]
    );
    for id in [CHILD, PARENT] {
        while !f.store.collect_task_step(f.account, id).unwrap().done {}
    }
    while !f.store.collect_account_step(f.account).unwrap().done {}
    assert!(f.store.deleted_tasks(10).unwrap().is_empty());
    assert!(f.store.account_id("child-task-fixture").unwrap().is_none());
}

#[test]
fn hidden_tasks_cannot_be_opened_or_mutated_as_user_tasks() {
    let f = Fixture::new();
    assert!(f.store.task(f.account, CHILD).unwrap().is_none());
    assert!(
        f.store
            .load_session(f.account, CHILD, SessionLoad::Full)
            .is_err()
    );
    assert!(f.store.task_facts(f.account, CHILD).is_err());
    assert!(f.store.task_history_stamp(f.account, CHILD).is_err());
    let request = OpenTaskPageRequest {
        task: CHILD.into(),
        limit_rows: None,
        limit_bytes: None,
    };
    assert!(
        f.store
            .open_task_page(f.account, &request, PageTransport::Remote)
            .is_err()
    );
    let patch = TaskPatch {
        state: Some(TaskState::Archived),
        title: Some("Rename".into()),
        ..Default::default()
    };
    assert!(
        f.store
            .update_task(f.account, CHILD, &patch)
            .unwrap()
            .is_none()
    );
    assert!(!f.store.set_task_pinned(f.account, CHILD, true, 3).unwrap());
    assert!(!f.store.mark_task_deleted(f.account, CHILD, 3).unwrap());
    assert!(
        f.store
            .attachment_upload_status(f.account, CHILD, "child-probe")
            .is_err()
    );
    assert!(
        f.store
            .read_task_file(f.account, CHILD, "file.txt", 0, 1, None)
            .is_err()
    );
}

#[test]
fn child_source_reopens_and_is_collected_in_plain_and_keyed_stores() {
    for keyed in [false, true] {
        let Fixture {
            directory,
            store,
            account,
            root,
        } = Fixture::open(keyed);
        drop(store);
        let store = Fixture::open_store(&directory, keyed);
        let child = store
            .load_child_session(account, PARENT, CHILD, SessionLoad::Full)
            .unwrap()
            .into_manager(&root);
        let projection = child.projection();
        assert!(projection.messages.iter().any(|message| matches!(message,
            SessionMessage::Llm(Message::User(user)) if user.content == [Content::text(NOTE)]
        )));
        assert!(!store.child_task_exists(account, OTHER, CHILD).unwrap());
        store.mark_task_deleted(account, PARENT, 4).unwrap();
        assert!(!store.child_task_exists(account, PARENT, CHILD).unwrap());
        let tasks = store.deleted_tasks(10).unwrap();
        assert_eq!(
            tasks
                .iter()
                .map(|row| row.uuid.as_str())
                .collect::<Vec<_>>(),
            [CHILD, PARENT]
        );
        for id in [CHILD, PARENT] {
            while !store.collect_task_step(account, id).unwrap().done {}
        }
        assert!(store.deleted_tasks(10).unwrap().is_empty());
    }
}

#[test]
fn hidden_child_tasks_do_not_write_unused_timeline_rows() {
    let f = Fixture::new();
    let count: i64 = f
        .store
        .read(|tx| {
            let child_id: i64 = tx.query_row(
                "SELECT id FROM tasks WHERE account_id=?1 AND uuid=?2",
                params![f.account.0, CHILD],
                |row| row.get(0),
            )?;
            Ok(tx.query_row(
                "SELECT COUNT(*) FROM timeline_rows WHERE task_id=?1",
                [child_id],
                |row| row.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn nested_child_tasks_respect_max_depth_and_cascade_archive_restore_delete_and_gc() {
    const DEPTH_2: &str = "00000000-0000-7000-8000-000000000022";
    const DEPTH_3: &str = "00000000-0000-7000-8000-000000000033";
    const DEPTH_4: &str = "00000000-0000-7000-8000-000000000044";

    let f = Fixture::new();

    // Default max_depth = 1 refuses depth-2.
    assert_eq!(
        f.store
            .create_child_task_with_max_depth(f.account, CHILD, DEPTH_2, "model", 1, 10),
        Err(StoreError::NotFound)
    );
    // max_depth = 2 allows depth-2 and refuses depth-3.
    f.store
        .create_child_task_with_max_depth(f.account, CHILD, DEPTH_2, "model", 2, 10)
        .unwrap();
    assert_eq!(
        f.store
            .create_child_task_with_max_depth(f.account, DEPTH_2, DEPTH_3, "model", 2, 11),
        Err(StoreError::NotFound)
    );
    // max_depth = 3 allows depth-3 and refuses depth-4 (store structural cap is 3).
    f.store
        .create_child_task_with_max_depth(f.account, DEPTH_2, DEPTH_3, "model", 3, 12)
        .unwrap();
    assert_eq!(
        f.store
            .create_child_task_with_max_depth(f.account, DEPTH_3, DEPTH_4, "model", 4, 13),
        Err(StoreError::NotFound)
    );

    // Depth-2 and depth-3 sessions open, append entries, and stay hidden from task lists.
    for (parent, child, text) in [
        (CHILD, DEPTH_2, "Depth 2 history"),
        (DEPTH_2, DEPTH_3, "Depth 3 history"),
    ] {
        assert!(f.store.child_task_exists(f.account, parent, child).unwrap());
        let mut session = f
            .store
            .load_child_session(f.account, parent, child, SessionLoad::Full)
            .unwrap()
            .into_manager(&f.root);
        session.append_message(SessionMessage::Llm(Message::User(UserMessage {
            content: vec![Content::text(text)],
            timestamp: 15,
        })));
        session.flush().unwrap();
    }
    let listed = f.store.all_tasks_page(f.account, None, None, 10).unwrap();
    assert_eq!(
        listed
            .tasks
            .into_iter()
            .map(|task| task.uuid)
            .collect::<Vec<_>>(),
        [PARENT]
    );

    // Archive and restore cascade across depth 1, 2, and 3.
    let states = || -> Vec<String> {
        f.store
            .read(|tx| {
                Ok([CHILD, DEPTH_2, DEPTH_3]
                    .into_iter()
                    .map(|uuid| {
                        tx.query_row("SELECT state FROM tasks WHERE uuid=?1", [uuid], |row| {
                            row.get(0)
                        })
                    })
                    .collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap()
    };
    f.state(TaskState::Archived);
    assert_eq!(states(), ["archived", "archived", "archived"]);
    f.state(TaskState::Active);
    assert_eq!(states(), ["active", "active", "active"]);

    // Deleting the root tombstones the entire subtree, and bounded GC returns
    // leaves before parents so collection drains depth 3 -> 2 -> 1 -> 0 cleanly.
    assert!(f.store.mark_task_deleted(f.account, PARENT, 20).unwrap());
    let deleted = f.store.deleted_tasks(10).unwrap();
    assert_eq!(
        deleted
            .iter()
            .map(|row| row.uuid.as_str())
            .collect::<Vec<_>>(),
        [DEPTH_3, DEPTH_2, CHILD, PARENT]
    );
    let batch = f.store.deleted_tasks_for_collection(10).unwrap();
    assert_eq!(
        batch
            .iter()
            .map(|row| row.uuid.as_str())
            .collect::<Vec<_>>(),
        [DEPTH_3, DEPTH_2, CHILD, PARENT]
    );
    for item in batch {
        while !f
            .store
            .collect_task_step(item.account, &item.uuid)
            .expect("leaf-first order should avoid Busy errors")
            .done
        {}
    }
    assert!(
        f.store.deleted_tasks(10).unwrap().is_empty(),
        "bounded GC should collect depth 3 -> 2 -> 1 -> 0 without wedging"
    );
}
