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
        services: None,
        email: None,
        verified: true,
    }
}

fn model(state: Snapshot) -> Model {
    let mut model = Model::new(false);
    let _ = model.received(Reply::SignedIn(user(1)), false, false, false);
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

#[tokio::test]
async fn leaving_for_the_browser_keeps_only_the_single_signed_out_attempt_alive() {
    tokio::time::timeout(Duration::from_secs(5), async {
        for completed in [false, true] {
            let (client, driver, mut jobs) = WorkCore::channels(true);
            let actor = tokio::spawn(driver.run());
            let (request, reply) = jobs.recv().await.unwrap();
            assert!(matches!(request, Request::Restore));
            assert!(reply.send(Reply::SignedOut(None)).is_ok());
            let mut sequence = 0;
            let ticket = loop {
                let frame = client.next_frame(sequence).await.unwrap();
                sequence = frame.sequence;
                if let Some(page) = frame.state
                    && !page.busy
                {
                    assert_eq!(page.stage, Stage::SignedOut);
                    break page.ticket;
                }
            };
            let form = crate::browser_sign_in(crate::SignInProvider::Github, "en".into());
            assert!(client.dispatch(
                ticket,
                Intent::Browser {
                    login: form.clone()
                }
            ));
            let (request, reply) = jobs.recv().await.unwrap();
            assert!(matches!(request, Request::Browser(_)));
            client.foreground(false);
            tokio::task::yield_now().await;
            assert!(!reply.is_closed());
            assert!(!client.dispatch(ticket, Intent::Discover));
            if completed {
                assert!(reply.send(Reply::SignedIn(user(1))).is_ok());
                // Never discover in the background, even with a valid grant.
                let (request, reply) = jobs.recv().await.unwrap();
                assert!(matches!(request, Request::Suspend));
                assert!(reply.send(Reply::SignedOut(None)).is_ok());
                client.foreground(true);
                let (request, reply) = jobs.recv().await.unwrap();
                assert!(matches!(request, Request::Restore));
                assert!(reply.send(Reply::SignedIn(user(1))).is_ok());
                let (request, reply) = jobs.recv().await.unwrap();
                assert!(matches!(request, Request::Discover));
                assert!(reply.send(Reply::Computers(Err(Issue::Plan))).is_ok());
            } else {
                assert!(reply.send(Reply::SignedOut(Some(Issue::Browser))).is_ok());
                tokio::task::yield_now().await;
                client.foreground(true);
                loop {
                    let frame = client.next_frame(sequence).await.unwrap();
                    sequence = frame.sequence;
                    if let Some(page) = frame.state
                        && !page.busy
                    {
                        assert_eq!(page.stage, Stage::SignedOut);
                        assert!(matches!(page.issue, Some(Issue::Browser)));
                        break;
                    }
                }
            }
            client.shutdown();
            while let Some((request, reply)) = jobs.recv().await {
                assert!(matches!(request, Request::Suspend));
                let _ = reply.send(Reply::SignedOut(None));
            }
            actor.await.unwrap();
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_sign_out_accepted_just_before_background_or_close_reaches_the_worker_once() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (client, driver, mut jobs) = WorkCore::channels(false);
        let actor = tokio::spawn(driver.run());
        let (restore, reply) = jobs.recv().await.unwrap();
        assert!(matches!(restore, Request::Restore));
        assert!(reply.send(Reply::Blocked(Issue::Locked)).is_ok());
        let mut sequence = 0;
        let ticket = loop {
            let frame = client.next_frame(sequence).await.unwrap();
            sequence = frame.sequence;
            if let Some(state) = frame.state
                && !state.busy
            {
                break state.ticket;
            }
        };
        // No yield between the button press and the lifecycle callbacks.
        assert!(client.dispatch(ticket, Intent::SignOut));
        client.foreground(false);
        client.shutdown();
        let (command, reply) = jobs.recv().await.unwrap();
        assert!(matches!(command, Request::SignOut));
        assert!(reply.send(Reply::SignedOut(None)).is_ok());
        while let Some((command, reply)) = jobs.recv().await {
            assert!(matches!(command, Request::Suspend));
            let _ = reply.send(Reply::SignedOut(None));
        }
        actor.await.unwrap();
    })
    .await
    .unwrap();
}

#[test]
fn a_backgrounded_screen_cannot_enqueue_actions_on_a_fast_resume() {
    let (client, mut driver, _) = WorkCore::channels(false);
    driver.model = model(chat());
    driver.publish(false);
    let ticket = driver.model.ticket;
    client.foreground(false);
    assert!(!client.dispatch(ticket, Intent::Projects));
    client.foreground(true);
    assert!(!client.dispatch(ticket, Intent::Projects));
    assert!(driver.commands.try_recv().is_err());
}

#[test]
fn a_mislinked_client_cannot_start_the_other_deployment() {
    assert!(Deployment::DevRelay.profile("local").is_none());
    assert!(Deployment::Local.profile("dev-relay").is_none());
    assert!(Deployment::Local.profile("prod").is_none());
    for lane in ["", "local", "dev-relay", "benchmark", "prod"] {
        assert!(Deployment::Dev.profile(lane).is_none());
    }
    assert!(Deployment::DevRelay.profile("dev").is_none());
    assert!(Deployment::Local.profile("dev").is_none());
    let dev = Deployment::Dev.profile("dev").unwrap();
    assert_eq!(dev.route.channel(), "dev");
    assert_eq!(dev.route.deployment(), "dev");
    assert!(dev.is_dev_relay());
    assert!(
        Deployment::DevRelay
            .profile("dev-relay")
            .unwrap()
            .is_dev_relay()
    );
}

#[tokio::test]
async fn a_stop_is_one_notice_but_other_errors_survive_even_with_matching_prose() {
    let m = model(chat());
    let mut cancelled = m.rows()[0].clone();
    cancelled.item_type = "error".into();
    cancelled.text = Some("Maple request cancelled".into());
    cancelled.label = Some(json!({"kind":"error-agent","name":"cancelled"}));
    let mut stop = cancelled.clone();
    stop.item_type = "system".into();
    stop.label = Some(json!({"kind":"stopped"}));
    stop.text = Some("Stopped by user".into());
    stop.live.as_mut().unwrap().occurrence = 2;
    let (tx, rx) = watch::channel(None);
    Publication::publish(&tx, Some(m.state(false)), std::slice::from_ref(&cancelled));
    let first = frames::next(rx.clone(), 0).await.unwrap();
    assert_eq!(first.rows.unwrap().insert[0].kind, RowKind::Cancelled);
    Publication::publish(&tx, None, &[cancelled.clone(), stop.clone()]);
    let edit = frames::next(rx.clone(), first.sequence)
        .await
        .unwrap()
        .rows
        .unwrap();
    assert_eq!(
        (edit.remove, edit.insert.len(), edit.insert[0].kind),
        (1, 1, RowKind::Stopped)
    );
    cancelled.label = None;
    Publication::publish(&tx, None, &[cancelled, stop]);
    let full = frames::next(rx, 0).await.unwrap().rows.unwrap();
    assert_eq!(full.insert.len(), 2);
    assert_eq!(full.insert[0].kind, RowKind::Error);
}

#[test]
fn a_late_acknowledgement_only_clears_the_submitted_draft() {
    for next in [None, Some("next thought")] {
        let (client, mut driver, _) = WorkCore::channels(false);
        driver.model = model(chat());
        let editor = driver.model.editor;
        let send = driver.model.accept(Intent::Submit {
            text: "message".into(),
            delivery: Delivery::Send,
        });
        assert!(send.is_some());
        driver.publish(true);
        if let Some(text) = next {
            client.edit_draft(editor, text.into());
        }
        let mut snapshot = chat();
        snapshot.notice = Some(Notice::Sent);
        driver.received(
            Reply::Remote(Ok(Box::new(Update::Viewed(snapshot)))),
            false,
            true,
        );
        assert_eq!(driver.model.text.as_str(), next.unwrap_or_default());
        assert_eq!(driver.model.editor == editor, next.is_some());
    }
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
    assert!(
        m.accept(Intent::SkipQuestion {
            request: "review".into()
        })
        .is_none()
    );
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
    assert_ne!(m.state(false).notice, Some(Notice::RequestClosed));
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
    m.received(Reply::SignedIn(user(1)), false, false, false);
    m.install(chat(), false);
    assert_eq!(m.text.as_str(), "first");
    m.edit(editor, Zeroizing::new("stale".into()));
    assert_eq!(m.text.as_str(), "first");
    m.suspend();
    m.received(Reply::SignedIn(user(2)), false, false, false);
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
        false,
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

#[cfg(not(any(target_os = "ios", target_os = "android")))]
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
        core.shutdown();
        core.foreground(true);
        core.shutdown();
        assert!(!core.dispatch(ticket, Intent::Restore));
        while let Some(frame) = core.next_frame(sequence).await {
            sequence = frame.sequence;
        }
    })
    .await
    .unwrap();
}

