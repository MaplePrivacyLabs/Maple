use super::*;
use crate::{
    AccountInfo,
    remote::{
        LinkId, Notice, Page, PairState, Snapshot, Update,
        tests::{detail, token},
    },
    tasks::{self, Event},
};
use serde_json::json;
use uuid::Uuid;

fn chat() -> Snapshot {
    let mut state = detail();
    state.navigation.runtime_status.active_runs.clear();
    state.navigation.pending_questions.clear();
    let Page::Chat(chat) = &mut state.page else {
        unreachable!()
    };
    Arc::make_mut(chat).session.config_revision = Some(9);
    state
}

fn user(n: u128) -> AccountInfo {
    AccountInfo {
        id: Uuid::from_u128(n),
        email: None,
        verified: true,
    }
}

fn model(state: Snapshot) -> Model {
    let mut model = Model::new(false);
    let _ = model.received(Reply::SignedIn(user(1)), false, false);
    model.selected = Some(Peer {
        name: "Mac".into(),
        endpoint: "a".repeat(64),
        suffix: "aaaaaaaa".into(),
        pairing: PairState::Paired,
        listed: true,
    });
    model.link = Some(LinkId(Uuid::from_u128(1)));
    model.install(state, false);
    model
}

#[tokio::test]
async fn swift_receives_bounded_edits_and_one_full_frame_after_a_gap() {
    let (out, frames) = watch::channel(None);
    let mut model = model(chat());
    let id = model.reopen.clone().unwrap();
    Publication::publish(&out, Some(model.state(false)), model.rows());
    let first = frames::next(frames.clone(), 0).await.unwrap();
    assert_eq!(first.sequence, 1);
    assert!(first.rows.unwrap().reset);
    assert_eq!(first.state.unwrap().stage, Stage::Conversation);
    for revision in 3..=5 {
        let snapshot = model.snapshot.as_mut().unwrap();
        assert_eq!(
            snapshot.fold([token(&id, " delta", revision)]),
            Paint::Timeline
        );
        Publication::publish(&out, None, model.rows());
        if revision == 3 {
            let second = frames::next(frames.clone(), 1).await.unwrap();
            assert!(second.state.is_none());
            let patch = second.rows.unwrap();
            assert!(!patch.reset);
            assert_eq!((patch.start, patch.remove), (0, 1));
            assert_eq!(patch.insert[0].text, "First delta");
        }
    }
    let last = frames::next(frames, 2).await.unwrap();
    assert_eq!(last.sequence, 4);
    assert!(last.state.is_some());
    let patch = last.rows.unwrap();
    assert!(patch.reset);
    assert_eq!(patch.insert[0].text, "First delta delta delta");
}

#[test]
fn replacement_run_cannot_receive_a_steer_queue_or_stop() {
    let mut s = chat();
    s.navigation
        .runtime_status
        .active_runs
        .insert(s.task().unwrap().into(), "active".into());
    let mut m = model(s);
    for delivery in [
        Delivery::Steer { run: "old".into() },
        Delivery::Queue { run: "old".into() },
        Delivery::Send,
    ] {
        assert!(
            m.accept(Intent::Submit {
                delivery,
                text: "draft".into()
            })
            .is_none()
        );
        assert_eq!(m.issue, Some(Problem::Changed.into()));
    }
    assert!(m.accept(Intent::Stop { run: "old".into() }).is_none());
    assert!(
        matches!(m.accept(Intent::Stop { run: "active".into() }), Some(Request::Remote(Action::On(_, Operation::Cancel { run, .. }))) if run == "active")
    );
}

#[test]
fn full_access_requires_matching_settings_and_explicit_confirmation() {
    let mut m = model(chat());
    let full = |revision, confirmed| Intent::SetAccess {
        mode: Access::FullAccess,
        revision,
        confirmed,
    };
    assert!(m.accept(full(8, true)).is_none());
    assert!(m.accept(full(9, false)).is_none());
    assert!(matches!(
        m.accept(full(9, true)),
        Some(Request::Remote(Action::On(
            _,
            Operation::Mode {
                mode: tasks::PermissionMode::FullAccess,
                ..
            }
        )))
    ));
}

fn approval() -> Snapshot {
    let mut state = chat();
    state.navigation.pending_questions = vec![serde_json::from_value(json!({"Question":{
        "session_id": state.task().unwrap(),"request_id":"review","questions":[{"id":"permission",
        "header":"Allow this action?", "question":"Write", "multiSelect":false,
        "options":[{"label":"Allow once","description":""},{"label":"Deny","description":""}],
        "permission":{"tool":"write","reason":"changesProject","mode":"readOnly","action":"demo.py","callId":"call"}}]
    }})).unwrap()];
    state
}

