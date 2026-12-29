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

#[tokio::test]
async fn sidebar_keeps_unsent_files_with_the_composition_only() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let mut m = Model::new(false);
    dir.open(&mut m, Script::new(vec![Response::Answer]));
    let saved = chat(&m).id;
    submit(&mut m, "first");
    settle(&mut m).await;
    let draft = || Intent::OpenPhoneChat { id: None };
    act(&mut m, draft());
    attach(&mut m);
    let prior = chat(&m);
    act(&mut m, Intent::OpenPhoneChat { id: Some(saved) });
    assert!(m.state(false).phone.unwrap().documents.is_empty());
    assert!(m.state(false).workspace.compose_draft);
    act(&mut m, Intent::AllPhoneChats);
    act(&mut m, draft());
    assert_eq!(chat(&m).id, prior.id);
    assert_ne!(chat(&m).editor, prior.editor);
    assert_eq!(m.state(false).phone.unwrap().documents.len(), 1);
    act(&mut m, Intent::NewPhoneChat);
    assert!(m.state(false).phone.unwrap().documents.is_empty());
    assert!(!m.state(false).workspace.compose_draft);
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

#[tokio::test]
async fn a_late_file_save_gets_advance_notice_and_a_fresh_budget_on_the_next_reply() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let mut steps = (1..=64)
        .map(|n| match n {
            1 => run("total = 42"),
            17 => run("maple.save('after-sixteen.txt', str(total))"),
            56 => run("raise ValueError('recoverable')"),
            64 => run("maple.save('final.txt', str(total))"),
            _ => run("pass"),
        })
        .collect::<Vec<_>>();
    steps.extend([
        run("maple.save('over.txt', str(total))"),
        Response::Answer,
        run("maple.save('next.txt', str(total))"),
        Response::Answer,
    ]);
    let script = Script::new(steps);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    submit(&mut m, "make files");
    settle(&mut m).await;
    let files = m.state(false).phone.unwrap().documents;
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].name, "after-sixteen.txt");
    assert_eq!(files[1].name, "final.txt");
    {
        let ledger = script.ledger.lock().unwrap();
        assert_eq!(ledger.posts.len(), 66);
        let result = |cell: usize| {
            ledger.posts[cell]["messages"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .to_string()
        };
        assert!(result(56).contains("ValueError"));
        assert!(result(56).contains("8 Python cells left"));
        assert!(result(63).contains("One Python cell left"));
        assert!(result(64).contains(&files[1].link()));
        assert!(result(64).contains("No Python cells left"));
        assert!(result(65).contains("did not run"));
    }
    submit(&mut m, "next");
    settle(&mut m).await;
    let files = m.state(false).phone.unwrap().documents;
    assert_eq!(files.len(), 3);
    assert_eq!(files[2].name, "next.txt");
    assert_eq!(files[2].turn, 2);
}

#[tokio::test]
async fn the_exact_interpreter_follows_its_chat_across_suspension_and_navigation() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("import io; buf = io.BytesIO(b'abc'); state = iter([11, 22]); print(next(state))"),
        Response::Answer,
        run("assert 'buf' not in globals(); state = iter([33])"),
        Response::Answer,
        run("maple.save('result.txt', buf.getvalue() + str(next(state)).encode())"),
        Response::Answer,
        run("print(next(state))"),
        Response::Answer,
        run("print('buf' in globals(), 'state' in globals())"),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    let one = chat(&m).id;
    submit(&mut m, "prepare");
    settle(&mut m).await;
    m.phone.drain().await;
    m.suspend();
    assert!(m.phone.mounted.is_none());
    dir.open(&mut m, script.clone());
    assert_eq!(chat(&m).id, one);
    assert_eq!(script.ledger.lock().unwrap().posts.len(), 2);
    act(&mut m, Intent::NewPhoneChat);
    let two = chat(&m).id;
    submit(&mut m, "other");
    settle(&mut m).await;
    act(&mut m, Intent::OpenTask { id: one.clone() });
    attach(&mut m);
    submit(&mut m, "save");
    settle(&mut m).await;
    let chats = Chats::temporary(&dir.0);
    let files = chats.documents(&one).unwrap();
    assert_eq!(&files.by_handle("result.txt").unwrap().data[..], b"abc22");
    assert!(chats.documents(&two).unwrap().is_empty());
    let first = chats.instance(&one).unwrap();
    assert!(m.phone.scratchpads.has(&first));
    act(
        &mut m,
        Intent::RemovePhoneFile {
            chat: one.clone(),
            id: files.list()[0].id.clone(),
        },
    );
    assert!(!m.phone.scratchpads.has(&first));
    act(&mut m, Intent::OpenTask { id: two.clone() });
    submit(&mut m, "other next");
    settle(&mut m).await;
    act(&mut m, Intent::OpenTask { id: one.clone() });
    submit(&mut m, "check removed state");
    settle(&mut m).await;
    let result = |n: usize| {
        script.ledger.lock().unwrap().posts[n]["messages"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .to_string()
    };
    assert!(result(3).contains("Cell completed"));
    assert!(result(7).contains("33"));
    assert!(result(9).contains("False False"));
    act(&mut m, Intent::Projects);
    act(
        &mut m,
        Intent::DeletePhoneChat {
            id: one,
            confirmed: true,
        },
    );
    assert!(!m.phone.scratchpads.has(&first));
    let second = chats.instance(&two).unwrap();
    assert!(m.phone.scratchpads.has(&second));
    m.clear_session(Stage::SignedOut, None);
    assert!(!m.phone.scratchpads.has(&second));
}

