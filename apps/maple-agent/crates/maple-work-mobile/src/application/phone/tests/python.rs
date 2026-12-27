//! Exercise exactly the same Code Mode host the native builds supply.
use super::*;
use crate::documents::PhoneSource;

fn run(code: &str) -> Response {
    Response::Tool("python", json!({"code":code}))
}

fn attach(m: &mut Model) {
    let chat = chat(m);
    act(
        m,
        Intent::PickPhoneFiles {
            chat: chat.id,
            editor: chat.editor,
            files: vec![PhoneSource {
                name: "confidential-jan.txt".into(),
                data: b"private marker".to_vec(),
                pages: vec![],
            }],
        },
    );
}

#[tokio::test]
async fn python_alone_is_exposed_and_cell_results_and_errors_return_automatically() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run(
            "s = maple.text(maple.files()[0]); maple.save('first.txt',s);print(len(maple.text('first.txt')))",
        ),
        Response::Answer,
        run("maple.save('discarded.txt', s);raise ValueError(s)"),
        Response::Answer,
        run("print(s.upper())"),
        Response::Answer,
    ]);
    let mut m = Model::new(true);
    dir.open(&mut m, script.clone());
    attach(&mut m);
    let chat_id = chat(&m).id;
    assert!(m.state(false).phone.unwrap().documents[0].pending);
    submit(&mut m, "check the length");
    settle(&mut m).await;
    let files = m.state(false).phone.unwrap().documents;
    assert_eq!(files.len(), 2);
    assert!(files[1].generated);
    assert!(files.iter().all(|f| f.turn == 1 && !f.pending));
    assert!(
        script.ledger.lock().unwrap().posts[1]
            .to_string()
            .contains(&files[1].link())
    );
    submit(&mut m, "show preview");
    settle(&mut m).await;
    submit(&mut m, "continue");
    settle(&mut m).await;
    let posts = script.ledger.lock().unwrap().posts.clone();
    assert_eq!(posts.len(), 6);
    for req in &posts {
        let tools = req["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["function"]["name"], "python");
        assert!(!req.to_string().contains("confidential-jan"));
    }
    // The source only reaches the model when the cell outputs it. A failed
    // cell drops its new drafts but can be followed by another cell.
    assert!(!posts[1].to_string().contains("private marker"));
    assert!(posts[3].to_string().contains("ValueError: private marker"));
    assert!(posts[5].to_string().contains("PRIVATE MARKER"));
    act(&mut m, Intent::Projects);
    act(
        &mut m,
        Intent::OpenTask {
            id: chat_id.clone(),
        },
    );
    let saved = m.state(false).phone.unwrap().documents;
    assert_eq!(saved.len(), 2);
    assert_eq!(saved[1].id, files[1].id);
    assert_eq!(saved[1].turn, 1);
    assert!(
        m.command(Intent::PhoneFiles {
            chat: "stale".into()
        })
        .is_err()
    );
    act(
        &mut m,
        Intent::PhoneFiles {
            chat: chat_id.clone(),
        },
    );
    assert!(matches!(
        m.state(false).panel,
        Some(crate::application::Panel::PhoneFiles)
    ));
    act(
        &mut m,
        Intent::OpenPhoneFile {
            chat: chat_id.clone(),
            id: files[1].id.clone(),
        },
    );
    let Some(crate::application::Panel::Preview { stream }) = m.state(false).panel else {
        panic!("no preview")
    };
    let part = stream.next_part().await.unwrap();
    assert!(part.done);
    assert_eq!(part.bytes, b"private marker");
    act(&mut m, Intent::DismissPanel);
    act(
        &mut m,
        Intent::RemovePhoneFile {
            chat: chat_id.clone(),
            id: files[0].id.clone(),
        },
    );
    assert_eq!(m.state(false).phone.unwrap().documents.len(), 1);
    attach(&mut m);
    let readded = m.state(false).phone.unwrap().documents;
    assert!(readded[1].pending && !readded[0].pending);
    assert_eq!(readded[1].turn, 4);
    assert_ne!(files[0].link(), readded[1].link());
    assert!(
        m.command(Intent::OpenPhoneFile {
            chat: chat_id,
            id: files[0].id.clone()
        })
        .is_err()
    );
}

#[tokio::test]
async fn a_file_chat_uses_only_the_exa_tools_and_can_open_a_mixed_batch() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("s = maple.text(maple.files()[0]); print(len(s))"),
        run("print([t['name'] for t in maple.tools()])"),
        run("print(maple.web_search('weather', num_results=3, objective='forecast'))"),
        run(
            "print(maple.open_urls(['https://example.com/test','https://example.com/error'], 'read', freshness_hours=0))",
        ),
        Response::Answer,
        // Reusing older helper signatures must not bring back V1.
        run("print(maple.web_search('weather', limit=4))"),
        run("print(maple.open_url('https://example.com/test', 'read'))"),
        Response::Answer,
    ]);
    script.deny.store(true, Ordering::Release);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    attach(&mut m);
    submit(&mut m, "check and search");
    settle(&mut m).await;
    submit(&mut m, "again");
    settle(&mut m).await;
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.classifications, 0);
    assert_eq!(ledger.searches, [2, 2]);
    assert!(!ledger.wrong_route);
    let [first, second] = ledger.v2_searches.as_slice() else {
        panic!("two searches")
    };
    assert_eq!(first.search_type, Some(maple_sdk::WebSearchV2Type::Lite));
    assert_eq!(first.num_results, Some(3));
    assert_eq!(first.objective.as_deref(), Some("forecast"));
    assert_eq!(second.num_results, Some(4));
    assert_eq!(first.query, "weather");
    let [batch, single] = ledger.v2_contents.as_slice() else {
        panic!("two page calls")
    };
    assert_eq!(
        batch.urls,
        ["https://example.com/test", "https://example.com/error"]
    );
    assert_eq!(batch.freshness_hours, Some(0));
    assert_eq!(single.urls, ["https://example.com/test"]);
    let last = ledger.posts.last().unwrap()["messages"].to_string();
    assert!(last.contains("['web_search', 'open_urls']"));
    assert!(last.contains("SHARED-WEB-EVIDENCE") && last.contains("SHARED-PAGE-EVIDENCE"));
    assert!(last.contains("Page unavailable"));
    assert!(!last.contains("PRIVATE-ERROR-CODE") && !last.contains("SYNTHETIC-DO-NOT-EXPOSE"));
    assert!(!last.contains("private marker"));
}