#[test]
fn approval_cannot_survive_a_second_controller_or_use_free_text() {
    let mut m = model(approval());
    let allow = || Intent::Decide {
        request: "review".into(),
        allow: true,
    };
    assert!(matches!(
        m.state(false).chat.unwrap().review.unwrap().kind,
        ReviewKind::Permission {
            prompt: Approval {
                can_allow: true,
                ..
            }
        }
    ));
    assert!(
        m.accept(Intent::Answer {
            request: "review".into(),
            answers: vec![vec!["Allow once".into()]]
        })
        .is_none()
    );
    assert!(matches!(
        m.accept(allow()),
        Some(Request::Remote(Action::On(
            _,
            Operation::Permission {
                decision: tasks::PermissionDecision::AllowOnce,
                ..
            }
        )))
    ));
    m.install(chat(), true);
    assert_eq!(m.state(false).notice, Some(Notice::RequestClosed));
    assert!(m.state(false).chat.unwrap().review.is_none());
    assert!(m.accept(allow()).is_none());
    let mut malformed = approval();
    let Event::Question { questions, .. } = &mut malformed.navigation.pending_questions[0] else {
        unreachable!()
    };
    questions[0].options.clear();
    m.install(malformed, true);
    assert!(matches!(
        m.state(false).chat.unwrap().review.unwrap().kind,
        ReviewKind::Unsupported
    ));
    assert!(m.accept(allow()).is_none());
}

#[test]
fn draft_reappears_only_for_the_same_user_host_store_and_task() {
    let mut m = model(chat());
    let editor = m.editor;
    m.edit(editor, Zeroizing::new("first".into()));
    m.suspend();
    let hidden = m.state(true);
    assert!(hidden.chat.is_none() && hidden.account.is_none() && hidden.selected.is_none());
    assert!(m.rows().is_empty());
    m.received(Reply::SignedIn(user(1)), false, false);
    m.install(chat(), false);
    assert_eq!(m.text.as_str(), "first");
    m.edit(editor, Zeroizing::new("stale".into()));
    assert_eq!(m.text.as_str(), "first");
    m.suspend();
    m.received(Reply::SignedIn(user(2)), false, false);
    assert!(m.selected.is_none() && m.reopen.is_none());
    m.selected = model(chat()).selected;
    m.install(chat(), false);
    assert!(m.text.is_empty());
}

#[test]
fn receipt_lookup_is_the_only_delivery_action_until_resolved() {
    let mut m = model(chat());
    let submit = || Intent::Submit {
        text: "one message".into(),
        delivery: Delivery::Send,
    };
    assert!(m.accept(submit()).is_some());
    let mut state = chat();
    state.unresolved = true;
    state.notice = Some(Notice::Pending);
    m.received(
        Reply::Remote(Ok(Box::new(Update::Viewed(state)))),
        false,
        true,
    );
    assert!(m.text.is_empty());
    assert!(m.accept(submit()).is_none());
    assert!(matches!(
        m.accept(Intent::CheckDelivery),
        Some(Request::Remote(Action::On(_, Operation::Resolve)))
    ));
    m.lose(Problem::Offline.into());
    assert!(matches!(
        m.join(None),
        Some(Request::Remote(Action::Join {
            code: None,
            reopen: Some(_),
            ..
        }))
    ));
}

#[test]
fn only_transient_disconnects_retry_and_never_more_than_three_times() {
    let mut m = model(chat());
    for _ in 0..3 {
        m.lose(Problem::Offline.into());
        assert!(m.retry_at.is_some());
        assert!(m.snapshot.is_none());
        assert!(m.join(None).is_some());
    }
    m.lose(Problem::Offline.into());
    assert!(m.retry_at.is_none());
    for issue in [
        Issue::Plan,
        Issue::Expired,
        Issue::RateLimited,
        Issue::Remote(Problem::Revoked),
    ] {
        let mut m = model(chat());
        m.lose(issue);
        assert!(m.retry_at.is_none());
    }
}

#[cfg(not(target_os = "ios"))]
#[tokio::test]
async fn native_handle_rejects_double_taps_and_closes_the_stream() {
    // Unsupported platform storage yields a blocked state without networking.
    let core = WorkCore::start(
        Profile::local("http://127.0.0.1:31234", &Uuid::new_v4().to_string()).unwrap(),
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut sequence = 0;
        let ticket = loop {
            let frame = core.next_frame(sequence).await.unwrap();
            sequence = frame.sequence;
            if let Some(state) = frame.state
                && !state.busy
            {
                assert_eq!(state.stage, Stage::Blocked);
                break state.ticket;
            }
        };
        assert!(core.dispatch(ticket, Intent::Restore));
        assert!(!core.dispatch(ticket, Intent::SignOut));
        core.close();
        while let Some(frame) = core.next_frame(sequence).await {
            sequence = frame.sequence;
        }
    })
    .await
    .unwrap();
}
