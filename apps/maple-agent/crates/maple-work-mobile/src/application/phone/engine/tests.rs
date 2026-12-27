//! Drive the production Work session and replace only the SDK boundary.
use super::*;
use maple_work_session::{
    AgentRunTerminal::{Cancelled, Completed, Failed},
    session_fixture::{Response, Script, search, visible},
};
use pi_agent_core::{ToolInvocation, ToolUpdates};
use pi_coding_agent::{
    session::{SessionEntry, SessionHeader},
    store::{MemoryStore, SessionStore},
};
use serde_json::json;
use std::{io, time::Duration};

const MODEL: &str = "fixture-1";
const QUESTION: &str = "Synthetic device turn 74";

fn host(script: &Arc<Script>) -> Host {
    Host {
        workspace:None,
        client: script.clone(),
        catalog: Arc::new(serde_json::from_value(json!({
            "object":"list","data":[
                {"id":"retired","enabled":false},
                {"id":MODEL,"context_window":96000,"reasoning":{"default_effort":"high","supported_efforts":["high","low"]}},
                {"id":"fixture-2"}
            ]
        })).unwrap()),
        lifetime: CancellationToken::new(),
        authorized: Arc::new(|| true),
        approve: Arc::new(|_| panic!("unexpected permission prompt")),
    }
}

async fn open(host: &Host) -> Chat {
    host.open(SessionManager::in_memory(PLACE), MODEL)
        .await
        .unwrap()
}

async fn send(chat: &mut Chat, text: Option<&str>) -> Result<AgentRunTerminal, Error> {
    chat.submit(text, &CancellationToken::new(), |_| {}).await
}

#[tokio::test]
async fn work_live_and_restored_rows_match_including_reviewed_web_and_thinking() {
    let script = Script::new(vec![search(7), Response::Thinking]);
    let host = host(&script);
    assert_eq!(default_model(&host.catalog, Some("retired")), MODEL);
    assert_eq!(default_model(&host.catalog, Some("fixture-2")), "fixture-2");
    assert!(matches!(
        host.open(SessionManager::in_memory(PLACE), "retired").await,
        Err(Error::Model)
    ));
    let mut chat = open(&host).await;
    assert_eq!(chat.session.model().unwrap().context_window, 96_000);
    assert_eq!(chat.session.thinking_level(), pi_ai::ThinkingLevel::High);
    assert_eq!(chat.session.active_tools(), WEB);

    let live = Arc::new(Mutex::new((
        timeline::LiveTimeline::default(),
        Vec::new(),
        0,
    )));
    let events = live.clone();
    let result = chat
        .submit(Some(QUESTION), &CancellationToken::new(), move |event| {
            if let AgentSessionEvent::Agent(event) = event {
                let mut state = events.lock().unwrap();
                for mut row in state.0.rows(event) {
                    if !sanitize(&mut row) {
                        continue;
                    }
                    if row.merge == "append" && row.item_type == "message" {
                        state.2 += 1;
                    }
                    timeline::merge_into(&mut state.1, row);
                }
            }
        })
        .await;
    assert_eq!(result, Ok(Completed));
    let rows = chat.rows();
    assert_eq!(
        rows.last().unwrap().text.as_deref(),
        Some("synthetic answer")
    );
    assert_eq!(visible(&rows), visible(&live.lock().unwrap().1));
    assert!(live.lock().unwrap().2 >= 2);
    assert!(chat.close().await.is_ok());
    let ledger = script.ledger.lock().unwrap();
    assert!(!ledger.wrong_route);
    assert_eq!(ledger.classifications, 1);
    assert_eq!(ledger.searches, [1]);
    assert_eq!(ledger.posts.len(), 2);
    assert_eq!(ledger.posts[0]["tools"].as_array().unwrap().len(), 2);
    assert!(ledger.posts[1].to_string().contains("SHARED-WEB-EVIDENCE"));
}