#[test]
fn matching_titles_and_task_ids_stay_separate_when_switching_computers() {
    use crate::{
        Computer,
        remote::{
            Action, ActivityKind,
            activity::{Entry, Summary},
        },
    };
    let mut model = model(chat());
    let task = model.reopen.clone().unwrap();
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    for endpoint in [&a, &b] {
        model
            .peers
            .push(Computer::saved(endpoint.clone(), PairState::Paired));
    }
    let host = Summary {
        store: Some("store".into()),
        entries: vec![Entry {
            task: task.clone(),
            title: "Same title".into(),
            key: "one".into(),
            kind: ActivityKind::Completed,
            when: std::time::Instant::now(),
        }],
        ..Default::default()
    };
    let board = std::collections::BTreeMap::from([(a.clone(), host.clone()), (b.clone(), host)]);
    model.activity.update(board.clone());
    model.read_visible();
    let rows = model.state(false).activity;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].endpoint, b);
    assert!(rows[0].unread);
    let id = rows[0].id;
    assert!(model.edit(model.editor, Zeroizing::new("mine".into())));
    model.activity.update(board);
    assert!(matches!(model.accept(Intent::OpenActivity{id}),
        Some(Request::Remote(Action::Join{host,code:None,reopen:Some(selected),..}))
            if host==b && selected==task));
    model.install(chat(), false);
    assert!(model.text.is_empty());
    assert!(model.state(false).activity.is_empty());
    assert!(model.accept(Intent::OpenActivity { id }).is_none());
    assert_eq!(model.issue, Some(Issue::Remote(Problem::Changed)));
    assert_eq!(model.drafts.take(&a, &chat()).unwrap().as_str(), "mine");
}

