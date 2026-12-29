use super::*;
use uuid::Uuid;

const ACCOUNT: &str = "account";
const TASK: &str = "01234567-89ab-7def-8123-456789abcdef";

fn fixture() -> Value {
    serde_json::from_str(include_str!("../../../../app/src/remote/wire_v7.json")).unwrap()
}

fn id() -> Uuid {
    Uuid::parse_str("d0c0caaa-90f4-46eb-b78a-747130b56187").unwrap()
}

pub(super) fn peer() -> PeerInfo {
    peer_info().decode(json!({
        "protocol": {"version": "7.2.0", "capabilities": ["task_settings_v1", "future_feature"]},
        "running": {"version":"0.0.35","source_sha":"fixture","platform":"darwin-aarch64"}
    })).unwrap()
}

fn detail() -> TaskDetail {
    let mut session = fixture()["events"][0]["Event"]["SessionUpdated"]["session"].take();
    session["configRevision"] = json!(0);
    open_task(ACCOUNT, TASK)
        .decode(json!({
            "session": session, "timelineRevision": 2, "rowsEpoch": 2, "before": "older",
            "timeline": [
                {"id":"same", "itemType":"message", "role":"user", "text":"Inspect",
                 "createdMs":1, "merge":"replace",
                 "persisted":{"taskId":TASK, "rowsEpoch":2, "rowSeq":6, "updateSeq":6}},
                {"id":"same", "itemType":"message", "role":"assistant", "text":"Hi ",
                 "createdMs":2, "merge":"replace", "revision":2,
                 "live":{"runId":"run", "occurrence":1}}
            ],
            "summaries":{}, "queue":{"revision":0, "items":[]}, "queuePreviews":[],
            "mcpErrors":[], "liveHasMore": false, "storeIncarnation":"store"
        }))
        .unwrap()
}

#[test]
fn the_open_page_resolves_summaries_by_stored_occurrence() {
    let mut chat = detail();
    chat.summaries
        .insert(format!("stored:{TASK}:2:6"), "One".into());
    chat.summaries.insert("same".into(), "Ambiguous".into());
    let mut second = chat.timeline[0].clone();
    second.persisted.as_mut().unwrap().row_seq = 7;
    chat.timeline.push(second);
    let mut chat = chat.with_summaries();
    assert_eq!(chat.timeline[0].summary.as_deref(), Some("One"));
    assert!(chat.timeline[1].summary.is_none());
    assert!(chat.timeline[2].summary.is_none());
    chat.rows_epoch += 1;
    assert!(chat.with_summaries().timeline[0].summary.is_none());
}

#[test]
fn deployed_v7_pages_and_events_decode_without_an_agent_runtime() {
    let mut f = fixture();
    assert_eq!(navigation_bootstrap(ACCOUNT).params, json!([ACCOUNT]));
    assert_eq!(task_bootstrap(ACCOUNT).params, json!([ACCOUNT, null]));
    let nav = navigation_bootstrap(ACCOUNT)
        .decode(f["bootstrap"].take())
        .unwrap();
    assert!(!nav.runtime_status.running);
    assert!(nav.store_incarnation.is_none());
    assert_eq!(nav.recent_projects[0].name_revision, 1);
    let page = list_tasks(ACCOUNT, Section::Active, None, None)
        .decode(f["tasks"]["Response"]["result"]["Ok"].take())
        .unwrap();
    assert_eq!(page.tasks[0].uuid, TASK);
    let projects = list_projects(ACCOUNT, None)
        .decode(f["project_page"].take())
        .unwrap();
    assert_eq!(
        projects.projects[0].display_name.as_deref(),
        Some("Shared project")
    );
    assert_eq!(
        subscribe(ACCOUNT, 1, Some(TASK)).params,
        f["paged_commands"][4]["params"]
    );
    assert_eq!(
        subscribe(ACCOUNT, 2, None).params,
        json!([ACCOUNT, {"intent":2,"tasks":[]}])
    );
    for entry in f["events"].as_array().unwrap() {
        let _: Event = serde_json::from_value(entry["Event"].clone()).unwrap();
    }
    let outcome = resolve_send(&peer(), id())
        .unwrap()
        .decode(f["receipt"]["Response"]["result"]["Ok"].take())
        .unwrap();
    assert!(matches!(outcome, SendOutcome::Interrupted));
}