#[tokio::test]
async fn inactive_builtin_overrides_are_inert_even_if_reactivated() {
    let script = Script::new(vec![Response::Tool("bash", json!({})), Response::Answer]);
    let mut chat = open(&host(&script)).await;
    for name in ALL_TOOL_NAMES {
        let stub = unavailable(name);
        assert!(!stub.active);
        let error = stub
            .tool
            .execute(ToolInvocation {
                call_id: "test".into(),
                args: json!({}),
                cancel: CancellationToken::new(),
                updates: ToolUpdates::none(),
            })
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), UNAVAILABLE);
    }
    chat.session.set_active_tools(&["bash".into()]);
    assert_eq!(send(&mut chat, Some(QUESTION)).await, Ok(Completed));
    assert!(chat.close().await.is_ok());
    let ledger = script.ledger.lock().unwrap();
    assert!(
        ledger.posts[1]["messages"]
            .to_string()
            .contains(UNAVAILABLE)
    );
    assert!(ledger.searches.is_empty() && ledger.classifications == 0);
}

#[tokio::test]
async fn auto_asks_once_and_only_explicit_approval_allows_the_request() {
    for answer in [Some(true), Some(false), None] {
        let script = Script::new(vec![search(7), Response::Answer]);
        script.deny.store(true, Ordering::Release);
        let mut host = host(&script);
        let asked = Arc::new(AtomicBool::new(false));
        let seen = asked.clone();
        host.approve = Arc::new(move |card| {
            assert!(!seen.swap(true, Ordering::AcqRel));
            assert_eq!(card.tool, "web_search");
            assert_eq!(card.action, "qqqqqqq");
            assert_eq!(card.reason, "destructive");
            assert!(matches!(card.mode, Some(Access::Auto)));
            let (tx, rx) = oneshot::channel();
            if let Some(value) = answer {
                tx.send(value).unwrap();
            }
            rx
        });
        let mut chat = open(&host).await;
        assert_eq!(send(&mut chat, Some(QUESTION)).await, Ok(Completed));
        assert!(asked.load(Ordering::Acquire));
        let row = chat
            .rows()
            .into_iter()
            .find(|r| r.item_type == "tool")
            .unwrap();
        let allowed = answer == Some(true);
        assert_eq!(
            row.status.as_deref(),
            Some(if allowed { "completed" } else { "failed" })
        );
        assert_eq!(row.output.is_some(), allowed);
        assert!(chat.close().await.is_ok());
        assert_eq!(
            script.ledger.lock().unwrap().searches.len(),
            usize::from(allowed)
        );
    }
}

#[test]
fn approvals_display_the_actual_public_target_and_never_a_model_supplied_alias() {
    let mut call = ToolCall {
        tool_call_id: "call".into(),
        tool_name: "open_url".into(),
        input: json!({"url":"https://example.com:443/doc?id=42#part","purpose":"read another site"}),
    };
    let card = approval(&call, AgentPermissionReason::Unavailable).unwrap();
    assert_eq!(card.action, "https://example.com/doc?id=42");
    assert_eq!(card.reason, "unavailable");
    call.input["url"] = "https://localhost/".into();
    assert!(approval(&call, AgentPermissionReason::Unavailable).is_none());
}

#[tokio::test]
async fn stop_or_logout_cancels_an_unanswered_card_without_waiting_for_the_ui() {
    for logout in [false, true] {
        let script = Script::new(vec![search(3)]);
        script.deny.store(true, Ordering::Release);
        let mut host = host(&script);
        let stop = CancellationToken::new();
        let token = if logout {
            host.lifetime.clone()
        } else {
            stop.clone()
        };
        let pending = Arc::new(Mutex::new(None));
        let card = pending.clone();
        host.approve = Arc::new(move |_| {
            let (tx, rx) = oneshot::channel();
            *card.lock().unwrap() = Some(tx);
            token.cancel();
            rx
        });
        let mut chat = open(&host).await;
        let turn = chat.submit(Some(QUESTION), &stop, |_| {});
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), turn)
                .await
                .unwrap(),
            Ok(Cancelled)
        );
        assert!(pending.lock().unwrap().take().unwrap().send(true).is_err());
        assert!(chat.close().await.is_ok());
        let ledger = script.ledger.lock().unwrap();
        assert_eq!(ledger.posts.len(), 1);
        assert!(ledger.searches.is_empty());
    }
}