#[test]
fn replaced_requests_offline_hosts_and_sign_out_expire_notification_targets() {
    use crate::{
        Computer,
        remote::{
            ActivityKind,
            activity::{Entry, Summary},
        },
    };
    let mut model = model(chat());
    let host = "b".repeat(64);
    model
        .peers
        .push(Computer::saved(host.clone(), PairState::Paired));
    let update = |id: &str| {
        std::collections::BTreeMap::from([(
            host.clone(),
            Summary {
                store: Some("store".into()),
                entries: vec![Entry {
                    task: "other".into(),
                    title: "Example".into(),
                    key: id.into(),
                    kind: ActivityKind::Permission,
                    when: std::time::Instant::now(),
                }],
                ..Default::default()
            },
        )])
    };
    model.activity.update(update("first"));
    let id = model.state(false).activity[0].id;
    model.activity.update(update("second"));
    assert!(model.jump(id).is_err());
    let second = model.state(false).activity[0].id;
    model.activity.update(Default::default());
    assert!(model.jump(second).is_err());
    model.activity.update(update("third"));
    model.suspend();
    assert!(model.state(true).activity.is_empty());
    model.clear_session(Stage::SignedOut, None);
    assert!(model.state(false).connected.is_empty());
    assert!(model.activity.inbox.is_none());
}

#[test]
fn another_task_starting_or_asking_does_not_reload_the_open_conversation() {
    let mut state = chat();
    let mut status = state.navigation.runtime_status.clone();
    status.active_runs.insert("other".into(), "run".into());
    let mut event = |event| state.fold([Change::Event(Box::new(event))]);
    assert_eq!(event(Event::RuntimeStatus(status)), Paint::Unchanged);
    assert_eq!(
        event(Event::Question {
            session_id: "other".into(),
            request_id: "question".into(),
            questions: vec![]
        }),
        Paint::Unchanged
    );
    assert_eq!(
        event(Event::QuestionResolved {
            request_id: "question".into()
        }),
        Paint::Refresh
    );
    let id = state.task().unwrap().to_owned();
    assert_eq!(
        state.fold([Change::Event(Box::new(Event::Question {
            session_id: id,
            request_id: "visible".into(),
            questions: vec![],
        }))]),
        Paint::Refresh
    );
}

