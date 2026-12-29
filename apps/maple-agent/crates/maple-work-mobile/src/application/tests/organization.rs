use super::*;
use crate::remote::catalog::{Change, Shelf};
use crate::remote::{Action, Operation};

fn collection() -> Snapshot {
    let mut view = chat();
    view.navigation.store_incarnation = Some("store".into());
    view.page=Page::Projects(serde_json::from_value(json!({
        "archived_count":1,
        "groups":[{"project":{"root":"/garden","last_used_ms":42,"truncated":false},"more":{},
          "tasks":(["one","two"].map(|title| json!({"title":title,"uuid":title,"project_root":"/garden","state":"active",
            "kind":"chat","message_count":2,"created_ms":0,"updated_ms":42,"truncated":false})))
        }]
    })).unwrap());
    view
}

fn organize(action: Organize) -> Intent {
    Intent::Organize { action }
}
fn edit(action: TaskEdit) -> Intent {
    organize(Organize::Task {
        id: "two".into(),
        action,
    })
}

#[test]
fn organization_uses_host_identity_and_requires_destructive_confirmation() {
    let mut m = model(collection());
    let req = m.accept(edit(TaskEdit::Rename {
        title: "  New title  ".into(),
    }));
    assert!(
        matches!(req,Some(Request::Remote(Action::On(_,Operation::Organize{
        incarnation,change:Change::Rename{task,title}
    }))) if incarnation=="store" && task=="two" && title=="New title")
    );
    assert!(
        m.accept(edit(TaskEdit::Delete { confirmed: false }))
            .is_none()
    );
    assert!(
        m.accept(organize(Organize::Task {
            id: "elsewhere".into(),
            action: TaskEdit::Delete { confirmed: true }
        }))
        .is_none()
    );
    assert!(
        m.accept(organize(Organize::Project {
            root: "/gardener".into(),
            action: ProjectEdit::Archive { confirmed: true }
        }))
        .is_none()
    );
    let req = m.accept(edit(TaskEdit::Delete { confirmed: true }));
    assert!(
        matches!(req,Some(Request::Remote(Action::On(_,Operation::Organize{change:Change::Delete{task},..}))) if task=="two")
    );
    m.snapshot.as_mut().unwrap().unresolved = true;
    assert!(m.accept(edit(TaskEdit::Archive)).is_none());
    assert_eq!(m.issue, Some(Issue::Remote(Problem::PendingSend)));
}

#[test]
fn pins_sort_and_folds_are_device_changes_never_remote_edits() {
    let mut m = model(collection());
    assert!(m.accept(edit(TaskEdit::Pin { pinned: true })).is_none());
    let state = m.state(false);
    assert_eq!(state.projects[0].tasks[0].id, "two");
    assert!(state.projects[0].tasks[0].pinned);
    assert!(
        matches!(m.accept(organize(Organize::Show{shelf:Shelf::Pinned})), Some(Request::Remote(Action::On(_,Operation::ListTasks{pins,..}))) if pins==["two"])
    );
    assert!(m.accept(edit(TaskEdit::Pin { pinned: false })).is_none());
    assert!(
        m.accept(organize(Organize::OrderTasks {
            ids: vec!["two".into(), "one".into()],
            pinned: false
        }))
        .is_none()
    );
    assert!(m.state(false).list.manual);
    assert_eq!(m.state(false).projects[0].tasks[0].id, "two");
    assert!(
        m.accept(organize(Organize::Project {
            root: "/garden".into(),
            action: ProjectEdit::Fold { collapsed: true }
        }))
        .is_none()
    );
    assert!(m.state(false).projects[0].collapsed);
    m.snapshot.as_mut().unwrap().navigation.store_incarnation = Some("restored".into());
    let view = m.state(false);
    assert_eq!(view.projects[0].tasks[0].id, "one");
    assert!(!view.projects[0].collapsed);
    assert!(!view.list.manual);
}

#[test]
fn a_draft_is_not_the_next_message_after_a_send() {
    let mut m = model(chat());
    m.edit(m.editor, Zeroizing::new("private".into()));
    m.persist_editor();
    assert_eq!(m.saved_draft(&chat()).unwrap().as_str(), "private");
    m.retire_saved_editor();
    assert!(m.saved_draft(&chat()).is_none());
    assert_eq!(m.text.as_str(), "private");
}

