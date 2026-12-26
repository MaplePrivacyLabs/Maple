use super::*;
use crate::{
    Change,
    tasks::{Event, RunEvent, TimelineItem},
};
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../../app/src/remote/wire_v7.json")).unwrap()
}

#[tokio::test]
async fn retiring_a_controller_notifies_the_host_before_the_idle_timeout() {
    use iroh::endpoint::ConnectionError;
    use maple_work_remote::wire::ALPN;

    let host = network::bind(SecretKey::generate(), RelayMode::Disabled, false, true)
        .await
        .unwrap();
    let phone = network::bind_controller(SecretKey::generate(), RelayMode::Disabled, false, true)
        .await
        .unwrap();
    // A stale reader holding a transport handle must not keep a slot on
    // the Mac once the account has retired this controller.
    let (_reader, accepted) = timeout(Duration::from_secs(10), async {
        tokio::join!(
            async { phone.connect(host.addr(), ALPN).await.unwrap() },
            async { host.accept().await.unwrap().await.unwrap() }
        )
    })
    .await
    .unwrap();
    drain_endpoint(phone);
    assert!(matches!(
        timeout(Duration::from_secs(3), accepted.closed()).await,
        Ok(ConnectionError::ApplicationClosed(_))
    ));
    host.close().await;
}

pub(crate) fn detail() -> Snapshot {
    let mut fixture = fixture();
    let session = fixture["events"][0]["Event"]["SessionUpdated"]["session"].take();
    let chat = serde_json::from_value(json!({
        "session":session,"timelineRevision":2,"rowsEpoch":1,"timeline":[
            {"id":"turn", "itemType":"message","role":"assistant","merge":"replace",
             "text":"First", "revision":2, "createdMs":1, "live":{"runId":"one","occurrence":0}}
        ],"summaries":{},"queue":{"revision":0,"items":[]},
        "queuePreviews":[],"mcpErrors":[],"liveHasMore":false,"storeIncarnation":"store"
    }))
    .unwrap();
    Snapshot {
        catalog: None,
        editing: None,
        navigation: serde_json::from_value(fixture["bootstrap"].take()).unwrap(),
        page: Page::Chat(Arc::new(chat)),
        notice: None,
        unresolved: false,
        can_send: true,
        children: Some(vec![]),
    }
}

#[test]
fn only_an_explicit_admitted_first_send_remembers_the_chosen_model() {
    use tasks::MessageAction::{Enqueue, Send};
    use work::remember_first_pick;
    let mut chat = detail().chat().unwrap().as_ref().clone();
    chat.session.message_count = 0;
    assert!(!remember_first_pick(
        &chat,
        &Send,
        Some("other"),
        Notice::Sent
    ));
    chat.timeline.clear();
    assert!(remember_first_pick(
        &chat,
        &Send,
        Some("other"),
        Notice::Sent
    ));
    assert!(!remember_first_pick(&chat, &Send, None, Notice::Sent));
    assert!(!remember_first_pick(
        &chat,
        &Enqueue,
        Some("other"),
        Notice::Queued
    ));
    for notice in [Notice::Changed, Notice::Pending, Notice::Refused] {
        assert!(!remember_first_pick(&chat, &Send, Some("other"), notice));
    }
    chat.session.message_count = 2;
    assert!(!remember_first_pick(
        &chat,
        &Send,
        Some("other"),
        Notice::Sent
    ));
}