#[test]
fn previews_are_tied_to_visible_rows_and_markdown_images_are_host_owned() {
    let mut snapshot = chat();
    let Page::Chat(page) = &mut snapshot.page else {
        unreachable!()
    };
    let row = &mut Arc::make_mut(page).timeline[0];
    row.text = Some(
        concat!(
            "![img](copy.png) [save](brief.pdf) [duplicate](brief.pdf) ",
            "[web](https://example.org/) [no](data:text/plain,abc) [fragment](#here) ",
            "\u{60}[inline](skipped)\u{60}\n\n    [code](ignored)\n"
        )
        .into(),
    );
    row.input = Some(
        json!({"markdownImages":[{"id":"a".repeat(32),"name":"img.png","source":"copy.png","size":2,"mimeType":"image/png"}]}),
    );
    let files = files::references(row);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].key, "a".repeat(32));
    let key = TranscriptRow::key(0, row);
    let mut m = model(snapshot);
    let open = |row: &str, file| Intent::OpenFile {
        row: row.into(),
        file,
    };
    assert!(m.accept(open("wrong", files[0].clone())).is_none());
    let mut replacement = files[1].clone();
    replacement.key = "/not/on/this/row".into();
    assert!(m.accept(open(&key, replacement)).is_none());
    assert!(matches!(
        m.accept(open(&key, files[1].clone())),
        Some(Request::Remote(Action::On(_, Operation::Download { .. })))
    ));
}

#[tokio::test]
async fn an_upload_allows_stop_but_a_partial_selection_is_never_sent() {
    use crate::remote::files::{UploadPhase, fixture};
    let mut active = chat();
    active
        .navigation
        .runtime_status
        .active_runs
        .insert(active.task().unwrap().into(), "current".into());
    let mut m = model(active);
    m.files.active.extend([fixture(true), fixture(false)]);
    assert!(
        m.accept(Intent::Submit {
            delivery: Delivery::Queue {
                run: "current".into()
            },
            text: "both".into()
        })
        .is_none()
    );
    assert!(matches!(
        m.accept(Intent::Stop {
            run: "current".into()
        }),
        Some(Request::Remote(Action::On(_, Operation::Cancel { .. })))
    ));
    m.suspend();
    tokio::task::yield_now().await;
    m.install(chat(), false);
    assert!(m.files.active[0].view().phase == UploadPhase::Ready);
    assert!(m.files.active[1].view().phase == UploadPhase::Failed);
    let submit = || Intent::Submit {
        delivery: Delivery::Send,
        text: String::new(),
    };
    assert!(m.accept(submit()).is_none());
    m.link = Some(LinkId(Uuid::new_v4()));
    let operation = m.files.active[1].operation().to_owned();
    assert!(matches!(
        m.accept(Intent::DiscardFile { operation }),
        Some(Request::Remote(Action::On(_, Operation::Discard { .. })))
    ));
    assert!(
        matches!(m.accept(submit()),Some(Request::Remote(Action::On(_,Operation::Send{attachments,..}))) if attachments==["a".repeat(32)])
    );
    let mut posted = chat();
    posted.notice = Some(Notice::Sent);
    m.received(
        Reply::Remote(Ok(Box::new(Update::Viewed(posted)))),
        false,
        true,
        false,
    );
    assert!(m.files.active.is_empty());
}

#[test]
fn side_threads_accept_only_their_own_stream_and_never_enter_a_run_or_queue() {
    use crate::tasks::SideQuestionEvent;
    let mut state = chat();
    let task = state.task().unwrap().to_string();
    state
        .navigation
        .runtime_status
        .active_runs
        .insert(task.clone(), "main".into());
    let mut m = model(state);
    let Some(Request::Remote(Action::On(
        _,
        Operation::Ask {
            request,
            prior,
            question,
            ..
        },
    ))) = m.accept(Intent::Submit {
        text: "/btw first".into(),
        delivery: Delivery::Queue { run: "main".into() },
    })
    else {
        panic!()
    };
    assert!(prior.is_empty());
    assert_eq!(question, "first");
    assert!(m.text.is_empty() && m.side.waiting());
    let chunk = |id: &str, session: &str, event: SideQuestionEvent| {
        Change::Event(Box::new(Event::SideQuestion {
            session_id: session.into(),
            request_id: id.into(),
            event,
        }))
    };
    assert!(!m.side.apply(
        &task,
        &[
            chunk("stale", &task, SideQuestionEvent::Finished),
            chunk(&request, "other", SideQuestionEvent::Chunk("stale".into())),
        ]
    ));
    assert!(m.side.apply(
        &task,
        &[
            chunk(&request, &task, SideQuestionEvent::Chunk("answer".into())),
            chunk(&request, &task, SideQuestionEvent::Finished),
        ]
    ));
    let Some(Request::Remote(Action::On(_, Operation::Ask { prior, .. }))) =
        m.accept(Intent::Ask {
            question: "second".into(),
        })
    else {
        panic!()
    };
    assert_eq!(prior.len(), 1);
    assert_eq!(prior[0].answer, "answer");
    assert!(m.side.apply(&task, &[Change::Resync]));
    assert!(m.side.turns[1].status == AnswerState::Interrupted);
    m.suspend();
    assert!(m.side.turns.is_empty());
    assert!(m.state(false).panel.is_none());
}