#[test]
fn catalog_search_does_not_accept_other_tasks_or_empty_submissions() {
    let mut m = model(collection());
    assert!(
        m.accept(organize(Organize::Show {
            shelf: Shelf::Search { text: "   ".into() }
        }))
        .is_none()
    );
    assert!(
        m.accept(organize(Organize::Show {
            shelf: Shelf::Search {
                text: "garden".into()
            }
        }))
        .is_some()
    );
    assert!(m.accept(organize(Organize::More)).is_none());
    assert!(m.accept(Intent::OpenTask { id: "stale".into() }).is_none());
}

#[test]
fn an_existing_task_model_pick_stays_with_that_task() {
    let mut m = model(chat());
    let task = m.snapshot.as_ref().unwrap().task().unwrap().to_owned();
    m.panel = Some(model::PanelState::Models(
        None,
        vec!["variant".into()],
        None,
    ));
    m.accept(Intent::PickModel {
        model: "variant".into(),
    });
    assert_eq!(
        m.state(false).chat.unwrap().next_model.as_deref(),
        Some("variant")
    );
    assert_eq!(m.snapshot.as_ref().unwrap().task(), Some(task.as_str()));
}

#[test]
fn connected_search_addresses_one_verified_host_and_its_own_cursor() {
    use crate::{Computer, remote::search::Results};
    let mut m = Model::new(false);
    m.received(Reply::SignedIn(user(1)), false, false, false);
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let unpaired = "c".repeat(64);
    m.peers = vec![
        Computer::saved(a.clone(), PairState::Paired),
        Computer::saved(b.clone(), PairState::Paired),
        Computer::saved(unpaired.clone(), PairState::New),
    ];
    m.activity.connected = vec![a.clone(), b.clone(), unpaired];
    let Some(Request::Remote(Action::Search(query))) = m.find("garden".into(), None).unwrap()
    else {
        panic!()
    };
    assert_eq!(query.cursors.len(), 2);
    let Page::Projects(mut groups) = collection().page else {
        panic!()
    };
    let tasks = groups.groups.remove(0).tasks;
    m.found(Results {
        text: "garden".into(),
        pages: std::collections::BTreeMap::from([
            (
                a.clone(),
                Some(tasks::TaskPage {
                    tasks: tasks.clone(),
                    next_cursor: Some("page 2".into()),
                }),
            ),
            (b.clone(), None),
        ]),
    });
    assert!(m.open_found(b.clone(), "one".into()).is_err());
    assert!(m.find("garden".into(), Some(b.clone())).is_err());
    assert!(m.find("stale".into(), Some(a.clone())).is_err());
    let Some(Request::Remote(Action::Search(next))) =
        m.find("garden".into(), Some(a.clone())).unwrap()
    else {
        panic!()
    };
    assert_eq!(next.cursors.len(), 1);
    assert_eq!(next.cursors[&a].as_deref(), Some("page 2"));
    m.found(Results {
        text: "garden".into(),
        pages: std::collections::BTreeMap::from([(
            a.clone(),
            Some(tasks::TaskPage {
                tasks,
                next_cursor: None,
            }),
        )]),
    });
    let matches = m.show_matches().unwrap();
    assert_eq!(matches.hosts[0].tasks.len(), 2);
    assert!(matches.hosts[1].failed);
    assert!(m.open_found(a.clone(), "elsewhere".into()).is_err());
    let Some(Request::Remote(Action::Join { host, reopen, .. })) =
        m.open_found(a.clone(), "one".into()).unwrap()
    else {
        panic!()
    };
    assert_eq!(host, a);
    assert_eq!(reopen.as_deref(), Some("one"));
    m.suspend();
    assert!(m.matches.is_none());
}