#[test]
fn model_preview_is_distinct_from_an_effort_change_on_the_host() {
    let snapshot = |level: &str| {
        let mut view = detail();
        let Page::Chat(chat) = &mut view.page else {
            unreachable!()
        };
        let task = &mut Arc::make_mut(chat).session;
        task.model = Some("current".into());
        task.thinking_level = Some(level.into());
        view
    };
    let before = snapshot("low");
    let after = snapshot("high");
    let mut info = Details {
        task: before.task().unwrap().to_owned(),
        model: Some("current".into()),
        usage: None,
        thinking: Some(
            serde_json::from_value(json!({
                "levels":["low","high"],"current":"low","recommended":"high"
            }))
            .unwrap(),
        ),
        integrations: None,
    };
    assert!(info.is_current(&before, &before, None));
    assert!(!info.is_current(&before, &after, None));
    info.thinking.as_mut().unwrap().current = "high".into();
    assert!(info.is_current(&before, &after, None));
    info.model = Some("preview".into());
    assert!(info.is_current(&before, &after, Some("preview")));
    assert!(!info.is_current(&before, &after, None));
}

#[test]
fn reading_older_messages_preserves_the_live_conversation() {
    let mut view = detail();
    let Page::Chat(chat) = &mut view.page else {
        unreachable!()
    };
    Arc::make_mut(chat).before = Some("one".into());
    let id = view.task().unwrap().to_owned();
    let page = |sequence: i64, next: Option<&str>| -> tasks::HistoryPage {
        serde_json::from_value(json!({
            "rowsEpoch": 1, "next": next,
            "rows": [{"rowsEpoch":1,"rowSeq":sequence,"updateSeq":sequence,"item":{
                "id":"turn","itemType":"message","role":"user","merge":"replace",
                "text":"Earlier", "createdMs":1
            }}]
        }))
        .unwrap()
    };
    let first = HistoryRequest::first(&view).unwrap();
    assert_eq!(view.fold([token(&id, " reply", 3)]), Paint::Timeline);
    let past = first.finish(page(4, Some("two"))).unwrap();
    assert!(past.is_current(&view));
    assert_eq!(past.items[0].persisted.as_ref().unwrap().task_id, id);
    assert!(past.newer().is_none());
    let more = past.older().unwrap();
    assert_eq!(more.cursor, "two");
    assert!(more.clone().finish(page(3, Some("one"))).is_err());
    let oldest = more.finish(page(3, None)).unwrap();
    assert!(oldest.older().is_none());
    assert_eq!(oldest.newer().unwrap().cursor, "one");
    assert_eq!(
        view.chat().unwrap().timeline[0].text.as_deref(),
        Some("First reply")
    );
    assert_eq!(view.chat().unwrap().before.as_deref(), Some("one"));
    let Page::Chat(chat) = &mut view.page else {
        unreachable!()
    };
    Arc::make_mut(chat).rows_epoch += 1;
    assert!(!past.is_current(&view));
    let Page::Chat(chat) = &mut view.page else {
        unreachable!()
    };
    Arc::make_mut(chat).rows_epoch = 1;
    Arc::make_mut(chat).store_incarnation = Some("replacement".into());
    assert!(!past.is_current(&view));
}