#[test]
fn background_agent_controls_follow_the_host_identity_after_the_parent_stops() {
    let mut state = chat();
    let task = state.task().unwrap().to_owned();
    state.children = Some(vec![tasks::Subagent {
        id: "row".into(),
        task: "Inspect".into(),
        background: true,
        elapsed_ms: 10,
        activity: None,
        external: Some(tasks::ExternalAgent {
            provider: "maple".into(),
            agent_id: "runner".into(),
            model: None,
        }),
    }]);
    let change = |id: &str| {
        Change::Event(Box::new(Event::Run {
            session_id: id.into(),
            run_id: "finished".into(),
            event: tasks::RunEvent::SubagentActivity {
                id: "row".into(),
                tool: "write".into(),
            },
        }))
    };
    assert!(!state.observe_agents(&[change("other")]));
    assert!(state.observe_agents(&[change(&task)]));
    let mut m = model(state);
    let child = m.state(false).chat.unwrap().agents.unwrap().remove(0);
    assert!(child.background && child.can_stop);
    assert_eq!(child.activity.as_deref(), Some("write"));
    assert!(m.accept(Intent::StopChild { id: "stale".into() }).is_none());
    assert!(
        matches!(m.accept(Intent::StopChild{id:child.id}),Some(Request::Remote(Action::On(_,Operation::Control{control:crate::remote::controls::Control::StopChild{agent,..},..}))) if agent=="runner")
    );
}

#[test]
fn tool_reports_project_actions_and_omission_only_when_asked() {
    let mut m = model(chat());
    let Page::Chat(page) = &mut m.snapshot.as_mut().unwrap().page else {
        unreachable!()
    };
    let item = &mut Arc::make_mut(page).timeline[0];
    item.item_type = "tool".into();
    item.output = Some(json!({"content":[{"type":"image","dataOmitted":true}],
        "structuredContent":{"mapleExternalAgent":{"provider":"codex","status":"completed",
        "commands":[{"command":"cargo test","status":"completed"}],"todos":[{"text":"inspect","completed":true}],
        "fileChanges":[{"path":"sample.rs","kind":"edit"}],"toolCounts":{"read":2}}}}));
    let row = TranscriptRow::key(0, item);
    m.accept(Intent::ToolDetail { row });
    let Some(Panel::PreviewTool {
        report: Some(report),
    }) = m.state(false).panel
    else {
        panic!()
    };
    assert_eq!(report.omitted_images, 1);
    let child = report.delegation.unwrap();
    assert_eq!(child.tools, ["read × 2"]);
    assert_eq!(child.files, ["edit · sample.rs"]);
    assert_eq!(child.commands, ["completed · cargo test"]);
}

#[test]
fn editing_requires_the_matching_hold_and_full_text_and_preserves_an_unsent_draft() {
    let mut state = chat();
    let Page::Chat(chat) = &mut state.page else {
        unreachable!()
    };
    let task = chat.session.id.clone();
    Arc::make_mut(chat).queue=serde_json::from_value(json!({"revision":6,"items":[
        {"queueId":"next","messageId":"original","sessionId":task,"createdMs":7,"text":"first","attachments":[]}
    ]})).unwrap();
    let mut m = model(state);
    m.edit(m.editor, Zeroizing::new("later".into()));
    let save = |revision| Intent::EditQueued {
        id: "next".into(),
        revision,
        text: "second".into(),
    };
    assert!(m.accept(save(6)).is_none());
    assert!(matches!(
        m.accept(Intent::BeginEdit {
            id: "next".into(),
            revision: 6
        }),
        Some(Request::Remote(Action::On(
            _,
            Operation::BeginEdit { revision: 6, .. }
        )))
    ));
    let snapshot = m.snapshot.as_mut().unwrap();
    snapshot.editing = Some("next".into());
    let Page::Chat(chat) = &mut snapshot.page else {
        unreachable!()
    };
    Arc::make_mut(chat).queue_previews.push("next".into());
    assert!(m.accept(save(6)).is_none());
    let Page::Chat(chat) = &mut m.snapshot.as_mut().unwrap().page else {
        unreachable!()
    };
    Arc::make_mut(chat).queue_previews.clear();
    assert!(m.accept(save(5)).is_none());
    assert!(m.accept(Intent::EndEdit { id: "other".into() }).is_none());
    assert!(matches!(m.accept(save(6)),
        Some(Request::Remote(Action::On(_,Operation::Send{action:tasks::MessageAction::EditQueued{queue_id},text,..}))) if queue_id=="next" && text=="second"));
    assert_eq!(m.text.as_str(), "later");
    assert!(matches!(
        m.accept(Intent::EndEdit { id: "next".into() }),
        Some(Request::Remote(Action::On(_, Operation::EndEdit { .. })))
    ));
}

