use super::*;
use crate::{
    AccountInfo, Computer, Reply,
    remote::{
        Action, Directory, LinkId, Operation, PairState, Update, WorkspaceProject, WorkspaceTask,
        activity::{Board, Entry, Summary},
        tests::detail,
    },
};
use tokio::sync::{mpsc, watch};

fn space(store: &str) -> Summary {
    Summary {
        store: Some(store.into()),
        entries: vec![],
        projects: vec![WorkspaceProject {
            name: "Maple".into(),
            root: "/maple".into(),
            tasks: vec![WorkspaceTask {
                id: "task".into(),
                title: "Review".into(),
                draft: false,
            }],
        }],
    }
}

fn phone() -> (Sandbox, Model) {
    let dir = Sandbox::new();
    let mut m = Model::new(false);
    m.account = Some(AccountInfo {
        id: Uuid::new_v4(),
        email: None,
        services: None,
        verified: true,
    });
    dir.open(&mut m, Script::new(vec![]));
    let mut board = Board::new();
    for name in ["a", "b"] {
        let endpoint = name.repeat(64);
        board.insert(endpoint.clone(), space(name));
        m.peers.push(Computer::saved(endpoint, PairState::Paired));
    }
    m.activity.update(board);
    (dir, m)
}

#[tokio::test]
async fn discovery_never_takes_a_phone_ticket_and_stops_without_a_pairing() {
    let (_dir, mut m) = phone();
    let (tx, mut jobs) = mpsc::channel(2);
    let account = crate::Account(tx);
    let ticket = m.ticket;
    let editor = m.editor;
    m.phone.discover(&account);
    let (request, reply) = tokio::select! {
        _ = m.phone.changed() => panic!("unexpected phone change"),
        job = jobs.recv() => job.unwrap(),
    };
    assert!(matches!(request, Request::PairedComputers));
    m.edit(editor, Zeroizing::new("phone draft".into()));
    let (_, inbox) = watch::channel(Board::new());
    assert!(
        reply
            .send(Reply::Computers(Ok(Directory {
                peers: vec![],
                inbox
            })))
            .is_ok()
    );
    update(&mut m).await;
    assert_eq!(chat(&m).draft, "phone draft");
    assert_eq!((m.editor, m.ticket), (editor, ticket));
    m.phone.discover(&account);
    assert!(m.phone.directory.unpaired);
    assert!(m.state(false).workspace.hosts.is_empty());
}

#[test]
fn same_names_and_task_ids_are_scoped_to_the_selected_grant_and_store() {
    let (_dir, mut m) = phone();
    act(&mut m, Intent::Projects);
    let workspace = m.state(false).workspace.hosts[1].id;
    let open = |task: &str| Intent::OpenWorkspaceTask {
        workspace,
        task: task.into(),
    };
    assert!(m.command(open("unknown")).is_err());
    m.peers[1].state = PairState::Pending;
    assert!(m.command(open("task")).is_err());
    m.peers[1].state = PairState::Paired;
    let endpoint = m.peers[1].endpoint().to_owned();
    m.activity
        .update(Board::from([(endpoint.clone(), space("replaced"))]));
    assert!(m.command(open("task")).is_err());
    assert!(m.phone.visible());
    let workspace = m.state(false).workspace.hosts[0].id;
    assert!(matches!(
        m.accept(Intent::OpenWorkspaceTask {workspace, task: "task".into()}),
        Some(Request::Remote(Action::Join { host, code: None, reopen: Some(task), expected_store: Some(store) }))
            if host == endpoint && task == "task" && store == "replaced"
    ));
    assert!(m.state(true).workspace.direct);
    assert!(!m.phone.visible());
}

#[test]
fn opening_a_remote_approval_preserves_the_local_draft_and_back_returns_to_the_list() {
    let (_dir, mut m) = phone();
    m.edit(m.editor, Zeroizing::new("for this phone only".into()));
    let mut summary = space("a");
    summary.entries.push(Entry {
        task: "other".into(),
        title: "Requested".into(),
        key: "request".into(),
        kind: crate::remote::ActivityKind::Permission,
        when: std::time::Instant::now(),
    });
    m.activity.update(Board::from([("a".repeat(64), summary)]));
    let id = m.state(false).activity[0].id;
    assert!(matches!(
        m.accept(Intent::OpenActivity { id }),
        Some(Request::Remote(Action::Join { .. }))
    ));
    assert!(m.text.is_empty() && !m.phone.visible());
    let link = LinkId(Uuid::new_v4());
    m.link = Some(link);
    m.install(detail(), false);
    assert!(m.state(false).workspace.direct);
    assert!(m.text.is_empty());
    assert!(
        matches!(m.accept(Intent::Workspaces), Some(Request::Remote(Action::Leave(id))) if id == link)
    );
    assert!(
        m.received(
            Reply::Remote(Ok(Box::new(Update::Left))),
            false,
            false,
            false
        )
        .is_none()
    );
    assert_eq!(m.stage, Stage::Projects);
    assert!(m.phone.visible() && m.state(false).workspace.compose_draft);
    act(&mut m, Intent::NewPhoneChat);
    assert_eq!(chat(&m).draft, "for this phone only");
}