#[test]
fn approval_preview_never_guesses_the_contents_of_a_write() {
    let mut view = detail();
    let id = view.task().unwrap().to_owned();
    view.navigation
        .runtime_status
        .active_runs
        .insert(id.clone(), "one".into());
    view.navigation.pending_questions = vec![serde_json::from_value(json!({"Question":{
        "session_id": id,"request_id":"pending","questions":[{"id":"permission",
        "header":"Allow this action?", "question":"Write", "multiSelect":false,"options":[],
        "permission":{"tool":"write","reason":"changesProject","mode":"readOnly","action":"demo.py","callId":"call"}}]
    }})).unwrap()];
    let set_rows = |v: &mut Snapshot, rows| {
        let Page::Chat(chat) = &mut v.page else {
            unreachable!()
        };
        Arc::make_mut(chat).timeline = rows;
    };
    let original = json!({
        "id":"tool","itemType":"tool","callId":"call","status":"running","merge":"replace",
        "label":{"kind":"tool","name":"write"},
        "input":{"path":"demo.py","content":"pass\n"},"live":{"runId":"one","occurrence":2},
        "createdMs":1
    });
    let item: TimelineItem = serde_json::from_value(original.clone()).unwrap();
    set_rows(&mut view, vec![item.clone()]);
    assert_eq!(view.proposed_write("pending"), Some("pass\n"));
    assert_eq!(view.proposed_write("old"), None);
    set_rows(&mut view, vec![item.clone(), item]);
    assert_eq!(view.proposed_write("pending"), None);

    for (field, value) in [
        ("truncated", json!(5)),
        ("status", json!("completed")),
        ("callId", json!("previous")),
        ("live", json!({"runId":"other","occurrence":2})),
        ("live", Value::Null),
        ("label", json!({"kind":"tool","name":"edit"})),
        ("label", Value::Null),
        ("input", json!({"path":"different.py","content":"pass"})),
        (
            "input",
            json!({"path":"demo.py","content":"pass","extra":1}),
        ),
    ] {
        let mut row = original.clone();
        row[field] = value;
        set_rows(&mut view, vec![serde_json::from_value(row).unwrap()]);
        assert_eq!(view.proposed_write("pending"), None, "{field}");
    }
    for (text, visible) in [
        ("", true),
        ("first\r\n\tsecond\n", true),
        ("a\rb", false),
        ("a\u{202e}b", false),
        ("a\0b", false),
        ("x".repeat(16385).as_str(), false),
    ] {
        let mut row = original.clone();
        row["input"]["content"] = json!(text);
        set_rows(&mut view, vec![serde_json::from_value(row).unwrap()]);
        assert_eq!(view.proposed_write("pending"), visible.then_some(text));
    }
}

pub(crate) fn token(task: &str, text: &str, revision: u64) -> Change {
    let item: TimelineItem = serde_json::from_value(json!({
        "id":"turn","itemType":"message","role":"assistant","merge":"append","text":text,
        "revision":revision,"createdMs":2,"live":{"runId":"one","occurrence":0}
    }))
    .unwrap();
    Change::Event(Box::new(Event::Run {
        session_id: task.into(),
        run_id: "one".into(),
        event: RunEvent::TimelineItem(item),
    }))
}

#[test]
fn live_text_is_folded_once_in_order_and_only_for_the_current_task() {
    let mut view = detail();
    let id = view.task().unwrap().to_owned();
    assert_eq!(view.fold([token("other", " wrong", 3)]), Paint::Unchanged);
    assert_eq!(
        view.fold([
            token(&id, " second", 3),
            token(&id, " duplicate", 3),
            token(&id, " third", 4)
        ]),
        Paint::Timeline
    );
    let chat = view.chat().unwrap();
    assert_eq!(chat.timeline.len(), 1);
    assert_eq!(chat.timeline[0].text.as_deref(), Some("First second third"));
    // The snapshot fence and per-occurrence live revision serve different purposes.
    assert_eq!(chat.timeline[0].revision, 4);
    assert_eq!(chat.timeline_revision, 2);
}

#[test]
fn lag_and_question_changes_require_snapshot_before_applying_more_deltas() {
    let mut view = detail();
    let id = view.task().unwrap().to_owned();
    for change in [
        Change::Resync,
        Change::Event(Box::new(Event::QuestionResolved {
            request_id: "old".into(),
        })),
        Change::Event(Box::new(Event::Run {
            session_id: id.clone(),
            run_id: "one".into(),
            event: RunEvent::Finished(tasks::RunTerminal::Completed),
        })),
    ] {
        assert_eq!(view.fold([change, token(&id, " stale", 3)]), Paint::Refresh);
        assert_eq!(view.chat().unwrap().timeline_revision, 2);
    }
}