#[tokio::test]
async fn a_chat_cache_is_bounded_and_never_bound_to_a_reused_id() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(
        (0..4)
            .flat_map(|_| [run("n=1"), Response::Answer])
            .collect(),
    );
    let mut m = Model::new(false);
    dir.open(&mut m, script);
    let chats = Chats::temporary(&dir.0);
    let mut keys = Vec::new();
    for _ in 0..4 {
        act(&mut m, Intent::NewPhoneChat);
        submit(&mut m, "session");
        settle(&mut m).await;
        keys.push(chats.instance(&chat(&m).id).unwrap());
    }
    assert!(!m.phone.scratchpads.has(&keys[0]));
    assert!(m.phone.scratchpads.has(&keys[3]));
    chats.delete(&keys[3].id).unwrap();
    chats.create(&keys[3].id, "new", "general").unwrap();
    assert!(
        !m.phone
            .scratchpads
            .has(&chats.instance(&keys[3].id).unwrap())
    );
    m.phone.trim_idle();
    assert!(keys.iter().all(|key| !m.phone.scratchpads.has(key)));
}

#[tokio::test]
async fn reopen_with_only_encrypted_state_and_finish_an_unsaved_workbook() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    // This test includes cold imports of both spreadsheet libraries on a
    // fresh guest. Allow startup plus the existing 18 second cell budget.
    let timeout = Duration::from_secs(30);
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run(r#"import io, xlsxwriter
rows = [["Invoice", "Amount"]] + [[n, n * 2] for n in range(1, 51)]
pending = io.BytesIO()
with xlsxwriter.Workbook(pending, {"in_memory": True}) as book:
    sheet = book.add_worksheet()
    for i, row in enumerate(rows):
        sheet.write_row(i, 0, row)
marker = "private" + str(123456 * 7)
print("ready")"#),
        Response::Answer,
        run(
            r#"assert isinstance(book, xlsxwriter.Workbook) and book.fileclosed
assert marker == 'private' + str(123456 * 7)
assert sum(r[1] for r in rows[1:]) == 2550
maple.save('v2.xlsx', pending)
del pending"#,
        ),
        Response::Answer,
        run(
            "assert 'pending' not in globals(); print(sum(row[1] for row in maple.table('v2.xlsx')[1:]))",
        ),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    let id = chat(&m).id;
    submit(&mut m, "prepare");
    settle_within(&mut m, timeout).await;
    assert!(m.state(false).phone.unwrap().documents.is_empty());
    drop(m);

    // No Model, interpreter, previous prompt or UI restoration token is carried
    // across this boundary. Only the encrypted store and the test account key.
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    act(&mut m, Intent::OpenTask { id: id.clone() });
    assert_eq!(script.ledger.lock().unwrap().posts.len(), 2);
    submit(&mut m, "save it");
    settle_within(&mut m, timeout).await;
    let chats = Chats::temporary(&dir.0);
    let docs = chats.documents(&id).unwrap();
    let draft = docs.by_handle("v2.xlsx").unwrap();
    assert!(draft.data.starts_with(b"PK"));
    assert_eq!(draft.info.turn, 2);

    m.phone.trim_idle();
    submit(&mut m, "check it");
    settle_within(&mut m, timeout).await;
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.posts.len(), 6);
    let last = ledger.posts[5]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap();
    assert!(last.to_string().contains("2550"));
    assert!(
        !ledger
            .posts
            .iter()
            .any(|post| post.to_string().contains("private864192"))
    );
}