#[test]
fn reopening_an_unlisted_project_requires_the_displayed_task_and_exact_root() {
    let mut view = collection();
    let Page::Projects(groups) = &mut view.page else {
        unreachable!()
    };
    let mut row = groups.groups[0].tasks[1].clone();
    row.project_root = "/old".into();
    row.uuid = "restored".into();
    let mut catalog = crate::remote::catalog::Catalog::new(Shelf::Active, Vec::new());
    catalog.tasks.push(row);
    view.catalog = Some(std::sync::Arc::new(catalog));
    let mut m = model(view);
    assert_eq!(m.state(false).list.rows[0].reopen.as_deref(), Some("/old"));
    let reopen = |root: &str| {
        organize(Organize::Task {
            id: "restored".into(),
            action: TaskEdit::ReopenProject { root: root.into() },
        })
    };
    assert!(m.accept(reopen("/other")).is_none());
    assert!(
        matches!(m.accept(reopen("/old")),Some(Request::Remote(Action::On(_,Operation::Organize{ change:Change::ReopenProject{root},..}))) if root=="/old")
    );
    let Page::Projects(groups) = &mut m.snapshot.as_mut().unwrap().page else {
        unreachable!()
    };
    groups.next_cursor = Some("more".into());
    assert!(m.accept(reopen("/old")).is_none());
}

#[test]
fn computer_controls_require_projects_and_cannot_write_from_a_stale_screen() {
    use crate::remote::{
        features::{FeatureAction, SwitchKind},
        maintenance::{Command, UpdateAction},
    };
    let toggle = || Intent::Features {
        action: FeatureAction::Toggle {
            kind: SwitchKind::Tool,
            id: "read".into(),
            enabled: false,
        },
    };
    let status = || Intent::Maintenance {
        action: UpdateAction::Status,
    };
    let mut m = model(chat());
    assert!(m.accept(status()).is_none());
    m.install(collection(), false);
    assert!(m.accept(toggle()).is_none());
    assert!(
        m.accept(Intent::Maintenance {
            action: UpdateAction::Check
        })
        .is_none()
    );
    assert!(matches!(
        m.accept(status()),
        Some(Request::Remote(Action::On(
            _,
            Operation::Maintenance(Command::Status)
        )))
    ));
    assert!(
        m.accept(Intent::Maintenance {
            action: UpdateAction::Install {
                token: "stale".into(),
                confirmed: true
            }
        })
        .is_none()
    );
    m.suspend();
    assert!(m.accept(status()).is_none());
}

#[test]
fn new_task_uses_the_host_default_unless_the_picker_was_requested() {
    let mut m = model(collection());
    let start = |root: &str| Intent::StartTask {
        project: root.into(),
    };
    assert!(m.accept(start("/gone")).is_none());
    let job = m.accept(start("/garden"));
    assert!(
        matches!(job,Some(Request::Remote(Action::On(_,Operation::NewTask{root,model:None}))) if root == "/garden")
    );
    assert!(m.state(true).panel.is_none());
    assert!(m.panel.is_none());
    let selected = Reply::Remote(Ok(Box::new(Update::Selected {
        view: collection(),
        root: "/garden".into(),
    })));
    assert!(matches!(
        m.received(selected, false, false, false),
        Some(Request::Remote(Action::On(_, Operation::NewTask { root, model: None }))) if root == "/garden"
    ));
    assert!(m.panel.is_none());
    let choose = m.accept(Intent::ChooseModel {
        project: Some("/garden".into()),
    });
    assert!(matches!(
        choose,
        Some(Request::Remote(Action::On(_, Operation::Models)))
    ));
    let reply = Reply::Remote(Ok(Box::new(Update::Models(vec!["offered".into()], None))));
    assert!(m.received(reply, false, false, false).is_none());
    assert!(
        matches!(m.state(false).panel,Some(Panel::Models{project:Some(root),saved:None,..}) if root == "/garden")
    );
    assert!(
        m.accept(Intent::PickModel {
            model: "gone".into()
        })
        .is_none()
    );
    let picked = m.accept(Intent::PickModel {
        model: "offered".into(),
    });
    assert!(
        matches!(picked,Some(Request::Remote(Action::On(_,Operation::NewTask{root,model:Some(id)}))) if root == "/garden" && id == "offered")
    );
    m.snapshot.as_mut().unwrap().unresolved = true;
    assert!(m.accept(start("/garden")).is_none());
    assert!(model(chat()).accept(start("/garden")).is_none());
}