mod live;
mod resume;
mod transcript;

mod organization;

#[tokio::test]
async fn phone_files_follow_their_message_and_only_virtual_markdown_links_are_active() {
    use crate::documents::PhoneDocument;
    let id = Uuid::new_v4().to_string();
    let selection = PhoneDocument {
        id: Uuid::new_v4().to_string(),
        name: "ledger.xlsx".into(),
        handle: "f12345678.xlsx".into(),
        size: 42,
        turn: 1,
        generated: false,
        pending: false,
    };
    let draft = PhoneDocument {
        id: id.clone(),
        name: "report.docx".into(),
        handle: "f98765432.docx".into(),
        size: 27,
        turn: 1,
        generated: true,
        pending: false,
    };
    let scratch = PhoneDocument {
        id: Uuid::new_v4().to_string(),
        name: "calculation.xlsx".into(),
        handle: "f91234567.xlsx".into(),
        ..draft.clone()
    };
    let Page::Chat(page) = chat().page else {
        unreachable!()
    };
    let line = |role: &str, text: &str| {
        let mut item = page.timeline[0].clone();
        item.item_type = "message".into();
        item.role = Some(role.into());
        item.text = Some(text.into());
        item.input = None;
        item
    };
    let mut items = vec![
        line("user", "Use the ledger."),
        line("assistant", "I made a report."),
        line("user", "What happened?"),
        line("assistant", "Done."),
    ];
    let state = || {
        let mut state = Model::new(false).state(false);
        state.phone = Some(PhoneState {
            documents: vec![selection.clone(), draft.clone(), scratch.clone()],
            all_chats: false,
            notice: None,
        });
        state
    };
    let (tx, rx) = tokio::sync::watch::channel(None);
    Publication::publish(&tx, Some(state()), &items);
    let rows = frames::next(rx.clone(), 0)
        .await
        .unwrap()
        .rows
        .unwrap()
        .insert;
    assert_eq!(rows[0].files[0].key, selection.id);
    assert_eq!(rows[1].files[0].key, draft.id);
    assert_eq!(rows[1].files[1].key, scratch.id);
    assert!(rows[2..].iter().all(|row| row.files.is_empty()));
    let url = draft.link();
    items[1].text = Some(format!(
        "[Report]({url}) [device](file:///tmp/path) [elsewhere](notes.md) \
         [bad]({url}/more) [scheme](maple-file://chat/{id}) [web](https://example.org/) \
         \x60[code]({url})\x60"
    ));
    // A headless stream patch must inherit the current chat's link policy.
    Publication::publish(&tx, None, &items);
    let rows = frames::next(rx.clone(), 0)
        .await
        .unwrap()
        .rows
        .unwrap()
        .insert;
    assert!(
        rows[1].files.is_empty(),
        "a reply with file links leaves scratch files in Files and needs no duplicate cards"
    );
    let links = rows[1]
        .blocks
        .as_ref()
        .unwrap()
        .iter()
        .flat_map(|b| &b.spans)
        .filter_map(|s| s.link.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(
        links,
        [
            format!("maple-file://chat/{id}"),
            "https://example.org/".to_owned()
        ]
    );
    Publication::publish(&tx, Some(Model::new(false).state(false)), &items);
    let remote = frames::next(rx, 0).await.unwrap().rows.unwrap().insert;
    assert!(
        remote[1]
            .blocks
            .as_ref()
            .unwrap()
            .iter()
            .flat_map(|b| &b.spans)
            .filter_map(|s| s.link.as_ref())
            .all(|link| link.starts_with("https://"))
    );
    assert!(remote[1].files.iter().any(|f| f.key == "notes.md"));
}