#[tokio::test]
async fn a_stale_approval_cannot_survive_credential_loss() {
    let script = Script::new(vec![search(5)]);
    script.deny.store(true, Ordering::Release);
    let mut host = host(&script);
    let valid = Arc::new(AtomicBool::new(true));
    let read = valid.clone();
    host.authorized = Arc::new(move || read.load(Ordering::Acquire));
    host.approve = Arc::new(move |_| {
        let (tx, rx) = oneshot::channel();
        valid.store(false, Ordering::Release);
        tx.send(true).unwrap();
        rx
    });
    let mut chat = open(&host).await;
    assert_eq!(
        send(&mut chat, Some(QUESTION)).await,
        Err(Error::Unavailable)
    );
    assert_eq!(send(&mut chat, None).await, Err(Error::Unavailable));
    assert!(chat.close().await.is_ok());
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.posts.len(), 1);
    assert!(ledger.searches.is_empty());
}

#[tokio::test]
async fn explicit_continue_neither_replays_input_nor_exposes_the_provider_error() {
    let script = Script::new(vec![Response::Status(401), Response::Answer]);
    let host = host(&script);
    let mut chat = open(&host).await;
    assert_eq!(send(&mut chat, None).await, Err(Error::Session));
    assert_eq!(send(&mut chat, Some(QUESTION)).await, Ok(Failed));
    assert_eq!(chat.rows().len(), 1);
    let saved = chat.session.with_session(|store| {
        SessionManager::open(
            store.header().clone(),
            store.entries().to_vec(),
            Box::new(MemoryStore),
        )
    });
    assert!(chat.close().await.is_ok());
    let mut chat = host.open(saved, MODEL).await.unwrap();
    assert_eq!(script.ledger.lock().unwrap().posts.len(), 1);
    assert_eq!(chat.rows().len(), 1);
    assert_eq!(send(&mut chat, None).await, Ok(Completed));
    let rows = chat.rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].text.as_deref(), Some(QUESTION));
    assert_eq!(rows[1].text.as_deref(), Some("synthetic answer"));
    assert!(chat.close().await.is_ok());
    let ledger = script.ledger.lock().unwrap();
    let request = ledger.posts[1].to_string();
    assert_eq!(request.matches(QUESTION).count(), 1);
    assert!(!request.contains("SYNTHETIC-DO-NOT-EXPOSE"));
}

#[tokio::test]
async fn reopening_mid_tool_never_replays_web_or_hangs_the_transcript() {
    let script = Script::new(vec![search(4), Response::Answer]);
    let mut chat = open(&host(&script)).await;
    assert_eq!(send(&mut chat, Some(QUESTION)).await, Ok(Completed));
    let (header, entries) = chat
        .session
        .with_session(|manager| (manager.header().clone(), manager.entries().to_vec()));
    assert!(chat.close().await.is_ok());
    let at_result = entries
        .iter()
        .position(|e| {
            matches!(
                e.kind,
                EntryKind::Message {
                    message: SessionMessage::Llm(Message::ToolResult(_))
                }
            )
        })
        .unwrap();

    // Recreate the durable prefix if iOS killed the app immediately before
    // or after saving the result. Only an explicit Continue may call the model.
    for saved in [false, true] {
        let end = at_result + usize::from(saved);
        let manager = SessionManager::open(
            header.clone(),
            entries[..end].to_vec(),
            Box::new(MemoryStore),
        );
        let script = Script::new(vec![Response::Answer]);
        let mut chat = host(&script).open(manager, "fixture-2").await.unwrap();
        assert!(script.ledger.lock().unwrap().posts.is_empty());
        let status = if saved { "completed" } else { "failed" };
        assert_eq!(chat.rows().last().unwrap().status.as_deref(), Some(status));
        assert_eq!(send(&mut chat, None).await, Ok(Completed));
        assert!(chat.close().await.is_ok());
        let ledger = script.ledger.lock().unwrap();
        assert_eq!(ledger.posts.len(), 1);
        assert!(ledger.searches.is_empty() && ledger.classifications == 0);
        assert_eq!(ledger.posts[0]["model"], "fixture-2");
        let body = ledger.posts[0].to_string();
        assert_eq!(body.matches(QUESTION).count(), 1);
        assert_eq!(body.contains("SHARED-WEB-EVIDENCE"), saved);
        assert_eq!(body.contains("No result provided"), !saved);
    }
}