#[test]
fn task_controls_are_never_borrowed_from_another_session() {
    let mut view = detail();
    let id = view.task().unwrap().to_owned();
    view.navigation.pending_questions = vec![Event::Question {
        session_id: "another".into(),
        request_id: "A".into(),
        questions: Vec::new(),
    }];
    let runs = &mut view.navigation.runtime_status.active_runs;
    runs.clear();
    runs.insert("another".into(), "run".into());
    assert!(view.question().is_none());
    assert!(view.run().is_none());
    view.navigation.pending_questions.push(Event::Question {
        session_id: id.clone(),
        request_id: "B".into(),
        questions: Vec::new(),
    });
    view.navigation
        .runtime_status
        .active_runs
        .insert(id, "mine".into());
    assert!(matches!(view.question(),Some(Event::Question{request_id,..}) if request_id=="B"));
    assert_eq!(view.run(), Some("mine"));
}

#[test]
fn new_project_is_available_even_before_the_first_message() {
    let nav = detail().navigation;
    let mut page = tasks::GroupPage {
        groups: Vec::new(),
        archived_count: 0,
        next_cursor: Some("second".into()),
    };
    work::include_empty_projects(&mut page, &nav);
    assert!(page.groups.is_empty());
    page.next_cursor = None;
    work::include_empty_projects(&mut page, &nav);
    let n = page.groups.len();
    assert!(n > 0);
    work::include_empty_projects(&mut page, &nav);
    assert_eq!(n, page.groups.len());
    assert_eq!(page.groups[0].project.root, nav.recent_projects[0].root);
    assert!(page.groups[0].tasks.is_empty());

    // Only an explicit first use of the host's special workspace
    // selects it. A similarly named regular project must not do so.
    let root = page.groups[0].project.root.clone();
    page.groups[0].project.display_name = Some("Maple Workspace".into());
    page.groups[0].project.is_default_workspace = false;
    assert!(!work::needs_workspace_selection(Some(&page), &root).unwrap());
    page.groups[0].project.is_default_workspace = true;
    assert!(work::needs_workspace_selection(Some(&page), &root).unwrap());
    assert!(work::needs_workspace_selection(Some(&page), "unlisted").is_err());
    page.groups[0].project.truncated = true;
    assert!(work::needs_workspace_selection(Some(&page), &root).is_err());
}

#[test]
fn local_discovery_metadata_cannot_redirect_an_authenticated_connection() {
    let key = SecretKey::generate();
    let mut device = RemoteDevice {
        name: "Mac".into(),
        channel: "unpackaged".into(),
        endpoint: key.public().to_string(),
        accepting_connections: true,
        window: None,
        expires_at: now().unwrap() + 100,
        addresses: RemoteAddresses {
            direct: vec!["127.0.0.1:1000".into()],
            relays: vec![],
        },
    };
    assert!(destination(&device, Route::Loopback(3000.try_into().unwrap())).is_ok());
    for addr in ["203.0.113.8:80", "[::]:10", "127.0.0.1:0"] {
        device.addresses.direct = vec![addr.into()];
        assert!(destination(&device, Route::Loopback(3000.try_into().unwrap())).is_err());
    }
    device.addresses.direct = vec!["[::1]:9000".into()];
    assert!(destination(&device, Route::Loopback(3000.try_into().unwrap())).is_ok());
    device
        .addresses
        .relays
        .push("https://relay.example/".into());
    assert!(destination(&device, Route::Loopback(3000.try_into().unwrap())).is_err());
    device.addresses.relays.clear();
    device.expires_at = 0;
    assert!(destination(&device, Route::Loopback(3000.try_into().unwrap())).is_err());
}