#[test]
fn group_continuations_keep_the_pin_scope_and_host_root() {
    let mut f = fixture();
    assert_eq!(
        recent_project_groups(ACCOUNT).params,
        json!([ACCOUNT, {"limitGroups":5, "perProject":4, "cursor":null}])
    );
    let groups = list_project_groups(ACCOUNT, None);
    assert_eq!(
        groups.params,
        json!([ACCOUNT, {"limitGroups":20, "perProject":20, "cursor":null}])
    );
    let page = groups
        .decode(json!({
            "groups":[{"project": f["project_page"]["projects"][0].take(),
              "tasks": f["tasks"]["Response"]["result"]["Ok"]["tasks"].take(),
              "more":{"active":"cursor-a"}}], "archived_count":3, "next_cursor":"cursor-b"
        }))
        .unwrap();
    let group = &page.groups[0];
    let next = list_tasks(
        ACCOUNT,
        Section::Active,
        Some(&group.project.root),
        group.more.active.as_deref(),
    );
    assert_eq!(
        next.params,
        json!([ACCOUNT, {"section":"active","project":"/project",
        "cursor":"cursor-a", "limit":50, "pins":"ignore"}])
    );
    assert_eq!(page.next_cursor.as_deref(), Some("cursor-b"));
    assert!(group.more.settled.is_none());
}

#[test]
fn append_replacement_and_storage_promotion_share_one_visible_occurrence() {
    let mut task = detail();
    let event: Event = serde_json::from_value(fixture()["events"][1]["Event"].take()).unwrap();
    let Event::Run {
        session_id,
        event: RunEvent::TimelineItem(mut item),
        ..
    } = event
    else {
        panic!()
    };
    assert_eq!(
        task.apply_timeline_item("other", item.clone()),
        TimelineChange::Ignored
    );
    assert_eq!(
        task.apply_timeline_item(&session_id, item.clone()),
        TimelineChange::Applied
    );
    assert_eq!(
        task.apply_timeline_item(&session_id, item.clone()),
        TimelineChange::Ignored
    );
    assert_eq!(task.timeline.len(), 2);
    assert_eq!(task.timeline[0].text.as_deref(), Some("Inspect"));
    assert_eq!(task.timeline[1].text.as_deref(), Some("Hi hello"));
    item.revision = 4;
    item.merge = "replace".into();
    item.text = Some("Hi hello 🌲".into());
    assert_eq!(
        task.apply_timeline_item(TASK, item.clone()),
        TimelineChange::Applied
    );
    assert_eq!(task.timeline[1].text.as_deref(), Some("Hi hello 🌲"));
    item.revision = 5;
    item.persisted.as_mut().unwrap().update_seq = 8;
    assert_eq!(
        task.apply_timeline_item(TASK, item.clone()),
        TimelineChange::Ignored
    );
    item.persisted.as_mut().unwrap().rows_epoch = 3;
    assert_eq!(
        task.apply_timeline_item(TASK, item),
        TimelineChange::Refresh
    );
}

#[test]
fn stale_deltas_cannot_extend_an_authoritative_page() {
    let mut task = detail();
    let mut item = task.timeline[1].clone();
    item.merge = "append".into();
    assert_eq!(
        task.apply_timeline_item(TASK, item.clone()),
        TimelineChange::Ignored
    );
    item.revision = 9;
    item.live.as_mut().unwrap().occurrence = 2;
    task.live_has_more = true;
    assert_eq!(
        task.apply_timeline_item(TASK, item),
        TimelineChange::Refresh
    );
    let page = history_before(ACCOUNT, TASK, task.before.as_ref().unwrap()).decode(json!({
        "rowsEpoch": 2, "rows":[{"rowsEpoch":2, "rowSeq":1, "updateSeq":5,
        "item":{"id":"old", "itemType":"message", "role":"user", "merge":"replace", "createdMs":1}}]
    })).unwrap();
    let old = page.rows.into_iter().next().unwrap().into_item(TASK);
    let read = read_row(ACCOUNT, old.persisted.as_ref().unwrap(), 0);
    assert_eq!(read.params[1]["updateSeq"], 5);
    assert_eq!(read.params[1]["task"], TASK);
}