#[test]
fn creating_from_a_folder_requires_the_same_live_root_once() {
    for (store, root, pending, expected) in [
        ("b", "/maple", false, true),
        ("replacement", "/maple", false, false),
        ("b", "/another", false, false),
        ("b", "/maple", true, false),
    ] {
        let (_dir, mut m) = phone();
        act(&mut m, Intent::Projects);
        let workspace = m.state(false).workspace.hosts[1].id;
        let create = |root: &str| Intent::NewWorkspaceTask {
            workspace,
            project: root.into(),
        };
        assert!(m.command(create("/another")).is_err());
        assert!(matches!(
            m.accept(create("/maple")),
            Some(Request::Remote(Action::Join { reopen: None, .. }))
        ));
        let mut view = detail();
        view.navigation.store_incarnation = Some(store.into());
        view.unresolved = pending;
        view.page = crate::remote::Page::Projects(serde_json::from_value(json!({
            "archived_count":0,"groups":[{"project":{"root":root, "last_used_ms":42, "truncated":false},"tasks":[],"more":{}}]
        })).unwrap());
        let id = LinkId(Uuid::new_v4());
        let (_, feed) = mpsc::channel(1);
        let reply = Reply::Remote(Ok(Box::new(Update::Connected {
            id,
            feed,
            summaries: Default::default(),
            state: view,
        })));
        let job = m.received(reply, false, false, false);
        assert_eq!(
            matches!(job,Some(Request::Remote(Action::On(link,Operation::NewTask {root,model:None}))) if link==id && root=="/maple"),
            expected
        );
        assert!(m.finish_shortcut().is_none());
    }
}

#[test]
fn resume_preserves_the_back_stack_but_never_replays_a_plus_tap() {
    for creation in [true, false] {
        let (_dir, mut m) = phone();
        act(&mut m, Intent::Projects);
        let workspace = m.state(false).workspace.hosts[0].id;
        let intent = if creation {
            Intent::NewWorkspaceTask {
                workspace,
                project: "/maple".into(),
            }
        } else {
            Intent::OpenWorkspaceTask {
                workspace,
                task: "task".into(),
            }
        };
        assert!(matches!(
            m.accept(intent),
            Some(Request::Remote(Action::Join { .. }))
        ));
        if !creation {
            m.install(detail(), false);
        }
        m.suspend();
        assert_eq!(m.state(true).workspace.direct, !creation);
        assert!(m.finish_shortcut().is_none());
    }
}

#[test]
fn draft_markers_are_scoped_to_the_host_and_store() {
    let (_dir, mut m) = phone();
    let endpoint = "a".repeat(64);
    m.library.draft(&endpoint, "a", "task", "mine");
    let state = m.state(false);
    assert!(state.workspace.hosts[0].projects[0].tasks[0].draft);
    assert!(!state.workspace.hosts[1].projects[0].tasks[0].draft);
    m.activity.update(Board::from([(endpoint, space("new"))]));
    assert!(!m.state(false).workspace.hosts[0].projects[0].tasks[0].draft);
}

#[test]
fn unsent_first_message_is_reachable_only_on_its_original_workspace() {
    let (_dir, mut m) = phone();
    let endpoint = "a".repeat(64);
    m.library.draft(&endpoint, "a", "task", "already listed");
    m.library.draft(&endpoint, "a", "unlisted", "still local");
    act(&mut m, Intent::Projects);
    let hosts = m.state(false).workspace.hosts;
    assert_eq!(hosts[0].drafts, ["unlisted"]);
    assert!(hosts[1].drafts.is_empty());
    let open = |workspace| Intent::OpenWorkspaceTask {
        workspace,
        task: "unlisted".into(),
    };
    assert!(m.command(open(hosts[1].id)).is_err());
    m.library.draft(&endpoint, "a", "unlisted", "");
    assert!(m.command(open(hosts[0].id)).is_err());
    m.library.draft(&endpoint, "a", "unlisted", "still local");
    assert!(matches!(
        m.accept(open(hosts[0].id)),
        Some(Request::Remote(Action::Join { host, code: None, reopen: Some(task), expected_store: Some(store) }))
            if host == endpoint && task == "unlisted" && store == "a"
    ));
    assert!(m.text.is_empty());
}

