use super::*;
use crate::remote::Directory;

fn paired(endpoint: String, inbox: crate::remote::activity::Inbox) -> Reply {
    Reply::Computers(Ok(Directory {
        peers: vec![crate::Computer::saved(endpoint, PairState::Paired)],
        inbox,
    }))
}

#[test]
fn cold_launch_skips_the_picker_only_while_restoring_a_saved_destination() {
    let endpoint = "a".repeat(64);
    for paired_now in [true, false] {
        let mut m = Model::new(false);
        m.signed_in_as = Some(user(1).id);
        m.restore_focus = true;
        m.library.remember(Some(crate::storage::library::Focus {
            host: endpoint.clone(),
            store: "store".into(),
            task: Some("task".into()),
        }));
        assert!(matches!(
            m.received(Reply::SignedIn(user(1)), false, false, false),
            Some(Request::Discover)
        ));
        assert_eq!(m.state(true).stage, Stage::Restoring);
        let (_tx, inbox) = watch::channel(Default::default());
        let host = if paired_now {
            endpoint.clone()
        } else {
            "b".repeat(64)
        };
        let join = m.received(paired(host, inbox), false, false, false);
        if !paired_now {
            assert!(join.is_none() && m.library.focus().is_none());
            assert_eq!(m.state(false).stage, Stage::Computers);
            continue;
        }
        assert!(matches!(
            join,
            Some(Request::Remote(Action::Join {
                host, code: None, reopen: Some(task), expected_store: Some(store)
            })) if host == endpoint && task == "task" && store == "store"
        ));
        assert_eq!(m.state(true).stage, Stage::Restoring);
        m.received(
            Reply::Remote(Err(Issue::Remote(Problem::Revoked))),
            false,
            false,
            false,
        );
        assert_eq!(m.state(false).stage, Stage::Disconnected);
    }
    let mut fresh = Model::new(false);
    fresh.received(Reply::SignedIn(user(1)), false, false, false);
    assert_eq!(fresh.state(true).stage, Stage::Computers);
}

#[tokio::test]
async fn foreground_round_trip_never_publishes_a_pop_or_replays_a_write() {
    tokio::time::timeout(Duration::from_secs(4), async {
        let (client, mut driver, mut jobs) = WorkCore::channels(false);
        driver.model = model(chat());
        let endpoint = driver.model.selected.as_ref().unwrap().endpoint.clone();
        let task = driver.model.reopen.clone().unwrap();
        let actor = tokio::spawn(driver.run());
        let (Request::Restore, ready) = jobs.recv().await.unwrap() else {
            panic!()
        };
        assert!(
            ready
                .send(Reply::Remote(Ok(Box::new(Update::Viewed(chat())))))
                .is_ok()
        );
        let mut seq = 0;
        let first = loop {
            let frame = client.next_frame(seq).await.unwrap();
            seq = frame.sequence;
            if let Some(state) = frame.state
                && !state.busy
            {
                break state;
            }
        };
        let chat_state = first.chat.unwrap();
        let editor = chat_state.editor;
        client.edit_draft(editor, "Keep this".into());
        client.foreground(false);
        // The OS may coalesce background and foreground before the actor runs.
        client.foreground(true);
        let (Request::Suspend, suspended) = jobs.recv().await.unwrap() else {
            panic!()
        };
        let frozen = client.next_frame(seq).await.unwrap();
        seq = frozen.sequence;
        assert!(frozen.rows.is_none());
        let page = frozen.state.unwrap();
        assert_eq!(page.stage, Stage::Conversation);
        assert!(page.busy && page.resuming && page.ticket == 0);
        assert!(page.panel.is_none() && page.account.unwrap().services.is_none());
        assert_eq!(page.chat.unwrap().draft, "Keep this");
        assert!(!client.dispatch(first.ticket, Intent::Refresh));
        client.edit_draft(editor, "Too late".into());
        assert!(suspended.send(Reply::SignedOut(None)).is_ok());
        let (Request::Restore, restore) = jobs.recv().await.unwrap() else {
            panic!()
        };
        assert!(restore.send(Reply::SignedIn(user(1))).is_ok());
        let (Request::Discover, peers) = jobs.recv().await.unwrap() else {
            panic!()
        };
        let (_activity, inbox) = watch::channel(Default::default());
        assert!(peers.send(paired(endpoint.clone(), inbox)).is_ok());
        let (
            Request::Remote(Action::Join {
                host,
                code: None,
                reopen,
                ..
            }),
            join,
        ) = jobs.recv().await.unwrap()
        else {
            panic!()
        };
        assert_eq!(endpoint, host);
        assert_eq!(reopen.as_ref(), Some(&task));
        // No intervening computer list, empty transcript, or connecting page.
        assert_eq!(client.next_frame(0).await.unwrap().sequence, seq);
        let (_tx, feed) = mpsc::channel(1);
        let new = Update::Connected {
            id: LinkId(Uuid::from_u128(2)),
            feed,
            summaries: Default::default(),
            state: chat(),
        };
        assert!(join.send(Reply::Remote(Ok(Box::new(new)))).is_ok());
        let fresh = client.next_frame(seq).await.unwrap();
        assert!(fresh.rows.is_none());
        let page = fresh.state.unwrap();
        assert!(!page.busy && !page.resuming && page.ticket > first.ticket);
        assert_eq!(page.session_scope, first.session_scope);
        assert_eq!(page.stage, Stage::Conversation);
        let current = page.chat.unwrap();
        assert_eq!(current.id, task);
        assert_ne!(current.editor, editor);
        assert_eq!(current.draft_scope, chat_state.draft_scope);
        assert_eq!(current.draft, "Keep this");
        client.shutdown();
        let (Request::Suspend, stop) = jobs.recv().await.unwrap() else {
            panic!()
        };
        assert!(stop.send(Reply::SignedOut(None)).is_ok());
        actor.await.unwrap();
    })
    .await
    .unwrap();
}