#[test]
fn a_guarded_send_has_a_header_identity_and_resolves_as_a_scalar() {
    let peer = peer();
    let task = detail();
    assert_eq!(task.session.permission_mode, PermissionMode::FullAccess);
    let catalog = model_catalog_entry(ACCOUNT, "fixture-model")
        .decode(json!({"context_window":32000, "vision":true, "reasoning":{}}))
        .unwrap();
    let send = send_message(ACCOUNT, &peer, &task, id(), "Inspect", catalog.as_ref()).unwrap();
    assert_eq!(send.method, Method::SendMessage);
    assert_eq!(send.send_id, Some(id().to_string()));
    assert_eq!(
        send.params,
        json!([ACCOUNT, {
            "sessionId": TASK, "text":"Inspect", "model":"fixture-model","contextLimit":32000,
            "visionCapable":true, "steer":false, "queueId":null, "attachments":[],
            "expectedSettings":{"incarnation":"store", "revision":0, "permissionMode":"fullAccess"},
            "action":{"kind":"send"}
        }])
    );
    let resolve = resolve_send(&peer, id()).unwrap();
    assert_eq!(resolve.method, Method::ResolveSend);
    assert_eq!(resolve.params, id().to_string());
    assert!(resolve.send_id.is_none());
    let admitted = json!({"status":"admitted","runId":"run","disposition":"queued","queueId":"q"});
    assert!(
        matches!(send.decode(admitted.clone()).unwrap(), SendDecision::Admitted {
        disposition: SendDisposition::Queued, queue_id: Some(q), .. } if q=="q")
    );
    assert!(
        matches!(resolve.decode(json!({"Finished":{"Ok":admitted}})).unwrap(),
        SendOutcome::Finished(Ok(SendDecision::Admitted { run_id, .. })) if run_id=="run")
    );
    assert!(matches!(
        resolve.decode(json!("Pending")).unwrap(),
        SendOutcome::Pending
    ));
    assert!(matches!(
        resolve.decode(json!("Missing")).unwrap(),
        SendOutcome::Missing
    ));
    assert!(matches!(
        resolve
            .decode(json!({"Finished":{"Err":"host error"}}))
            .unwrap(),
        SendOutcome::Finished(Err(_))
    ));
    assert!(
        resolve
            .decode(json!({"Finished":{"Ok":{"status":"invalid"}}}))
            .is_err()
    );
    assert!(matches!(
        send.decode(json!("legacy-run")).unwrap(),
        SendDecision::Admitted {
            disposition: SendDisposition::Started,
            ..
        }
    ));
}

