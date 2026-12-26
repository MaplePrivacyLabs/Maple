use super::*;
use serde_json::json;

fn row(kind: &str) -> TimelineItem {
    serde_json::from_value(json!({
        "id":"repeated-id", "itemType":kind, "createdMs":1, "merge":"replace",
        "live":{"runId":"r","occurrence":2}, "title":"read",
        "input":{"path":"guide.md"}, "status":"running"
    }))
    .unwrap()
}

#[test]
fn thinking_has_one_early_attempt_and_one_final_attempt_only() {
    let mut item = row("thinking");
    let mut label = Label::default();
    let mut ask = |len, live, label: &mut Label| {
        item.text = Some("🌙".repeat(len));
        label.prepare("a", "t", &item, live, true)
    };
    assert!(ask(299, true, &mut label).is_none());
    assert!(ask(199, false, &mut label).is_none());
    let (request, early) = ask(300, true, &mut label).unwrap();
    assert!(early);
    assert_eq!(request.params[2], "🌙".repeat(300));
    assert!(ask(401, false, &mut label).is_none());
    label.finish(Some("  Considering options\nignored".into()), true);
    assert!(!label.save);
    assert_eq!(label.text.as_deref(), Some("Considering options"));
    assert!(ask(500, true, &mut label).is_none());
    let (_, early) = ask(600, false, &mut label).unwrap();
    assert!(!early);
    label.finish(Some("Chose the second route".into()), false);
    assert!(label.save);
    assert_eq!(label.text.as_deref(), Some("Chose the second route"));
    assert!(ask(600, false, &mut label).is_none());
}

#[test]
fn tool_input_is_capability_gated_and_older_hosts_wait_for_output() {
    let mut item = row("tool");
    let mut label = Label::default();
    assert!(label.prepare("a", "t", &item, true, false).is_none());
    let (request, early) = Label::default()
        .prepare("a", "t", &item, true, true)
        .unwrap();
    assert!(!early);
    assert_eq!(request.params, json!(["a","t","read",{"path":"guide.md"}]));
    item.status = Some("completed".into());
    item.output = Some(json!({"content": [{"text":"Winter notes"}]}));
    let (request, _) = label.prepare("a", "t", &item, false, false).unwrap();
    assert_eq!(request.params[4], "Winter notes");
    label.finish(None, false);
    assert!(!label.save);
    assert!(label.prepare("a", "t", &item, false, false).is_none());
    for input in [
        json!({"todos":[]}),
        json!({"data":"x".repeat(20_000)}),
        Value::Null,
    ] {
        item.input = Some(input);
        assert!(
            Label::default()
                .prepare("a", "t", &item, false, true)
                .is_none()
        );
    }
}

#[test]
fn a_label_follows_the_exact_commit_and_never_a_repeated_presentation_id() {
    let mut item = row("tool");
    let mut label = Label::default();
    label.bind(&item);
    let mut other = item.clone();
    other.live.as_mut().unwrap().occurrence += 1;
    assert!(!label.matches(&other));
    item.persisted = Some(StoredRow {
        task_id: "t".into(),
        rows_epoch: 1,
        row_seq: 2,
        update_seq: 1,
    });
    assert!(label.matches(&item));
    label.bind(&item);
    item.live = None;
    item.persisted.as_mut().unwrap().update_seq += 1;
    assert!(label.matches(&item));
    item.persisted.as_mut().unwrap().rows_epoch += 1;
    assert!(!label.matches(&item));
}

#[test]
fn stored_labels_win_and_a_new_history_or_disabled_preference_retires_the_visit() {
    let mut source = Summaries {
        host: Some(Host {
            account: "a".into(),
            client: Weak::new(),
            from_input: true,
        }),
        visit: None,
    };
    let mut snapshot = super::super::tests::detail();
    fn active(snapshot: &mut Snapshot) -> &mut TaskDetail {
        let Page::Chat(chat) = &mut snapshot.page else {
            panic!()
        };
        Arc::make_mut(chat)
    }
    active(&mut snapshot).timeline = vec![row("thinking")];
    source.update(Some(&mut snapshot));
    source.visit.as_mut().unwrap().rows[0].finish(Some("Preview".into()), true);
    source.update(Some(&mut snapshot));
    assert_eq!(
        active(&mut snapshot).timeline[0].summary.as_deref(),
        Some("Preview")
    );
    let task = active(&mut snapshot);
    task.timeline[0].persisted = Some(StoredRow {
        task_id: task.session.id.clone(),
        rows_epoch: task.rows_epoch,
        row_seq: 7,
        update_seq: 2,
    });
    task.summaries.insert(
        format!("stored:{}:{}:7", task.session.id, task.rows_epoch),
        "Saved by desktop".into(),
    );
    *task = task.clone().with_summaries();
    source.update(Some(&mut snapshot));
    assert_eq!(
        active(&mut snapshot).timeline[0].summary.as_deref(),
        Some("Saved by desktop")
    );
    let task = active(&mut snapshot);
    task.timeline = vec![row("thinking")];
    task.rows_epoch += 1;
    task.summaries.clear();
    source.update(Some(&mut snapshot));
    assert!(source.visit.as_ref().unwrap().rows[0].text.is_none());
    source.update(None);
    assert!(source.visit.is_none());
}
