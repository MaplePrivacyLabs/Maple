use super::*;
use crate::tasks::{RunEvent, RunTerminal};

fn opened(state: Snapshot) -> Reply {
    Reply::Remote(Ok(Box::new(Update::Viewed(state))))
}

fn text(reply: &Reply) -> &str {
    let Reply::Remote(Ok(update)) = reply else {
        panic!()
    };
    let Update::Viewed(state) = update.as_ref() else {
        panic!()
    };
    state.chat().unwrap().timeline[0].text.as_deref().unwrap()
}

#[tokio::test]
async fn a_slow_read_does_not_block_the_feed_or_rewind_the_answer() {
    tokio::time::timeout(Duration::from_secs(5), async {
        let (client, mut driver, mut jobs) = WorkCore::channels(false);
        driver.model = model(chat());
        let id = driver.model.link.unwrap();
        let task = driver.model.reopen.clone().unwrap();
        let actor = tokio::spawn(driver.run());
        let (_, ready) = jobs.recv().await.unwrap();
        let (events, feed) = mpsc::channel(8);
        let connected = Update::Connected {
            id,
            feed,
            summaries: Default::default(),
            state: chat(),
        };
        assert!(ready.send(Reply::Remote(Ok(Box::new(connected)))).is_ok());
        let mut seq = 0;
        let ticket = loop {
            let frame = client.next_frame(seq).await.unwrap();
            seq = frame.sequence;
            if let Some(state) = frame.state
                && !state.busy
            {
                break state.ticket;
            }
        };
        assert!(client.dispatch(ticket, Intent::Refresh));
        let (request, reply) = jobs.recv().await.unwrap();
        assert!(matches!(
            request,
            Request::Remote(Action::On(_, Operation::Refresh))
        ));
        let busy = client.next_frame(seq).await.unwrap();
        assert!(busy.state.unwrap().busy);
        seq = busy.sequence;

        // Leave the reply outstanding until well past the channel capacity.
        // The first delta must arrive without waiting for another token.
        events.send(token(&task, "!", 3)).await.unwrap();
        let first = client.next_frame(seq).await.unwrap();
        assert_eq!(first.rows.unwrap().insert[0].text, "First!");
        seq = first.sequence;
        for revision in 4..=35 {
            events.send(token(&task, ".", revision)).await.unwrap();
        }
        let total = format!("First!{}", ".".repeat(32));
        loop {
            let frame = client.next_frame(seq).await.unwrap();
            seq = frame.sequence;
            if frame.rows.unwrap().insert[0].text == total {
                break;
            }
        }
        assert!(!client.dispatch(ticket, Intent::Refresh));
        assert!(reply.send(opened(chat())).is_ok());
        let finished = client.next_frame(seq).await.unwrap();
        assert!(finished.rows.is_none());
        assert!(!finished.state.unwrap().busy);
        let reset = client.next_frame(0).await.unwrap();
        assert_eq!(reset.rows.unwrap().insert[0].text, total);

        // A real loss is different. Even if the next append arrives
        // during recovery, it must wait for the missing prefix.
        events.send(Change::Resync).await.unwrap();
        let (request, recovery) = jobs.recv().await.unwrap();
        assert!(matches!(
            request,
            Request::Remote(Action::On(_, Operation::Refresh))
        ));
        let busy = client.next_frame(finished.sequence).await.unwrap();
        assert!(busy.state.unwrap().busy);
        events.send(token(&task, " suffix", 37)).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(60), client.next_frame(busy.sequence))
                .await
                .is_err()
        );
        let mut baseline = chat();
        let Page::Chat(host) = &mut baseline.page else {
            panic!()
        };
        let host = Arc::make_mut(host);
        host.timeline[0].text = Some("Missing prefix".into());
        host.timeline[0].revision = 36;
        host.timeline_revision = 36;
        assert!(recovery.send(opened(baseline)).is_ok());
        seq = busy.sequence;
        loop {
            let frame = client.next_frame(seq).await.unwrap();
            seq = frame.sequence;
            if let Some(rows) = frame.rows {
                assert!(rows.insert[0].text.starts_with("Missing prefix"));
                if rows.insert[0].text == "Missing prefix suffix" {
                    break;
                }
            }
        }
        client.shutdown();
        let (request, reply) = jobs.recv().await.unwrap();
        assert!(matches!(request, Request::Suspend));
        let _ = reply.send(Reply::SignedOut(None));
        actor.await.unwrap();
    })
    .await
    .unwrap();
}

#[test]
fn a_late_snapshot_never_borrows_tokens_across_task_store_or_history() {
    let mut active = model(chat());
    let task = active.reopen.clone().unwrap();
    let mut stream = stream::Stream::default();
    stream.observe(&mut active, token(&task, " new", 3));
    for i in 0..5 {
        let mut snapshot = chat();
        let Page::Chat(host) = &mut snapshot.page else {
            panic!()
        };
        let host = Arc::make_mut(host);
        match i {
            0 => host.session.id = "different".into(),
            1 => host.store_incarnation = Some("new".into()),
            2 => host.rows_epoch += 1,
            3 => host.timeline_revision = 4,
            _ => host.store_incarnation = None,
        }
        let mut reply = opened(snapshot);
        stream.reconcile(&active, &mut reply);
        assert_eq!(text(&reply), "First");
    }
    stream.observe(
        &mut active,
        Change::Event(Box::new(Event::Run {
            session_id: task,
            run_id: "one".into(),
            event: RunEvent::Finished(RunTerminal::Completed),
        })),
    );
    let mut reply = opened(chat());
    stream.reconcile(&active, &mut reply);
    assert_eq!(text(&reply), "First new");
    assert!(stream.refresh()); // terminal status still needs authoritative state
}

#[test]
fn a_gap_fences_appends_until_the_next_host_snapshot() {
    let mut active = model(chat());
    let task = active.reopen.clone().unwrap();
    let mut stream = stream::Stream::default();
    stream.observe(&mut active, Change::Resync);
    stream.observe(&mut active, token(&task, " missing prefix", 4));
    let mut reply = opened(chat());
    stream.reconcile(&active, &mut reply);
    assert!(stream.refresh());
    assert_eq!(text(&reply), "First");
    assert_eq!(active.rows()[0].text.as_deref(), Some("First"));
}