#[test]
fn task_settings_are_scoped_to_a_confirmed_version_and_capability() {
    let mut peer = peer();
    let mut task = detail();
    let update =
        update_task_settings(ACCOUNT, &peer, &task, id(), PermissionMode::ReadOnly).unwrap();
    assert_eq!(
        update.params,
        json!([ACCOUNT,{
            "sessionId":TASK, "expectedIncarnation":"store","baseRevision":0,
            "operationId":id().to_string(),"patch":{"permissionMode":"readOnly"}
        }])
    );
    let resolve = resolve_task_settings_change(ACCOUNT, &peer, &task, id()).unwrap();
    assert_eq!(resolve.params[1]["lostBaseRevision"], 0);
    assert_eq!(resolve.params[1]["expectedIncarnation"], "store");
    let current = json!({"incarnation":"store","revision":1,"settings":{"permissionMode":"auto"}});
    let session = fixture()["events"][0]["Event"]["SessionUpdated"]["session"].take();
    assert!(matches!(
        update
            .decode(json!({"status":"conflict", "reason":"revision_conflict",
        "current": current, "session":session}))
            .unwrap(),
        SettingsUpdate::Conflict { .. }
    ));
    let rejected = json!({"status":"rejected","reason":"settingsMismatch","current":current});
    let outcome = resolve_send(&peer, id())
        .unwrap()
        .decode(json!({"Finished":{"Ok":rejected}}))
        .unwrap();
    assert!(
        matches!(outcome,SendOutcome::Finished(Ok(SendDecision::Rejected {
        reason:SendRejectionReason::SettingsMismatch, current
    })) if current.revision == 1)
    );
    task.session.config_revision = None;
    assert!(matches!(
        send_message(ACCOUNT, &peer, &task, id(), "draft", None),
        Err(TaskError::MissingSettings)
    ));
    task.session.config_revision = Some(0);
    for version in ["8.0.0", "7.invalid"] {
        peer.protocol.version = version.into();
        assert!(!peer.supports_task_settings());
    }
    peer.protocol.version = "7.2.0".into();
    peer.protocol.capabilities.clear();
    assert!(matches!(
        send_message(ACCOUNT, &peer, &task, id(), "draft", None),
        Err(TaskError::UnsupportedSettings)
    ));
    assert!(resolve_send(&peer, id()).is_err());
    assert!(update_task_settings(ACCOUNT, &peer, &task, id(), PermissionMode::Auto).is_err());
    assert!(resolve_task_settings_change(ACCOUNT, &peer, &task, id()).is_err());
    assert_eq!(cancel_run(ACCOUNT, "run").params, json!([ACCOUNT, "run"]));
}

#[test]
fn unsupported_commands_are_never_sent_as_task_messages() {
    for input in [
        "  /btw private question",
        "/new",
        "/compact",
        "/project-skill notes",
    ] {
        assert!(matches!(
            send_message(ACCOUNT, &peer(), &detail(), id(), input, None),
            Err(TaskError::UnsupportedCommand)
        ));
    }
    assert!(send_message(ACCOUNT, &peer(), &detail(), id(), "/usr/bin", None).is_ok());
}

#[test]
fn a_created_task_needs_a_fresh_open_and_progress_snapshot() {
    let session = fixture()["events"][0]["Event"]["SessionUpdated"]["session"].take();
    let create = create_session(ACCOUNT, "/project", Some("fixture-model"), None);
    assert_eq!(create.method, Method::CreateSession);
    assert_eq!(
        create.params,
        json!([ACCOUNT, {
            "projectRoot":"/project", "title":null, "model":"fixture-model",
            "contextLimit":null, "mcpServerNames":null
        }])
    );
    assert!(create.send_id.is_none());
    let created = create
        .decode(json!({
            "session":session, "timeline":[], "mcpErrors":[],
            "queue":{"revision":0, "items":[]}
        }))
        .unwrap();
    assert_eq!(created.session.id, TASK);
    let open = open_task(ACCOUNT, &created.session.id);
    assert_eq!(
        open.params,
        json!([ACCOUNT, {"task": TASK, "limitRows":100,"limitBytes":524288}])
    );
    let children = session_subagents(ACCOUNT, &created.session.id)
        .decode(json!([{
            "id":"child", "task":"review", "background":true, "elapsedMs":1500, "activity":"read",
            "external":{"provider":"fixture", "agentId":"remote-agent"}
        }]))
        .unwrap();
    assert_eq!(children[0].activity.as_deref(), Some("read"));
    let progress: Event = serde_json::from_value(json!({"Run": {
        "session_id": TASK, "run_id": "run",
        "event": {"QueueChanged": {"revision":2,"items":[{
             "queueId":"queue", "messageId":"message", "sessionId":TASK, "text":"Next",
             "createdMs":42, "attachments":[]
        }]}}
    }}))
    .unwrap();
    assert!(
        matches!(progress, Event::Run {event:RunEvent::QueueChanged(q), ..}
        if q.items[0].text == "Next" && q.revision == 2)
    );
}

