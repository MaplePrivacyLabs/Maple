//! Exercise exactly the same Code Mode host the native builds supply.
use super::*;
use crate::{application::ReviewKind, documents::PhoneSource};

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

async fn decide(m: &mut Model, reason: &str, action: &str, allow: bool) {
    while chat(m).review.is_none() {
        assert!(chat(m).run.is_some(), "expected an approval");
        update(m).await;
    }
    let review = chat(m).review.unwrap();
    let ReviewKind::Permission { prompt } = review.kind else {
        panic!("expected permission")
    };
    assert_eq!(prompt.reason, reason);
    assert_eq!(prompt.action, action);
    act(
        m,
        Intent::Decide {
            request: review.id,
            allow,
        },
    );
}

#[tokio::test]
async fn code_is_the_only_declaration_and_unshared_results_never_enter_the_ledger() {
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
        run("print('clean' if 's' not in globals() else 'uncleared')"),
        Response::Answer,
    ]);
    let mut m = Model::new(true);
    dir.open(&mut m, script.clone());
    attach(&mut m);
    let chat_id = chat(&m).id;
    assert!(m.state(false).phone.unwrap().documents[0].pending);
    submit(&mut m, "check the length");
    decide(&mut m, "shareResult", "14\n", true).await;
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
    decide(&mut m, "shareResult", "ValueError: private marker", false).await;
    settle(&mut m).await;
    submit(&mut m, "continue");
    settle(&mut m).await;
    let posts = script.ledger.lock().unwrap().posts.clone();
    assert_eq!(posts.len(), 6);
    for req in &posts {
        let tools = req["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["function"]["name"], "python");
        let serialized = req.to_string();
        assert!(!serialized.contains("private marker") && !serialized.contains("confidential-jan"));
    }
    assert!(posts.last().unwrap().to_string().contains("clean"));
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
async fn a_web_call_in_a_file_chat_cannot_send_the_query_even_to_auto_without_permission() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("maple.call('web_search', query=maple.text(maple.files()[0]))"),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    attach(&mut m);
    submit(&mut m, "search");
    decide(&mut m, "sendsOut", "private marker", false).await;
    decide(
        &mut m,
        "shareResult",
        "PermissionError: Web request not approved. Do not retry.",
        false,
    )
    .await;
    settle(&mut m).await;
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.classifications, 0);
    assert!(ledger.searches.is_empty());
    assert!(
        !serde_json::to_string(&ledger.posts)
            .unwrap()
            .contains("private marker")
    );
}

#[tokio::test]
async fn a_grant_covers_only_python_text_in_this_turn_not_web_or_the_next_message() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("x = maple.text(maple.files()[0]);print(len(x))"),
        run("print('confirmed')"),
        run("s = maple.web_search('q'*7)"),
        Response::Answer,
        run("print(len(x))"),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    attach(&mut m);
    submit(&mut m, "read");
    while chat(&m).review.is_none() {
        update(&mut m).await;
    }
    let request = chat(&m).review.unwrap().id;
    act(
        &mut m,
        Intent::AllowPhoneResults {
            request: request.clone(),
        },
    );
    assert!(m.command(Intent::AllowPhoneResults { request }).is_err());
    while chat(&m).review.is_none() {
        update(&mut m).await;
    }
    let request = chat(&m).review.unwrap().id;
    assert!(m.command(Intent::AllowPhoneResults { request }).is_err());
    assert!(script.ledger.lock().unwrap().searches.is_empty());
    decide(&mut m, "sendsOut", "qqqqqqq", true).await;
    settle(&mut m).await;
    assert_eq!(script.ledger.lock().unwrap().searches, [1]);
    submit(&mut m, "again");
    decide(&mut m, "shareResult", "14\n", false).await;
    settle(&mut m).await;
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
async fn nested_web_validation_and_provider_errors_are_distinct_from_denial() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("maple.web_search('weather', max_results=5)"),
        run("maple.open_url('https://example.com/test', 'read')"),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    attach(&mut m);
    submit(&mut m, "fetch");
    decide(&mut m, "sendsOut", "https://example.com/test", true).await;
    settle(&mut m).await;
    let ledger = script.ledger.lock().unwrap();
    assert!(ledger.searches.is_empty());
    assert!(ledger.wrong_route); // The fixture's extract endpoint returns an error.
    let last = ledger.posts.last().unwrap().to_string();
    assert!(last.contains("ValueError: Invalid tool arguments"));
    assert!(last.contains("RuntimeError: The web tool"));
    assert!(!last.contains("PermissionError") && !last.contains("SYNTHETIC-DO-NOT-EXPOSE"));
}