#[tokio::test]
async fn an_unreadable_checkpoint_does_not_block_a_chat_or_replay_its_cells() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("x = 3; maple.save('old.txt', b'ok')"),
        Response::Answer,
        run(
            "assert 'x' not in globals(); marker = 42; maple.save('new.txt', maple.read('old.txt'))",
        ),
        Response::Answer,
        run("assert 'x' not in globals(); maple.save('recovered.txt', str(marker))"),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    let id = chat(&m).id;
    submit(&mut m, "first");
    settle(&mut m).await;
    m.phone.trim_idle();
    let chats = Chats::temporary(&dir.0);
    let key = chats.instance(&id).unwrap();
    chats
        .save_python(
            &key,
            zeroize::Zeroizing::new(b"maple.save('never.txt', 'unexpected')".to_vec()),
        )
        .unwrap();
    submit(&mut m, "next");
    settle(&mut m).await;
    assert_eq!(script.ledger.lock().unwrap().posts.len(), 4);
    let docs = chats.documents(&id).unwrap();
    assert_eq!(docs.list().len(), 2);
    assert_eq!(&docs.by_handle("new.txt").unwrap().data[..], b"ok");
    assert!(chats.has_python(&key));
    m.phone.trim_idle();
    submit(&mut m, "check the replacement");
    settle(&mut m).await;
    let docs = chats.documents(&id).unwrap();
    assert_eq!(&docs.by_handle("recovered.txt").unwrap().data[..], b"42");
}

#[tokio::test]
async fn a_failed_cell_does_not_replace_the_last_good_object_graph() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("items = [[42]]; chosen = items[0]; pending = iter([7, 9])"),
        run("chosen.append(next(pending)); maple.save('partial.txt', 'wrong'); raise ValueError()"),
        Response::Answer,
        run(
            "assert chosen is items[0]; chosen.append(next(pending)); maple.save('result.txt', str(items))",
        ),
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    let id = chat(&m).id;
    submit(&mut m, "work");
    settle(&mut m).await;
    m.phone.trim_idle();
    m.suspend();
    dir.open(&mut m, script.clone());
    submit(&mut m, "finish");
    settle(&mut m).await;
    let docs = Chats::temporary(&dir.0).documents(&id).unwrap();
    assert_eq!(docs.list().len(), 1);
    assert_eq!(
        &docs.by_handle("result.txt").unwrap().data[..],
        b"[[42, 7]]"
    );
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.posts.len(), 5);
    assert!(ledger.posts[2].to_string().contains("ValueError"));
}

#[tokio::test]
async fn interrupting_a_later_cell_recovers_only_the_last_completed_step() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        run("import io; progress = io.BytesIO(b'complete')"),
        run(
            "progress.write(b'changed'); maple.save('partial.txt', progress); maple.web_search('weather')",
        ),
        run("maple.save('saved.txt', progress)"),
        Response::Answer,
    ]);
    *script.stall_tool.lock().unwrap() = Some(dir.0.join("started"));
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    let id = chat(&m).id;
    submit(&mut m, "start");
    wait_for_search(&dir).await;
    m.phone.drain().await;
    m.suspend();
    dir.open(&mut m, script.clone());
    assert_eq!(chat(&m).id, id);
    assert_eq!(
        m.state(false).phone.unwrap().notice,
        Some(PhoneNotice::Interrupted)
    );
    assert_eq!(script.ledger.lock().unwrap().posts.len(), 2);
    act(&mut m, Intent::ContinuePhone);
    settle(&mut m).await;
    let files = Chats::temporary(&dir.0).documents(&id).unwrap();
    assert_eq!(files.list().len(), 1);
    assert_eq!(&files.by_handle("saved.txt").unwrap().data[..], b"complete");
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.posts.len(), 4);
    assert_eq!(ledger.searches.len(), 1);
}

fn photo(m: &mut Model) {
    let current = chat(m);
    act(
        m,
        Intent::PickPhoneFiles {
            chat: current.id,
            editor: current.editor,
            files: vec![PhoneSource {
                name: "private-camera.jpg".into(),
                data: b"\xff\xd8\xffsynthetic pixels\xff\xd9".to_vec(),
                pages: vec![],
            }],
        },
    );
}