#[test]
fn uncertain_row_order_and_identity_request_a_refresh() {
    let mut task = detail();
    let mut old_page = task.timeline[0].clone();
    old_page.persisted.as_mut().unwrap().row_seq = 5;
    let mut unversioned = task.timeline[1].clone();
    unversioned.revision = 0;
    let mut conflicting = task.timeline[1].clone();
    conflicting.revision = 4;
    conflicting.persisted = task.timeline[0].persisted.clone();
    for mut item in [old_page, unversioned, conflicting] {
        item.text = Some("stale".into());
        assert_eq!(
            task.apply_timeline_item(TASK, item),
            TimelineChange::Refresh
        );
    }
    assert_eq!(task.timeline.len(), 2);
    assert_eq!(task.timeline[0].text.as_deref(), Some("Inspect"));
    assert_eq!(task.timeline[1].text.as_deref(), Some("Hi "));
}

fn permission() -> Event {
    serde_json::from_value(json!({"Question": {
        "session_id":TASK, "request_id":"r",
        "questions":[{"id":"permission", "header":"Allow this action?", "question":"Test",
            "multiSelect":false, "options":[{"label":"Allow once","description":""},{"label":"Deny","description":""}],
            "permission":{"reason":"changesProject", "tool":"edit", "action":"notes.txt", "mode":"readOnly"}}]
    }})).unwrap()
}

#[test]
fn only_an_explicit_choice_can_populate_the_approval_slot() {
    let mut card = permission();
    assert!(answer_question(ACCOUNT, &card, &[vec!["Allow once".into()]]).is_err());
    let allow = answer_permission(ACCOUNT, &card, PermissionDecision::AllowOnce).unwrap();
    assert_eq!(
        allow.params,
        json!([
            ACCOUNT,
            "r",
            r#"{"answers":{"permission":{"answers":["Allow once"]}}}"#
        ])
    );
    assert_eq!(allow.method, Method::AnswerQuestion);
    assert!(allow.send_id.is_none());
    assert!(!allow.decode(json!(false)).unwrap());
    let Event::Question { questions, .. } = &mut card else {
        panic!()
    };
    questions[0].permission.as_mut().unwrap().mode = None;
    assert!(answer_permission(ACCOUNT, &card, PermissionDecision::AllowOnce).is_err());
    assert!(answer_permission(ACCOUNT, &card, PermissionDecision::Deny).is_ok());
    for (reason, action) in [
        ("unknownReason", "notes.txt"),
        ("changesProject", "a [81 characters not shown] b"),
    ] {
        let mut card = permission();
        let Event::Question { questions, .. } = &mut card else {
            panic!()
        };
        let prompt = questions[0].permission.as_mut().unwrap();
        prompt.reason = reason.into();
        prompt.action = action.into();
        assert!(answer_permission(ACCOUNT, &card, PermissionDecision::AllowOnce).is_err());
        assert!(answer_permission(ACCOUNT, &card, PermissionDecision::Deny).is_ok());
    }
    let ordinary: Event = serde_json::from_value(json!({"Question":{
        "session_id":TASK,"request_id":"ordinary",
        "questions":[{"id":"topic","header":"Topic","question":"Which?","multiSelect":false,"options":[]}]
    }})).unwrap();
    assert!(answer_permission(ACCOUNT, &ordinary, PermissionDecision::AllowOnce).is_err());
    assert!(skip_question(ACCOUNT, &card).is_err());
    assert_eq!(
        skip_question(ACCOUNT, &ordinary).unwrap().params,
        json!([ACCOUNT, "ordinary", ""])
    );
    let answer = answer_question(ACCOUNT, &ordinary, &[vec!["Topic A".into()]]).unwrap();
    assert_eq!(
        answer.params,
        json!([
            ACCOUNT,
            "ordinary",
            r#"{"answers":{"topic":{"answers":["Topic A"]}}}"#
        ])
    );
}

