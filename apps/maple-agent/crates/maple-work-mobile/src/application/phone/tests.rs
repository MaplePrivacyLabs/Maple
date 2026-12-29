//! Exercise typed native commands through the same SessionManager, tool
//! policy and encrypted journal as the app. Only the SDK endpoints are fake.
use super::*;
use maple_work_session::session_fixture::{Response, Script};

fn search(n: usize) -> Response {
    if maple_work_python::Runtime::BUNDLED {
        Response::Tool(
            "python",
            json!({"code":format!("print(maple.web_search('{}'))","q".repeat(n))}),
        )
    } else {
        maple_work_session::session_fixture::search(n)
    }
}
use serde_json::json;
use std::{path::PathBuf, sync::atomic::Ordering};
use uuid::Uuid;

struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("work-home-{}", Uuid::new_v4())))
    }

    fn open(&self, model: &mut Model, script: Arc<Script>) {
        let mut home = Home::new(Chats::temporary(&self.0), script, Arc::new(|| true)).unwrap();
        home.reconcile(&mut model.library);
        home.restore(&model.library).unwrap();
        home.loaded(Some(Arc::new(
            serde_json::from_value(json!({
                "object":"list",
                "data":[{"id":"retired","enabled":false},{"id":"general"},{"id":"favorite","capabilities":{"vision":true,"chat":true}}],
                "defaults":{"agent":"general"}
            }))
            .unwrap(),
        )));
        model.phone.mounted = Some(Box::new(home));
        model.move_editor();
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn act(model: &mut Model, intent: Intent) {
    assert!(model.accept(intent).is_none());
    assert_eq!(model.issue, None);
}

fn submit(model: &mut Model, message: &str) {
    let text = message.to_owned();
    model.edit(model.editor, Zeroizing::new(text.clone()));
    act(
        model,
        Intent::Submit {
            text,
            delivery: Delivery::Send,
        },
    );
}

async fn update(model: &mut Model) {
    update_within(model, Duration::from_secs(6)).await;
}

async fn update_within(model: &mut Model, timeout: Duration) {
    let change = tokio::time::timeout(timeout, model.phone.changed())
        .await
        .unwrap();
    assert!(model.phone_changed(change).is_none());
}

async fn settle(model: &mut Model) {
    settle_within(model, Duration::from_secs(6)).await;
}

async fn settle_within(model: &mut Model, step_timeout: Duration) {
    while model
        .phone
        .mounted
        .as_ref()
        .unwrap()
        .active
        .as_ref()
        .is_some_and(|w| w.turn.is_some())
    {
        assert!(chat(model).review.is_none());
        update_within(model, step_timeout).await;
    }
}

fn chat(model: &Model) -> Chat {
    let state = model.state(false);
    assert!(state.phone.is_some() && state.selected.is_none());
    state.chat.unwrap()
}

#[tokio::test]
async fn chat_reopens_with_model_draft_and_transcript_then_deletes_only_after_confirmation() {
    let dir = Sandbox::new();
    let script = Script::new(vec![Response::Thinking, Response::Answer]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    assert_eq!(chat(&m).model.as_deref(), Some("general"));
    let id = chat(&m).id;
    act(&mut m, Intent::ChooseModel { project: None });
    assert!(
        m.command(Intent::PickModel {
            model: "retired".into()
        })
        .is_err()
    );
    act(
        &mut m,
        Intent::PickModel {
            model: "favorite".into(),
        },
    );
    submit(&mut m, "First device chat");
    let running = chat(&m);
    assert_eq!(running.id, id);
    assert!(running.run.is_some() && !running.can_send);
    assert!(m.edit(running.editor, Zeroizing::new("next".to_string())));
    settle(&mut m).await;
    assert_eq!(
        m.rows().last().unwrap().text.as_deref(),
        Some("synthetic answer")
    );
    assert_eq!(chat(&m).draft, "next");
    assert!(chat(&m).can_send);
    let first_len = m.rows().len();
    act(&mut m, Intent::Projects);
    assert!(m.rows().is_empty());
    assert!(m.state(false).list.rows[0].draft);
    act(&mut m, Intent::NewPhoneChat);
    assert_eq!(chat(&m).model.as_deref(), Some("favorite"));
    assert!(chat(&m).draft.is_empty());
    act(&mut m, Intent::OpenTask { id: id.clone() });
    assert_eq!(chat(&m).draft, "next");
    assert_eq!(m.rows().len(), first_len);
    submit(&mut m, "next");
    settle(&mut m).await;
    assert_eq!(script.ledger.lock().unwrap().posts.len(), 2);
    assert_eq!(Chats::temporary(&dir.0).summary(&id).unwrap().users, 2);
    act(&mut m, Intent::Projects);
    assert!(
        m.command(Intent::DeletePhoneChat {
            id: id.clone(),
            confirmed: false
        })
        .is_err()
    );
    act(
        &mut m,
        Intent::DeletePhoneChat {
            id: id.clone(),
            confirmed: true,
        },
    );
    assert!(m.command(Intent::OpenTask { id }).is_err());
    assert!(m.state(false).list.rows.is_empty());
    assert!(Chats::temporary(&dir.0).list().unwrap().is_empty());
}

#[tokio::test]
async fn switching_back_after_a_cold_start_on_a_computer_opens_the_chat_we_left() {
    let dir = Sandbox::new();
    let script = Script::new(vec![Response::Answer, Response::Answer]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    let first = chat(&m).id;
    submit(&mut m, "Earlier");
    settle(&mut m).await;
    act(&mut m, Intent::NewPhoneChat);
    submit(&mut m, "More recent");
    settle(&mut m).await;
    act(&mut m, Intent::Projects);
    act(&mut m, Intent::OpenTask { id: first.clone() });
    assert!(m.edit(m.editor, Zeroizing::new("phone draft".into())));
    assert!(matches!(
        m.accept(Intent::Computers),
        Some(Request::Discover)
    ));
    m.library.remember(Some(Focus {
        host: "computer".into(),
        store: "remote".into(),
        task: Some("task".into()),
    }));
    let mut cold = Model::new(false);
    cold.library = std::mem::take(&mut m.library);
    drop(m);
    dir.open(&mut cold, script.clone());
    assert_eq!(chat(&cold).id, first);
    assert_eq!(chat(&cold).draft, "phone draft");
    assert_eq!(script.ledger.lock().unwrap().posts.len(), 2);
    act(&mut cold, Intent::Projects);
    assert!(matches!(
        cold.accept(Intent::Computers),
        Some(Request::Discover)
    ));
    cold.phone = Device::default();
    dir.open(&mut cold, script);
    assert_eq!(cold.stage, Stage::Projects);
    assert_eq!(cold.state(false).list.rows.len(), 2);
}

#[tokio::test]
async fn automatic_web_runs_without_a_review_and_can_be_stopped_after_switching_chats() {
    let dir = Sandbox::new();
    let script = Script::new(vec![search(7), Response::Answer]);
    script.deny.store(true, Ordering::Release);
    *script.stall_tool.lock().unwrap() = Some(dir.0.join("started"));
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    let id = chat(&m).id;
    submit(&mut m, "look up");
    wait_for_search(&dir).await;
    while !m.rows().iter().any(|r| r.item_type == "tool") {
        assert!(chat(&m).review.is_none());
        update(&mut m).await;
    }
    assert!(chat(&m).review.is_none());
    assert!(m.rows().iter().any(|r| r.item_type == "tool"));
    let (tx, rx) = tokio::sync::watch::channel(None);
    crate::application::Publication::publish(&tx, Some(m.state(false)), m.rows());
    let frame = crate::application::frames::next(rx, 0).await.unwrap();
    assert!(
        frame
            .rows
            .unwrap()
            .insert
            .iter()
            .any(|row| row.title.as_deref()
                == Some(if maple_work_python::Runtime::BUNDLED {
                    "python"
                } else {
                    "web_search"
                }))
    );
    act(&mut m, Intent::Projects);
    assert!(m.state(false).list.rows[0].working && !m.state(false).list.rows[0].waiting);
    assert!(
        m.command(Intent::DeletePhoneChat {
            id: id.clone(),
            confirmed: true
        })
        .is_err()
    );
    act(&mut m, Intent::NewPhoneChat);
    assert!(chat(&m).review.is_none() && !chat(&m).can_send);
    assert!(matches!(
        m.accept(Intent::Computers),
        Some(Request::Discover)
    ));
    assert!(m.state(false).phone.is_none() && m.rows().is_empty());
    act(&mut m, Intent::ThisPhone);
    act(&mut m, Intent::OpenTask { id });
    assert!(chat(&m).review.is_none());
    assert!(
        m.command(Intent::Decide {
            request: "unrelated".into(),
            allow: true
        })
        .is_err()
    );
    let run = chat(&m).run.unwrap();
    act(&mut m, Intent::Stop { run });
    settle(&mut m).await;
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.searches, [2]);
    assert_eq!(ledger.classifications, 0);
    assert_eq!(ledger.posts.len(), 1);
    assert_eq!(
        m.state(false).phone.unwrap().notice,
        Some(PhoneNotice::Interrupted)
    );
}

async fn wait_for_search(dir: &Sandbox) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !dir.0.join("started").exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn interrupted_reply_restores_without_work_and_continues_once_without_replaying_the_user() {
    let dir = Sandbox::new();
    let script = Script::new(vec![
        Response::Hold(dir.0.join("started")),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    let id = chat(&m).id;
    submit(&mut m, "one message");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !dir.0.join("started").exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let paint = tokio::time::timeout(Duration::from_secs(6), m.phone.changed())
        .await
        .unwrap();
    assert!(matches!(paint, Change::Paint));
    assert!(m.phone_changed(paint).is_none());
    assert!(Chats::temporary(&dir.0).summary(&id).unwrap().interrupted);
    assert!(m.edit(m.editor, Zeroizing::new("unsent follow-up".into())));
    m.phone.drain().await;
    m.suspend();
    m.suspend();
    assert!(!m.phone.away && m.rows().is_empty());
    dir.open(&mut m, script.clone());
    assert_eq!(chat(&m).id, id);
    assert_eq!(chat(&m).draft, "unsent follow-up");
    assert_eq!(
        m.state(false).phone.unwrap().notice,
        Some(PhoneNotice::Interrupted)
    );
    assert_eq!(script.ledger.lock().unwrap().posts.len(), 1);
    act(&mut m, Intent::ContinuePhone);
    assert!(m.command(Intent::ContinuePhone).is_err());
    settle(&mut m).await;
    assert_eq!(chat(&m).draft, "unsent follow-up");
    assert_eq!(m.state(false).phone.unwrap().notice, None);
    assert_eq!(
        m.rows()
            .iter()
            .filter(|r| r.role.as_deref() == Some("user"))
            .count(),
        1
    );
    let posts = &script.ledger.lock().unwrap().posts;
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[1].to_string().matches("one message").count(), 1);
}

#[tokio::test]
async fn immediate_stop_or_process_exit_returns_an_unadmitted_follow_up_without_reopening_a_finished_turn()
 {
    for kill in [false, true] {
        let dir = Sandbox::new();
        let script = Script::new(vec![Response::Answer]);
        let mut m = Model::new(false);
        dir.open(&mut m, script.clone());
        submit(&mut m, "same text");
        settle(&mut m).await;
        let id = chat(&m).id;
        submit(&mut m, "same text");
        let run = chat(&m).run.unwrap();
        if !kill {
            act(&mut m, Intent::Stop { run });
            settle(&mut m).await;
            assert_eq!(chat(&m).draft, "same text");
            m.persist_editor();
        }
        drop(std::mem::take(&mut m.phone));
        dir.open(&mut m, script.clone());
        assert_eq!(chat(&m).draft, "same text");
        assert_eq!(m.state(false).phone.unwrap().notice, None);
        assert!(m.command(Intent::ContinuePhone).is_err());
        let stored = Chats::temporary(&dir.0).summary(&id).unwrap();
        assert!(!stored.interrupted && stored.users == 1);
        assert_eq!(script.ledger.lock().unwrap().posts.len(), 1);
    }
}

#[tokio::test]
async fn sign_out_cancels_a_running_search_and_clears_the_view() {
    let dir = Sandbox::new();
    let script = Script::new(vec![search(8), Response::Answer]);
    *script.stall_tool.lock().unwrap() = Some(dir.0.join("started"));
    let mut m = Model::new(true);
    m.account = Some(crate::AccountInfo {
        id: Uuid::new_v4(),
        email: None,
        verified: true,
        services: None,
    });
    dir.open(&mut m, script.clone());
    submit(&mut m, "search");
    wait_for_search(&dir).await;
    assert!(chat(&m).review.is_none());
    let lifetime = m.phone.view().unwrap().lifetime.clone();
    assert!(matches!(m.accept(Intent::SignOut), Some(Request::SignOut)));
    assert!(lifetime.is_cancelled() && m.rows().is_empty());
    assert!(m.state(false).phone.is_none());
    assert!(
        m.command(Intent::Decide {
            request: "stale".into(),
            allow: true
        })
        .is_err()
    );
    tokio::task::yield_now().await;
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.searches, [2]);
    assert_eq!(ledger.posts.len(), 1);
}

mod workspaces;

mod python;