#[tokio::test]
async fn photo_routing_follows_the_selected_model_once_and_does_not_replay_pixels() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    for direct in [true, false] {
        let dir = Sandbox::new();
        let mut responses = vec![];
        if !direct {
            responses.push(Response::Answer);
        }
        responses.extend([run("print(1)"), Response::Answer, Response::Answer]);
        let script = Script::new(responses);
        let mut m = Model::new(false);
        dir.open(&mut m, script.clone());
        if direct {
            act(&mut m, Intent::ChooseModel { project: None });
            act(
                &mut m,
                Intent::PickModel {
                    model: "favorite".into(),
                },
            );
        }
        photo(&mut m);
        let id = chat(&m).id;
        submit(&mut m, "Look at this photo.");
        settle(&mut m).await;
        assert!(m.state(false).phone.unwrap().notice.is_none());
        drop(m);
        let mut rest = Model::new(false);
        dir.open(&mut rest, script.clone());
        act(&mut rest, Intent::OpenTask { id });
        assert_eq!(rest.state(false).phone.unwrap().documents.len(), 1);
        submit(&mut rest, "A separate question.");
        settle(&mut rest).await;
        let ledger = script.ledger.lock().unwrap();
        let posts = &ledger.posts;
        let image = "data:image/jpeg;base64,";
        assert_eq!(posts.len(), if direct { 3 } else { 4 });
        assert!(
            posts
                .iter()
                .all(|p| !p.to_string().contains("private-camera"))
        );
        assert!(posts[0].to_string().contains(image));
        assert!(!posts.last().unwrap().to_string().contains(image));
        assert!(
            !posts
                .last()
                .unwrap()
                .to_string()
                .contains("Maple vision description")
        );
        if direct {
            assert_eq!(posts[0]["model"], "favorite");
            assert!(posts[1].to_string().contains(image));
            assert!(posts.iter().all(|p| p["model"] != "auto:vision"));
        } else {
            assert_eq!(posts[0]["model"], "auto:vision");
            assert!(posts[0]["tools"].is_null());
            assert_eq!(posts[0]["include_reasoning"], false);
            for request in &posts[1..=2] {
                assert_eq!(request["model"], "general");
                assert!(!request.to_string().contains(image));
                assert!(request.to_string().contains("Maple vision description"));
            }
        }
    }
}

#[tokio::test]
async fn a_failed_vision_request_does_not_leak_a_provider_error_and_removal_revokes_the_alias() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let script = Script::new(vec![
        Response::Status(401),
        Response::Answer,
        run("print(maple.describe_image(maple.files()[0], 'What colour?'))"),
        Response::Answer,
        Response::Answer,
    ]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    photo(&mut m);
    let id = chat(&m).id;
    submit(&mut m, "check");
    settle(&mut m).await;
    submit(&mut m, "recheck");
    settle(&mut m).await;
    let file = m.state(false).phone.unwrap().documents[0].clone();
    assert!(file.handle.ends_with(".jpg"));
    script.push(run(&format!("maple.describe_image({:?})", file.handle)));
    script.push(Response::Answer);
    act(
        &mut m,
        Intent::RemovePhoneFile {
            chat: id,
            id: file.id,
        },
    );
    submit(&mut m, "try again");
    settle(&mut m).await;
    let ledger = script.ledger.lock().unwrap();
    let posts = &ledger.posts;
    assert_eq!(posts.len(), 7);
    assert_eq!(posts[0]["model"], "auto:vision");
    assert!(posts[1].to_string().contains("Image unavailable"));
    assert_eq!(posts[3]["model"], "auto:vision");
    assert!(posts[3].to_string().contains("What colour"));
    assert!(posts[6].to_string().contains("Select a photo"));
    assert!(
        posts
            .iter()
            .all(|p| !p.to_string().contains("SYNTHETIC-DO-NOT-EXPOSE"))
    );
}

#[tokio::test]
async fn stop_during_a_vision_call_does_not_dispatch_the_main_model() {
    if !maple_work_python::Runtime::BUNDLED {
        return;
    }
    let dir = Sandbox::new();
    let marker = dir.0.join("started");
    let script = Script::new(vec![Response::Hold(marker.clone())]);
    let mut m = Model::new(false);
    dir.open(&mut m, script.clone());
    photo(&mut m);
    submit(&mut m, "check");
    wait_for_search(&dir).await;
    let run = chat(&m).run.unwrap();
    act(&mut m, Intent::Stop { run });
    settle(&mut m).await;
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.posts.len(), 1);
    assert_eq!(ledger.posts[0]["model"], "auto:vision");
}