#[test]
fn queue_and_steering_share_the_guarded_send_protocol() {
    let mut task = detail();
    task.queue = serde_json::from_value(json!({"revision":1,"items":[
        {"queueId":"q","messageId":"m","sessionId":TASK,"createdMs":11,"text":"latest","attachments":[]}
    ]})).unwrap();
    let peer = peer();
    let run_id = "r".to_string();
    let steer = MessageAction::Steer {
        run_id: run_id.clone(),
    };
    let queued = MessageAction::SteerQueued {
        run_id,
        queue_id: "q".into(),
    };
    let check = |task: &TaskDetail, action: &MessageAction, text: &str| {
        prepare_message(
            ACCOUNT,
            &peer,
            task,
            id(),
            Message {
                attachments: &[],
                text,
                action,
                catalog: None,
                next_model: None,
            },
        )
    };
    for (action, body, intent) in [
        (&MessageAction::Enqueue, "later", json!({"kind":"enqueue"})),
        (&steer, "now", json!({"kind":"steer","runId":"r"})),
        (
            &queued,
            "",
            json!({"kind":"steerQueued","runId":"r","queueId":"q"}),
        ),
    ] {
        let call = check(&task, action, body).unwrap();
        assert_eq!(call.send_id, Some(id().to_string()));
        let params = &call.params[1];
        assert_eq!(params["action"], intent);
        assert_eq!(params["steer"], intent["runId"].is_string());
        assert_eq!(params["queueId"], intent["queueId"]);
        assert_eq!(params["text"], body);
        assert_eq!(params["expectedSettings"]["incarnation"], "store");
        assert_eq!(params["expectedSettings"]["permissionMode"], "fullAccess");
    }
    assert!(check(&task, &queued, "stale text").is_err());
    assert!(
        check(
            &task,
            &MessageAction::Steer {
                run_id: String::new()
            },
            "bad"
        )
        .is_err()
    );
    assert!(check(&task, &MessageAction::Enqueue, " ").is_err());
    assert_eq!(
        cancel_queued_message(ACCOUNT, &task, "q").unwrap().params,
        json!([ACCOUNT, TASK, "q"])
    );
    let hold = QueueHold::new(ACCOUNT, &task, "q").unwrap();
    assert!(hold.current(&task));
    assert_eq!(hold.begin().method, Method::BeginQueuedMessageEdit);
    assert_eq!(hold.begin().params, json!([ACCOUNT, TASK, "q"]));
    assert_eq!(hold.full().method, Method::QueuedMessage);
    assert_eq!(
        hold.full().params,
        json!([ACCOUNT,{"task":TASK,"queueId":"q"}])
    );
    assert_eq!(hold.end().method, Method::EndQueuedMessageEdit);
    assert_eq!(hold.end().params, hold.begin().params);
    task.queue.revision += 1;
    assert!(!hold.current(&task));
    task.queue.revision -= 1;
    task.queue.items[0].session_id = "different".into();
    assert!(!hold.current(&task));
    assert!(QueueHold::new(ACCOUNT, &task, "q").is_err());
    assert!(check(&task, &queued, "").is_err());
    assert!(cancel_queued_message(ACCOUNT, &task, "q").is_err());
}

#[test]
fn model_effort_and_context_requests_target_only_the_selected_task() {
    let peer = peer();
    let detail = detail();
    let cat = model_catalog_entry(ACCOUNT, "next")
        .decode(json!({"context_window":42000,"vision":true}))
        .unwrap();
    let build = |action: &MessageAction| {
        prepare_message(
            ACCOUNT,
            &peer,
            &detail,
            id(),
            Message {
                attachments: &[],
                text: "New turn",
                action,
                next_model: Some("next"),
                catalog: cat.as_ref(),
            },
        )
    };
    let send = build(&MessageAction::Send).unwrap();
    assert_eq!(send.params[1]["model"], "next");
    assert_eq!(send.params[1]["contextLimit"], 42000);
    assert_eq!(send.params[1]["expectedSettings"]["revision"], 0);
    assert_eq!(detail.session.model.as_deref(), Some("fixture-model"));
    assert!(build(&MessageAction::Enqueue).is_err());
    assert!(build(&MessageAction::Steer { run_id: "r".into() }).is_err());
    let context = context_usage(ACCOUNT, TASK, Some("next"));
    assert_eq!(context.method, Method::ContextUsage);
    assert_eq!(context.params, json!([ACCOUNT, TASK, "next"]));
    assert_eq!(
        context.decode(json!([20, 42000])).unwrap(),
        Some((20, 42000))
    );
    let query = thinking_state(ACCOUNT, TASK, "next");
    assert_eq!(query.params, json!([ACCOUNT, TASK, "next"]));
    let pick = set_thinking_level(ACCOUNT, TASK, "next", "low");
    assert_eq!(pick.method, Method::SetThinkingLevel);
    assert_eq!(pick.params, json!([ACCOUNT, TASK, "next", "low"]));
    let info = pick
        .decode(json!({"levels":["off","low"],"current":"low","recommended":"off"}))
        .unwrap();
    assert_eq!(info.current, "low");
}