#[test]
fn unavailable_phone_library_keeps_the_computer_directory_reachable() {
    let (_dir, mut m) = phone();
    act(&mut m, Intent::Projects);
    let workspace = m.state(false).workspace.hosts[0].id;
    let _ = m.accept(Intent::OpenWorkspaceTask {
        workspace,
        task: "task".into(),
    });
    m.phone.mounted = None;
    m.install(detail(), false);
    assert!(matches!(
        m.accept(Intent::Workspaces),
        Some(Request::Discover)
    ));
    assert_eq!(m.stage, Stage::Computers);
    assert!(m.selected.is_none());
    assert!(!m.phone.visible());
}

#[tokio::test]
async fn sidebar_switches_directly_without_retargeting_an_editor_or_a_running_turn() {
    let (dir, mut m) = phone();
    let script = Script::new(vec![Response::Answer]);
    dir.open(&mut m, script.clone());
    let id = chat(&m).id;
    let row = || Intent::OpenPhoneChat {
        id: Some(id.clone()),
    };
    let delete = || Intent::DeletePhoneChat {
        id: id.clone(),
        confirmed: true,
    };
    submit(&mut m, "Please summarize");
    let editor = m.editor;
    assert!(m.edit(editor, Zeroizing::new("local follow-up".into())));
    act(&mut m, row());
    assert_eq!(m.editor, editor);
    act(&mut m, Intent::OpenPhoneChat { id: None });
    assert!(!m.edit(editor, Zeroizing::new("late".into())));
    assert_eq!(chat(&m).draft, "");
    assert!(m.edit(m.editor, Zeroizing::new("unsent".into())));
    let workspace = m.state(false).workspace.hosts[0].id;
    assert!(matches!(
        m.accept(Intent::OpenWorkspaceTask {
            workspace,
            task: "task".into()
        }),
        Some(Request::Remote(Action::Join {
            reopen: Some(_),
            ..
        }))
    ));
    let link = LinkId(Uuid::new_v4());
    m.link = Some(link);
    m.install(detail(), false);
    assert!(m.state(false).workspace.phone_recents[0].working);
    assert!(m.command(delete()).is_err());
    assert!(m.edit(m.editor, Zeroizing::new("remote follow-up".into())));
    assert!(
        m.command(Intent::OpenPhoneChat {
            id: Some("task".into())
        })
        .is_err()
    );
    assert!(m.link == Some(link));
    assert_eq!(m.text.as_str(), "remote follow-up");
    while m.state(false).workspace.phone_recents[0].working {
        update(&mut m).await;
    }
    let recent = m.state(false).workspace.phone_recents;
    assert_eq!(recent[0].id, id);
    assert!(recent[0].draft && !recent[0].working);
    assert!(matches!(m.accept(row()), Some(Request::Remote(Action::Leave(l))) if l == link));
    assert_eq!(chat(&m).draft, "local follow-up");
    assert_eq!(script.ledger.lock().unwrap().posts.len(), 1);
    assert!(m.state(false).workspace.phone_recents.is_empty());
    act(&mut m, Intent::AllPhoneChats);
    assert!(m.state(false).phone.unwrap().all_chats);
    act(&mut m, row());
    assert!(!m.state(false).phone.unwrap().all_chats);
    act(&mut m, delete());
    assert_eq!(chat(&m).draft, "unsent");
    assert!(m.command(row()).is_err());
    assert!(m.state(false).list.rows.is_empty());
}

#[tokio::test]
async fn deleting_a_local_sidebar_row_never_replaces_a_remote_detail() {
    let (dir, mut m) = phone();
    dir.open(&mut m, Script::new(vec![Response::Answer]));
    let id = chat(&m).id;
    submit(&mut m, "Please summarize");
    settle(&mut m).await;
    for target in [0, 1] {
        let workspace = m.state(false).workspace.hosts[target].id;
        assert!(matches!(
            m.accept(Intent::OpenWorkspaceTask { workspace, task: "task".into() }),
            Some(Request::Remote(Action::Join { host, .. })) if host == m.peers[target].endpoint()
        ));
        m.link = Some(LinkId(Uuid::new_v4()));
        m.install(detail(), false);
    }
    let link = m.link;
    let editor = m.editor;
    assert!(m.edit(editor, Zeroizing::new("still remote".into())));
    act(
        &mut m,
        Intent::DeletePhoneChat {
            id,
            confirmed: true,
        },
    );
    assert!(m.link == link);
    assert_eq!(m.editor, editor);
    assert_eq!(m.text.as_str(), "still remote");
    assert!(m.state(false).workspace.phone_recents.is_empty());
    assert!(!m.phone.visible());
}