struct Locked {
    blocked: Arc<AtomicBool>,
    fails_on: fn(&SessionMessage) -> bool,
}
impl SessionStore for Locked {
    fn write_all(&mut self, _: &SessionHeader, entries: &[SessionEntry]) -> io::Result<()> {
        entries.iter().try_for_each(|entry| self.append(entry))
    }
    fn append(&mut self, entry: &SessionEntry) -> io::Result<()> {
        if self.blocked.load(Ordering::Acquire)
            && matches!(&entry.kind, EntryKind::Message{message} if (self.fails_on)(message))
        {
            Err(io::Error::other("synthetic write failure"))
        } else {
            Ok(())
        }
    }
}

#[tokio::test]
async fn failed_save_blocks_inference_until_both_save_and_explicit_continue() {
    let locked = Arc::new(AtomicBool::new(true));
    let store = SessionManager::create(
        PLACE,
        Box::new(Locked {
            blocked: locked.clone(),
            fails_on: |_| true,
        }),
    );
    let script = Script::new(vec![Response::Answer]);
    let mut chat = host(&script).open(store, MODEL).await.unwrap();
    assert_eq!(send(&mut chat, Some(QUESTION)).await, Err(Error::Unsaved));
    assert_eq!(send(&mut chat, Some("more")).await, Err(Error::Unsaved));
    let mut chat = chat.close().await.expect_err("unsaved chat retained");
    locked.store(false, Ordering::Release);
    chat.save().await.unwrap();
    assert!(script.ledger.lock().unwrap().posts.is_empty());
    assert_eq!(send(&mut chat, None).await, Ok(Completed));
    assert!(chat.close().await.is_ok());
    let ledger = script.ledger.lock().unwrap();
    assert_eq!(ledger.posts.len(), 1);
    assert_eq!(ledger.posts[0].to_string().matches(QUESTION).count(), 1);
}

#[tokio::test]
async fn failed_proposal_or_tool_result_write_stops_the_next_dispatch() {
    for proposal in [true, false] {
        let store = SessionManager::create(
            PLACE,
            Box::new(Locked {
                blocked: Arc::new(AtomicBool::new(true)),
                fails_on: if proposal {
                    |m| matches!(m, SessionMessage::Llm(Message::Assistant(_)))
                } else {
                    |m| matches!(m, SessionMessage::Llm(Message::ToolResult(_)))
                },
            }),
        );
        let script = Script::new(vec![search(8), Response::Answer]);
        let mut chat = host(&script).open(store, MODEL).await.unwrap();
        assert_eq!(send(&mut chat, Some(QUESTION)).await, Err(Error::Unsaved));
        let ledger = script.ledger.lock().unwrap();
        assert_eq!(ledger.posts.len(), 1);
        assert_eq!(ledger.searches.len(), usize::from(!proposal));
        assert_eq!(ledger.classifications, usize::from(!proposal));
    }
}