#[test]
fn prompts_only_reference_host_attachment_ids_and_keep_a_send_receipt() {
    let detail = detail();
    let attachment = "a".repeat(32);
    let send = |files: &[String], text: &str| {
        prepare_message(
            ACCOUNT,
            &peer(),
            &detail,
            id(),
            Message {
                attachments: files,
                text,
                action: &MessageAction::Send,
                next_model: None,
                catalog: None,
            },
        )
    };
    let call = send(std::slice::from_ref(&attachment), "").unwrap();
    assert_eq!(call.params[1]["attachments"], json!([attachment]));
    assert_eq!(call.send_id, Some(id().to_string()));
    assert!(send(&[], "").is_err());
    assert!(send(&["/private/file.png".into()], "send").is_err());
    assert!(send(&[attachment.clone(), attachment.clone()], "send").is_err());
    assert!(send(&[attachment], "/btw keep it separate").is_err());
}

#[test]
fn task_integration_names_do_not_identify_a_provider_without_the_kind() {
    let servers=tools::integrations(ACCOUNT,TASK).decode(json!([
        {"name":"maple","kind":"mcp","displayName":"Custom","description":"","transport":"stdio","available":true,"enabled":false},
        {"name":"maple","kind":"external_agent","displayName":"Maple","description":"","transport":"native","available":true,"enabled":false}
    ])).unwrap();
    for (tool, kind) in servers.iter().zip(["mcp", "external_agent"]) {
        let set = tools::set_integration(ACCOUNT, TASK, tool, true).unwrap();
        assert_eq!(set.params, json!([ACCOUNT, TASK, "maple", kind, true]));
        assert!(tools::set_integration(ACCOUNT, TASK, tool, false).is_err());
    }
    let mut unavailable = servers[0].clone();
    unavailable.available = false;
    assert!(tools::set_integration(ACCOUNT, TASK, &unavailable, true).is_err());
}
#[test]
fn new_project_operations_observe_separate_host_capabilities() {
    let mut mac = peer();
    assert!(tools::folders(ACCOUNT, &mac, None, None, false).is_none());
    assert!(tools::scratch(ACCOUNT, &mac).is_none());
    mac.protocol.capabilities.push("project_folders_v1".into());
    let browse = tools::folders(ACCOUNT, &mac, Some("root"), Some("entry"), true).unwrap();
    assert_eq!(
        browse.params,
        json!([ACCOUNT,{"path":"root","after":"entry","limit":80,"showHidden":true}])
    );
    assert!(tools::scratch(ACCOUNT, &mac).is_none());
    mac.protocol.capabilities.push("scratch_project_v1".into());
    assert_eq!(
        tools::scratch(ACCOUNT, &mac).unwrap().params,
        json!([ACCOUNT])
    );
    let ask = tools::ask(
        ACCOUNT,
        TASK,
        "side",
        &[tools::SideTurn {
            question: "one".into(),
            answer: "two".into(),
        }],
        "three",
    );
    assert_eq!(ask.method, Method::AskSideQuestion);
    assert_eq!(
        ask.params,
        json!([ACCOUNT,TASK,"side",[{"question":"one","answer":"two"}],"three"])
    );
    assert!(ask.send_id.is_none());
}