#[test]
fn dev_relay_is_pinned_and_never_dials_ip_hints() {
    let profile = Profile::hosted_dev(Route::DevRelay).unwrap();
    assert_eq!(profile.origin(), crate::DEV_API);
    assert_eq!(profile.route.deployment(), "dev");
    let mut d = RemoteDevice {
        name: "Dev".into(),
        channel: "unpackaged".into(),
        endpoint: SecretKey::generate().public().to_string(),
        accepting_connections: true,
        window: None,
        expires_at: now().unwrap() + 60,
        addresses: RemoteAddresses {
            direct: vec!["203.0.113.3:1000".into()],
            relays: vec![],
        },
    };
    assert!(destination(&d, profile.route).is_err());
    for invalid in [
        "https://relay-dev.maple.ai.example/",
        "https://relay-use1.maple.ai/",
        "https://relay-dev.maple.ai/?x",
        "http://relay-dev.maple.ai/",
    ] {
        d.addresses.relays = vec![invalid.into()];
        assert!(destination(&d, profile.route).is_err());
    }
    d.addresses.relays = vec![DEV_RELAY.parse::<iroh::RelayUrl>().unwrap().to_string()];
    let (_, addr) = destination(&d, profile.route).unwrap();
    assert!(addr.ip_addrs().next().is_none());
    assert_eq!(addr.relay_urls().count(), 1);

    let packaged = Profile::hosted_dev(Route::Dev).unwrap();
    assert_eq!(packaged.project, profile.project);
    assert_eq!(packaged.origin(), profile.origin());
    assert!(destination(&d, packaged.route).is_err());
    d.channel = "dev".into();
    assert!(destination(&d, profile.route).is_err());
    let (_, addr) = destination(&d, packaged.route).unwrap();
    assert!(addr.ip_addrs().next().is_none());
    assert_eq!(addr.relay_urls().count(), 1);
    d.channel = "prod".into();
    assert!(destination(&d, packaged.route).is_err());
}

#[test]
fn missing_receipts_need_same_store_before_reporting_non_delivery() {
    let original = Uuid::new_v4();
    let same = original.to_string();
    let replacement = Uuid::new_v4().to_string();
    assert!(matches!(
        work::missing_send(Some(original), Some(&same)),
        Notice::NotSent
    ));
    for (prior, actual) in [
        (None, Some(same.as_str())),
        (Some(original), None),
        (Some(original), Some(replacement.as_str())),
    ] {
        assert!(matches!(
            work::missing_send(prior, actual),
            Notice::Interrupted
        ));
    }
}

#[test]
fn drafts_never_cross_hosts_tasks_or_replaced_stores() {
    let mut drafts = Drafts::default();
    let mut view = detail();
    drafts.save("first", &view, "not sent".into());
    assert!(drafts.take("second", &view).is_none());
    drafts.save("second", &view, "separate".into());
    let Page::Chat(chat) = &mut view.page else {
        unreachable!()
    };
    Arc::make_mut(chat).session.id = "different".into();
    assert!(drafts.take("first", &view).is_none());
    let mut view = detail();
    let Page::Chat(chat) = &mut view.page else {
        unreachable!()
    };
    Arc::make_mut(chat).store_incarnation = Some("restored".into());
    assert!(drafts.take("first", &view).is_none());
    drafts.forget("second");
    assert!(drafts.take("second", &detail()).is_none());
    assert_eq!(
        drafts.take("first", &detail()).unwrap().as_str(),
        "not sent"
    );
    assert!(drafts.take("first", &detail()).is_none());
}

#[test]
fn review_cannot_be_rebased_on_a_different_store_or_permission_revision() {
    let mut before = detail();
    let mut after = detail();
    for view in [&mut before, &mut after] {
        let Page::Chat(chat) = &mut view.page else {
            unreachable!()
        };
        Arc::make_mut(chat).session.config_revision = Some(7);
    }
    assert!(before.same_settings(&after));
    let Page::Chat(chat) = &mut after.page else {
        unreachable!()
    };
    Arc::make_mut(chat).session.config_revision = Some(8);
    assert!(!before.same_settings(&after));
    let Page::Chat(chat) = &mut after.page else {
        unreachable!()
    };
    let chat = Arc::make_mut(chat);
    chat.session.config_revision = Some(7);
    chat.store_incarnation = Some("restored".into());
    assert!(!before.same_settings(&after));
}