#[test]
fn only_the_verified_draft_can_receive_a_picker_result_on_return() {
    for scenario in ["same", "store", "epoch", "task", "other host", "no store"] {
        let (_client, mut d, _jobs) = WorkCore::channels(false);
        d.model = model(chat());
        let initial = d.model.editor;
        for _ in 0..2 {
            d.freeze_presentation();
            d.model.suspend();
            let _ = d.received(Reply::SignedIn(user(1)), false, false);
            let mut next = chat();
            let Page::Chat(detail) = &mut next.page else {
                unreachable!()
            };
            let detail = Arc::make_mut(detail);
            match scenario {
                "store" => detail.store_incarnation = Some("replacement".into()),
                "epoch" => detail.rows_epoch += 1,
                "task" => detail.session.id = "other".into(),
                "other host" => d.model.selected.as_mut().unwrap().endpoint = "b".repeat(64),
                "no store" => detail.store_incarnation = None,
                _ => {}
            }
            d.model.install(next, false);
            d.publish(false);
            assert_eq!(d.model.draft_scope() == initial, scenario == "same");
            assert!(!d.model.edit(initial, "stale".to_string().into()));
        }
        d.model.editor += 1;
        assert_ne!(d.model.draft_scope(), initial);
    }
}

#[tokio::test(start_paused = true)]
async fn a_radio_outage_keeps_the_preview_while_only_transient_reads_retry() {
    let (client, mut driver, mut jobs) = WorkCore::channels(false);
    driver.model = model(chat());
    driver.freeze_presentation();
    driver.model.suspend();
    let seq = client.next_frame(0).await.unwrap().sequence;
    let start = Instant::now();
    let check = async {
        let mut stream = stream::Stream::default();
        let reply = driver
            .request_with_resume(Request::Restore, &mut stream)
            .await
            .unwrap();
        let discover = driver.received(reply, false, false).unwrap();
        driver.publish(true);
        let reply = driver
            .request_with_resume(discover, &mut stream)
            .await
            .unwrap();
        assert!(matches!(reply, Reply::Computers(Err(Issue::RateLimited))));
    };
    let radio = async {
        for seconds in [0, 1, 3, 7] {
            let (Request::Restore, tx) = jobs.recv().await.unwrap() else {
                panic!()
            };
            assert_eq!(start.elapsed().as_secs(), seconds);
            let result = if seconds < 7 {
                Reply::Blocked(Issue::Unavailable)
            } else {
                Reply::SignedIn(user(1))
            };
            assert!(tx.send(result).is_ok());
        }
        for error in [Issue::Unavailable, Issue::RateLimited] {
            let (Request::Discover, tx) = jobs.recv().await.unwrap() else {
                panic!()
            };
            assert_eq!(client.next_frame(0).await.unwrap().sequence, seq);
            assert!(tx.send(Reply::Computers(Err(error))).is_ok());
        }
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(check, radio)
    })
    .await
    .unwrap();
    assert_eq!(start.elapsed().as_secs(), 8);
}