#[tokio::test]
async fn automatic_execution_still_bounds_tool_calls_and_cell_output() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("s = maple.text(maple.files()[0]); print('x'*5000 + 'WITHIN-LIMIT')"),
        run("for _ in range(9):\n    _ = maple.web_search('weather')"),
        run("print('recovered')"),
        Response::Answer,
        run("print(maple.web_search('weather'))"),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    attach(&mut m);
    submit(&mut m, "many");
    settle(&mut m).await;
    {
        let ledger = script.ledger.lock().unwrap();
        assert_eq!(ledger.searches, [2; 8]);
        let last = ledger.posts.last().unwrap()["messages"].to_string();
        assert!(last.contains(&format!("{}WITHIN-LIMIT", "x".repeat(5000))));
        assert!(last.contains("Web call limit for this turn reached"));
        assert!(last.contains("recovered"));
    }
    submit(&mut m, "new budget");
    settle(&mut m).await;
    assert_eq!(script.ledger.lock().unwrap().searches, [2; 9]);
}

#[tokio::test]
async fn failed_cells_publish_no_drafts_and_stale_pickers_are_rejected() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("maple.save('unfinished.csv','A,B');raise ValueError('problem')"),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script);
    let Chat { id, editor, .. } = chat(&m);
    let pick = |editor| Intent::PickPhoneFiles {
        chat: id.clone(),
        editor,
        files: vec![PhoneSource {
            name: "one.csv".into(),
            data: b"A".to_vec(),
            pages: vec![],
        }],
    };
    assert!(m.command(pick(editor + 1)).is_err());
    act(&mut m, Intent::NewPhoneChat);
    assert!(m.command(pick(chat(&m).editor)).is_err());
    attach(&mut m);
    let current = chat(&m);
    let file = m.state(false).phone.unwrap().documents[0].clone();
    submit(&mut m, "write");
    assert!(
        m.command(Intent::RemovePhoneFile {
            chat: current.id,
            id: file.id
        })
        .is_err()
    );
    settle(&mut m).await;
    assert_eq!(m.state(false).phone.unwrap().documents.len(), 1);
}

#[test]
fn picker_restores_only_the_same_draft_with_a_fresh_editor() {
    let dir = Sandbox::new();
    let script = Script::new(vec![]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    let prior = chat(&m);
    if maple_work_python::Runtime::BUNDLED {
        attach(&mut m);
    }
    let same = m.freeze_phone_draft().unwrap();
    let stale = m.freeze_phone_draft().unwrap();
    m.suspend();
    dir.open(&mut m, script);
    m.thaw_phone_draft(same);
    let returned = chat(&m);
    assert_eq!(returned.id, prior.id);
    assert_ne!(returned.editor, prior.editor);
    assert_eq!(returned.draft_scope, prior.draft_scope);
    if maple_work_python::Runtime::BUNDLED {
        assert_eq!(m.state(false).phone.unwrap().documents.len(), 1);
    }
    act(&mut m, Intent::NewPhoneChat);
    m.thaw_phone_draft(stale);
    assert_ne!(chat(&m).draft_scope, prior.draft_scope);
    assert!(m.state(false).phone.unwrap().documents.is_empty());
}

#[tokio::test]
async fn invalid_nested_calls_and_provider_failures_are_bounded_and_recoverable() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("maple.web_search('weather', max_results=5)"),
        run("maple.open_urls(['https://127.0.0.1/'], 'read')"),
        run("maple.call('open_url', url='https://example.com/', purpose='read')"),
        run("maple.open_url('https://example.com/test', 'read')"),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    attach(&mut m);
    script.unavailable.store(true, Ordering::Release);
    submit(&mut m, "fetch");
    settle(&mut m).await;
    let ledger = script.ledger.lock().unwrap();
    assert!(ledger.searches.is_empty());
    assert!(!ledger.wrong_route);
    assert_eq!(ledger.v2_contents.len(), 1);
    assert_eq!(ledger.v2_contents[0].urls, ["https://example.com/test"]);
    let last = ledger.posts.last().unwrap().to_string();
    assert!(last.contains("ValueError: Invalid tool arguments"));
    assert!(last.contains("RuntimeError: The web tool"));
    assert!(last.contains("PermissionError: Unavailable operation"));
    assert!(!last.contains("unexpected fixture call"));
}
