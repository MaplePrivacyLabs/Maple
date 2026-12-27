use super::*;
use crate::storage::{Item, tests::FakeItem};
use pi_ai::UserMessage;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("work-chats-{}", Uuid::new_v4())))
    }

    fn chats(&self) -> Chats {
        Chats::temporary(&self.0)
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn user(text: &str) -> SessionMessage {
    Message::User(UserMessage::text(text)).into()
}

fn create(chats: &Chats) -> SessionManager {
    let id = SessionManager::new_id();
    chats.create(&id, "private-title", "private-model").unwrap()
}

#[test]
fn preserves_pi_tree_and_interrupted_turn_without_any_plaintext_files() {
    let sandbox = Sandbox::new();
    let chats = sandbox.chats();
    let mut session = create(&chats);
    let id = session.id().to_owned();
    assert!(chats.open(&id).unwrap().entries().is_empty());
    session.append_model_change("maple", "private-model");
    let root = session.append_message(user("private-message"));
    session.append_custom_entry(
        "metadata",
        Some(serde_json::json!({"marker":"private-opaque"})),
    );
    session.set_leaf(&root).unwrap();
    let branch = session.append_message(user("other branch"));
    session
        .append_label(&branch, Some("private-label".to_owned()))
        .unwrap();
    session.append_compaction(
        "private-summary".to_owned(),
        Some(branch),
        10,
        None,
        None,
        false,
    );
    assert!(session.take_persist_error().is_none());
    assert!(!session.has_unpersisted());
    let expected = session.entries().to_owned();
    let header = session.header().clone();
    drop(session);
    for entry in fs::read_dir(&chats.0.root).unwrap() {
        let path = entry.unwrap().path();
        let data = fs::read(&path).unwrap();
        assert!(!path.to_string_lossy().contains(&id));
        for marker in [id.as_str(), "private-"] {
            assert!(!data.windows(marker.len()).any(|w| w == marker.as_bytes()));
        }
    }
    drop(chats);
    let chats = sandbox.chats();
    let mut reopened = chats.open(&id).unwrap();
    assert_eq!(reopened.header(), &header);
    assert_eq!(reopened.entries(), expected);
    let summary = chats.summary(&id).unwrap();
    assert!(summary.interrupted);
    assert_eq!(summary.users, 2);
    assert_eq!(summary.title, "private-title");
    reopened.append_message(user("resumed"));
    reopened.flush().unwrap();
    chats.update(&id, "another-model", false).unwrap();
    let summary = sandbox.chats().list().unwrap().pop().unwrap();
    assert!(!summary.interrupted);
    assert_eq!(summary.users, 3);
    assert_eq!(summary.model, "another-model");
    assert_eq!(
        sandbox.chats().open(&id).unwrap().entries(),
        reopened.entries()
    );
    chats.update(&id, "another-model", true).unwrap();
    assert!(sandbox.chats().summary(&id).unwrap().interrupted);
}

#[test]
fn admission_and_interruption_are_committed_with_the_user_entry() {
    let sandbox = Sandbox::new();
    let chats = sandbox.chats();
    let mut first = create(&chats);
    let id = first.id().to_owned();
    let status = || {
        let row = sandbox.chats().summary(&id).unwrap();
        (row.users, row.interrupted)
    };
    assert_eq!(status(), (0, false));
    first.append_message(user("first"));
    assert_eq!(status(), (1, true));
    chats.update(&id, "model", false).unwrap();
    drop(first);

    // Reopening and changing the model can persist Pi events before send.
    // Termination here must leave the old completion and new draft intact.
    let mut preparing = chats.open(&id).unwrap();
    preparing.append_model_change("maple", "next-model");
    preparing.append_custom_message("explicit-resume", vec![], false, None);
    preparing.flush().unwrap();
    drop(preparing);
    assert_eq!(status(), (1, false));

    // Even a fully synced user frame is uncommitted until manifest rename.
    let block = chats.0.path(&stem(&id).unwrap(), "new");
    fs::create_dir(&block).unwrap();
    let mut attempt = chats.open(&id).unwrap();
    attempt.append_message(user("pending draft"));
    assert!(attempt.has_unpersisted());
    drop(attempt);
    fs::remove_dir(&block).unwrap();
    assert_eq!(status(), (1, false));

    let mut admitted = chats.open(&id).unwrap();
    admitted.append_message(user("pending draft"));
    drop(admitted);
    assert_eq!(status(), (2, true));
    let mut follow_up = chats.open(&id).unwrap();
    follow_up.append_message(user("follow up while already interrupted"));
    assert_eq!(status(), (3, true));
}

#[test]
fn manifest_failure_retry_and_restart_never_duplicate_or_expose_pending_entries() {
    let sandbox = Sandbox::new();
    let chats = sandbox.chats();
    let mut session = create(&chats);
    let id = session.id().to_owned();
    let block = chats.0.path(&stem(&id).unwrap(), "new");
    session.append_custom_entry("nullable", Some(serde_json::Value::Null));
    session.append_message(user("durable"));
    // Simulate failure between syncing the log and replacing the manifest.
    fs::create_dir(&block).unwrap();
    session.append_message(user("pending"));
    assert!(session.take_persist_error().is_some());
    assert!(session.has_unpersisted());
    assert!(session.flush().is_err());
    assert_eq!(sandbox.chats().open(&id).unwrap().entries().len(), 2);
    assert_eq!(chats.summary(&id).unwrap().users, 1);
    fs::remove_dir(&block).unwrap();
    session.flush().unwrap();
    session.flush().unwrap();
    assert_eq!(chats.open(&id).unwrap().entries().len(), 3);
    assert_eq!(chats.summary(&id).unwrap().users, 2);
    fs::create_dir(&block).unwrap();
    session.append_message(user("uncommitted"));
    assert!(session.has_unpersisted());
    drop(session);
    fs::remove_dir(&block).unwrap();
    let mut restarted = sandbox.chats().open(&id).unwrap();
    restarted.append_message(user("next"));
    restarted.flush().unwrap();
    assert_eq!(chats.open(&id).unwrap().entries().len(), 4);
    assert_eq!(chats.summary(&id).unwrap().users, 3);
    assert_eq!(chats.open(&id).unwrap().entries(), restarted.entries());
}

#[test]
fn stale_handles_cannot_change_history_or_resurrect_a_deleted_chat() {
    let sandbox = Sandbox::new();
    let chats = sandbox.chats();
    let mut active = create(&chats);
    let other = create(&chats);
    let id = active.id().to_owned();
    let mut stale = sandbox.chats().open(&id).unwrap();
    assert_eq!(chats.list().unwrap().len(), 2);
    assert!(chats.create(&id, "duplicate", "model").is_err());
    active.append_message(user("only one"));
    stale.append_message(user("conflict"));
    assert!(stale.flush().is_err());
    assert_eq!(chats.open(&id).unwrap().entries(), active.entries());
    let mut before_delete = sandbox.chats().open(&id).unwrap();
    chats.delete(&id).unwrap();
    before_delete.append_message(user("late"));
    assert!(before_delete.flush().is_err());
    assert!(chats.update(&id, "changed", false).is_err());
    assert!(chats.open(&id).is_err());
    assert_eq!(chats.list().unwrap()[0].id, other.id());
    chats.create(&id, "recreated", "model").unwrap();
    assert!(stale.flush().is_err());
    assert!(chats.open(&id).unwrap().entries().is_empty());
}

#[test]
fn key_loss_lock_and_scope_changes_fail_closed() {
    let sandbox = Sandbox::new();
    let key = FakeItem::default();
    let installation = Uuid::new_v4();
    let account = Uuid::new_v4();
    let load =
        |profile, installation, user| Chats::load(&sandbox.0, profile, installation, user, &key);
    assert!(matches!(
        load("dev", installation, Uuid::nil()),
        Err(Issue::Identity)
    ));
    let chats = load("dev", installation, account).unwrap();
    let session = create(&chats);
    let name = stem(session.id()).unwrap();
    let path = chats.0.path(&name, "chat");
    // Deliberately reuse even the same key to exercise authenticated scope.
    for other in [
        load("dev", installation, Uuid::new_v4()).unwrap(),
        load("dev", Uuid::new_v4(), account).unwrap(),
        load("local", installation, account).unwrap(),
    ] {
        assert!(other.list().unwrap().is_empty());
        fs::copy(&path, other.0.path(&name, "chat")).unwrap();
        assert!(other.list().is_err());
        assert!(other.open(session.id()).is_err());
    }
    *key.failure.lock().unwrap() = Some(Issue::Locked);
    assert!(matches!(
        load("dev", installation, account),
        Err(Issue::Locked)
    ));
    *key.failure.lock().unwrap() = None;
    assert!(
        load("dev", installation, account)
            .unwrap()
            .open(session.id())
            .is_ok()
    );
    key.update(&[0; 9]).unwrap();
    assert!(matches!(
        load("dev", installation, account),
        Err(Issue::Storage)
    ));
    key.delete().unwrap();
    assert!(matches!(
        load("dev", installation, account),
        Err(Issue::Storage)
    ));
    assert!(key.read().unwrap().is_none());
}

#[test]
fn malformed_or_swapped_files_are_never_loaded_as_a_different_chat() {
    let sandbox = Sandbox::new();
    let chats = sandbox.chats();
    assert!(chats.create("../outside", "title", "model").is_err());
    assert!(
        chats
            .create(&SessionManager::new_id(), "title", "")
            .is_err()
    );
    let mut a = create(&chats);
    let mut b = create(&chats);
    a.append_message(user("a"));
    b.append_message(user("b"));
    let file = |session: &SessionManager, ext| chats.0.path(&stem(session.id()).unwrap(), ext);
    let log = file(&a, "log");
    let mut bytes = fs::read(&log).unwrap();
    fs::copy(file(&b, "log"), &log).unwrap();
    assert!(chats.open(a.id()).is_err());
    *bytes.last_mut().unwrap() ^= 1;
    fs::write(&log, &bytes).unwrap();
    assert!(chats.open(a.id()).is_err());
    // A listing authenticates only the summary, not the whole history.
    assert_eq!(chats.list().unwrap().len(), 2);
    fs::write(&log, [0xff; 4]).unwrap();
    assert!(chats.open(a.id()).is_err());
    a.append_message(user("after corruption"));
    assert!(a.flush().is_err());
    assert_eq!(fs::read(&log).unwrap(), [0xff; 4]);
    let manifest = file(&a, "chat");
    fs::copy(file(&b, "chat"), &manifest).unwrap();
    assert!(chats.open(a.id()).is_err());
    assert!(chats.list().is_err());
    fs::write(&manifest, [0; 4]).unwrap();
    assert!(chats.summary(a.id()).is_err());
    assert_eq!(chats.open(b.id()).unwrap().entries(), b.entries());
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[test]
fn a_host_build_never_opens_phone_history_except_via_the_test_fixture() {
    assert!(matches!(
        crate::storage::simulated_store().chats(Uuid::new_v4()),
        Err(Issue::Configuration)
    ));
}

#[cfg(unix)]
#[test]
fn a_link_cannot_redirect_a_new_log_or_clobber_another_file() {
    let sandbox = Sandbox::new();
    let chats = sandbox.chats();
    let mut session = create(&chats);
    let path = chats.0.path(&stem(session.id()).unwrap(), "log");
    let target = sandbox.0.join("unrelated");
    fs::write(&target, b"unchanged").unwrap();
    std::os::unix::fs::symlink(&target, &path).unwrap();
    session.append_message(user("initial"));
    assert!(session.has_unpersisted());
    fs::remove_file(&path).unwrap();
    fs::hard_link(&target, &path).unwrap();
    assert!(session.flush().is_err());
    assert_eq!(fs::read(&target).unwrap(), b"unchanged");
    fs::remove_file(&path).unwrap();
    session.flush().unwrap();
    assert_eq!(
        chats.open(session.id()).unwrap().entries(),
        session.entries()
    );
}

#[test]
fn concurrent_handles_cannot_both_commit_from_the_same_snapshot() {
    use std::sync::Barrier;
    let sandbox = Sandbox::new();
    let chats = sandbox.chats();
    let initial = create(&chats);
    let id = initial.id().to_owned();
    let other = sandbox.chats().open(&id).unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let writers = [initial, other].map(|mut session| {
        let barrier = barrier.clone();
        std::thread::spawn(move || {
            barrier.wait();
            let entry = session.append_message(user("one wins"));
            session.flush().ok().map(|()| entry)
        })
    });
    let winners: Vec<_> = writers
        .into_iter()
        .filter_map(|w| w.join().unwrap())
        .collect();
    assert_eq!(winners.len(), 1);
    let committed = chats.open(&id).unwrap();
    assert_eq!(committed.entries().len(), 1);
    assert_eq!(committed.entries()[0].id, winners[0]);
}

#[test]
fn unreadable_tool_details_do_not_poison_a_readable_session() {
    let sandbox = Sandbox::new();
    let chats = sandbox.chats();
    let mut session = create(&chats);
    session.append_message(user("previously saved"));
    let mut details = serde_json::Value::Null;
    for _ in 0..128 {
        details = serde_json::Value::Array(vec![details]);
    }
    session.append_custom_entry("tool", Some(details));
    assert!(session.has_unpersisted());
    assert!(session.flush().is_err());
    assert_eq!(chats.open(session.id()).unwrap().entries().len(), 1);
}

#[test]
fn document_copies_are_private_to_one_account_chat_and_generation() {
    use crate::documents::{Documents, PhoneSource};
    let sandbox = Sandbox::new();
    let chats = sandbox.chats();
    let first = create(&chats);
    let second = create(&chats);
    let mut docs = Documents::default();
    assert!(chats.documents(first.id()).unwrap().is_empty());
    docs.add(
        PhoneSource {
            name: "private.pdf".into(),
            data: b"%PDF-very-secret".to_vec(),
            pages: vec!["private layer".into()],
        },
        false,
        1,
    )
    .unwrap();
    docs.add(
        PhoneSource {
            name: "new.txt".into(),
            data: b"draft123".to_vec(),
            pages: vec![],
        },
        true,
        1,
    )
    .unwrap();
    chats.save_documents(first.id(), &docs).unwrap();
    let restored = chats.documents(first.id()).unwrap();
    assert_eq!(restored.handles(), docs.handles());
    assert_eq!(restored.encode(), docs.encode());
    assert!(restored.list()[1].generated);
    let file = |id| chats.0.path(&stem(id).unwrap(), "docs");
    let path = file(first.id());
    let bytes = fs::read(&path).unwrap();
    let raw = String::from_utf8_lossy(&bytes);
    for text in [
        "private.pdf",
        "very-secret",
        "private layer",
        "new.txt",
        "draft123",
    ] {
        assert!(!raw.contains(text));
    }
    fs::write(file(second.id()), &bytes).unwrap();
    assert!(chats.documents(second.id()).is_err());
    fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
    assert!(chats.documents(first.id()).is_err());
    assert!(chats.open(first.id()).is_ok());
    chats.delete(first.id()).unwrap();
    assert!(!path.exists());
    chats.create(first.id(), "recreated", "general").unwrap();
    fs::write(&path, &bytes).unwrap();
    assert!(chats.documents(first.id()).is_err());
    chats
        .save_documents(first.id(), &Documents::default())
        .unwrap();
    assert!(!path.exists());
}

#[test]
fn scratch_data_is_private_versioned_and_disposable() {
    let dir = Sandbox::new();
    let chats = dir.chats();
    let first = create(&chats);
    let second = create(&chats);
    let a = chats.instance(first.id()).unwrap();
    let b = chats.instance(second.id()).unwrap();
    let path = |k: &ChatInstance| chats.0.path(&stem(&k.id).unwrap(), "python");
    let plain = b"private workbook data";
    assert!(chats.python_data(&a).unwrap().is_none());
    chats.save_python(&a, plain).unwrap();
    chats.save_python(&b, b"other").unwrap();
    let encrypted = fs::read(path(&a)).unwrap();
    assert!(!encrypted.windows(plain.len()).any(|w| w == plain));
    assert_eq!(&dir.chats().python_data(&a).unwrap().unwrap()[..], plain);
    fs::write(path(&b), &encrypted).unwrap();
    assert!(chats.python_data(&b).is_err());
    assert!(chats.open(&b.id).is_ok());

    chats.save_python(&a, b"new version").unwrap();
    fs::write(path(&a), &encrypted).unwrap();
    assert!(chats.python_data(&a).is_err());
    let oversized = vec![0; maple_work_python::CHECKPOINT_LIMIT + 100];
    assert!(chats.save_python(&a, &oversized).is_err());
    fs::write(path(&a), &oversized).unwrap();
    assert!(chats.python_data(&a).is_err());
    assert!(chats.open(&a.id).is_ok());
    let key = FakeItem::default();
    key.add(&[42; 32]).unwrap();
    let other = Chats::load(&dir.0, "test", Uuid::from_u128(1), Uuid::from_u128(3), &key).unwrap();
    other.create(&a.id, "other", "general").unwrap();
    assert!(other.save_python(&a, plain).is_err());
    assert!(other.python_data(&a).is_err());

    chats.reset_python(&a.id).unwrap();
    assert!(!path(&a).exists());
    assert!(chats.save_python(&a, plain).is_err());
    let reset = chats.instance(&a.id).unwrap();
    assert!(chats.python_data(&reset).unwrap().is_none());
    chats.save_python(&reset, plain).unwrap();
    chats.delete(&a.id).unwrap();
    assert!(!path(&a).exists());
    chats.create(&a.id, "reused", "general").unwrap();
    assert!(chats.save_python(&reset, plain).is_err());
    assert!(
        chats
            .python_data(&chats.instance(&a.id).unwrap())
            .unwrap()
            .is_none()
    );
}