#[tokio::test(start_paused = true)]
async fn slow_verification_does_not_create_a_chain_of_long_network_timeouts() {
    let (_client, mut driver, mut jobs) = WorkCore::channels(false);
    driver.model = model(chat());
    driver.freeze_presentation();
    let check = async {
        let result = driver
            .request_with_resume(Request::Restore, &mut stream::Stream::default())
            .await;
        assert!(matches!(result, Some(Reply::Blocked(Issue::Unavailable))));
    };
    let slow = async {
        for _ in 0..2 {
            let (Request::Restore, tx) = jobs.recv().await.unwrap() else {
                panic!()
            };
            tokio::time::sleep(Duration::from_secs(15)).await;
            assert!(tx.send(Reply::Blocked(Issue::Unavailable)).is_ok());
        }
    };
    tokio::time::timeout(Duration::from_secs(35), async { tokio::join!(check, slow) })
        .await
        .unwrap();
}

#[tokio::test]
async fn revocation_failed_verification_and_another_user_replace_the_cached_screen() {
    for reply in [
        Reply::SignedIn(user(2)),
        Reply::SignedOut(Some(Issue::Expired)),
        Reply::Blocked(Issue::Locked),
    ] {
        let (client, mut driver, _) = WorkCore::channels(false);
        driver.model = model(chat());
        driver.publish(false);
        let scope = driver.model.session_scope;
        driver.freeze_presentation();
        driver.model.suspend();
        driver.publish(true);
        let frame = client.next_frame(0).await.unwrap();
        assert!(frame.state.unwrap().resuming);
        let job = driver.received(reply, false, false);
        driver.publish(job.is_some());
        let frame = client.next_frame(frame.sequence).await.unwrap();
        assert!(frame.rows.unwrap().insert.is_empty());
        let page = frame.state.unwrap();
        assert!(page.session_scope > scope);
        assert!(!page.resuming && page.selected.is_none() && page.chat.is_none());
        assert!(driver.resume.is_none() && driver.model.reopen.is_none());
    }
}

#[tokio::test]
async fn second_app_switch_during_discovery_keeps_the_original_frame() {
    let (client, mut d, _) = WorkCore::channels(false);
    d.model = model(chat());
    d.freeze_presentation();
    let first = client.next_frame(0).await.unwrap();
    for _ in 0..3 {
        d.model.suspend();
        d.received(Reply::SignedIn(user(1)), false, false);
        d.publish(true);
        d.freeze_presentation();
        assert_eq!(client.next_frame(0).await.unwrap().sequence, first.sequence);
    }
    // The original pairing has since been removed. Don't follow a new host.
    assert!(
        d.received(
            paired("b".repeat(64), watch::channel(Default::default()).1),
            false,
            false
        )
        .is_none()
    );
    d.publish(false);
    let page = client
        .next_frame(first.sequence)
        .await
        .unwrap()
        .state
        .unwrap();
    assert_eq!(page.stage, Stage::Computers);
    assert!(page.chat.is_none() && page.selected.is_none() && !page.resuming);
}
