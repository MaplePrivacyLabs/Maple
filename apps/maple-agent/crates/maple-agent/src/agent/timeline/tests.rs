use super::*;
use pi_agent_core::{AgentToolResult, FnTool, ToolInvocation};
use pi_ai::faux::{FauxProvider, faux_tool_call};
use pi_ai::{AssistantContent, Tool};
use pi_coding_agent::extensions::{RegisteredTool, ToolPrompt};
use pi_coding_agent::{
    AgentSession, AgentSessionEvent, AgentSessionOptions, ModelRegistry, PromptOptions, StaticKeys,
};
use std::sync::{Arc, Mutex};

fn echo_tool() -> RegisteredTool {
    let tool = FnTool::new(
        Tool::new(
            "read",
            "Read a file",
            json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        ),
        |invocation: ToolInvocation| async move {
            let path = invocation.args["path"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            Ok(AgentToolResult::text(format!("contents of {path}")))
        },
    );
    RegisteredTool {
        tool: Arc::new(tool),
        prompt: ToolPrompt::default(),
        active: true,
        extension: None,
    }
}

async fn new_session(faux: &FauxProvider) -> AgentSession {
    let registry = ModelRegistry::new(Arc::new(StaticKeys::default()));
    registry.register_api("faux", Arc::new(faux.clone()));
    registry.register_models([faux.model()]);
    let mut options = AgentSessionOptions::new(
        "/project",
        "Maple",
        SessionManager::in_memory("/project"),
        registry,
    );
    options.model = Some(faux.model());
    options.tools = vec![echo_tool()];
    options.settings.retry.base_delay_ms = 1;
    AgentSession::new(options).await.unwrap()
}

/// The rows a run streamed, merged the way a host merges them.
fn record_live(session: &AgentSession) -> Arc<Mutex<Vec<AgentTimelineItem>>> {
    let rows = Arc::new(Mutex::new(Vec::new()));
    let live = Mutex::new(LiveTimeline::default());
    let sink = Arc::clone(&rows);
    session.subscribe(move |event| {
        if let AgentSessionEvent::Agent(event) = event {
            for row in live.lock().unwrap().rows_with_user(event, user_item) {
                merge_into(&mut sink.lock().unwrap(), row);
            }
        }
    });
    rows
}

/// A row's id, type, role, text and status.
type Shown = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// What a person sees of a row, without its timing.
fn shown(items: &[AgentTimelineItem]) -> Vec<Shown> {
    items
        .iter()
        .map(|item| {
            (
                item.id.clone(),
                item.item_type.clone(),
                item.role.clone(),
                item.text.clone(),
                item.status.clone(),
            )
        })
        .collect()
}

#[test]
fn late_tool_progress_cannot_replace_a_final_result_while_another_tool_runs() {
    for (text, is_error) in [
        ("finished", false),
        ("Command aborted", true),
        ("Command timed out after 30 seconds", true),
    ] {
        let mut live = LiveTimeline::default();
        let mut reply = AssistantMessage::empty(&FauxProvider::new().model());
        reply.content = vec![
            faux_tool_call("bash", json!({"command": "first"})),
            faux_tool_call("bash", json!({"command": "second"})),
        ];
        let calls: Vec<_> = reply.tool_calls().cloned().collect();
        let mut rows = live.rows(&AgentEvent::MessageEnd {
            message: SessionMessage::Llm(Message::Assistant(reply)),
        });
        let update = |call: &ToolCall| AgentEvent::ToolExecutionUpdate {
            tool_call_id: call.id.clone(),
            tool_name: call.name.clone(),
            args: Value::Object(call.arguments.clone()),
            partial_result: AgentToolResult::text("still running"),
        };
        for call in &calls {
            for row in live.rows(&AgentEvent::ToolExecutionStart {
                tool_call_id: call.id.clone(),
                tool_name: call.name.clone(),
                args: Value::Object(call.arguments.clone()),
            }) {
                merge_into(&mut rows, row);
            }
            assert_eq!(live.rows(&update(call)).len(), 1);
        }
        for row in live.rows(&AgentEvent::ToolExecutionEnd {
            tool_call_id: calls[0].id.clone(),
            tool_name: calls[0].name.clone(),
            result: AgentToolResult::text(text),
            is_error,
        }) {
            merge_into(&mut rows, row);
        }
        // An already-running reporter can deliver a partial result after End.
        assert!(live.rows(&update(&calls[0])).is_empty());
        let active = live.rows(&update(&calls[1]));
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].status.as_deref(), Some("running"));
        assert_eq!(
            rows[0].status.as_deref(),
            Some(if is_error { "failed" } else { "completed" })
        );
        assert_eq!(rows[0].output.as_ref().unwrap()["text"], text);
    }
}

#[tokio::test]
async fn live_rows_are_the_rows_a_reload_shows() {
    let faux = FauxProvider::new();
    faux.push_message(vec![
        AssistantContent::thinking("Look at the file first."),
        AssistantContent::text("Reading it."),
        faux_tool_call("read", json!({"path": "src/main.rs"})),
    ]);
    faux.push_text("It prints hello.");
    let session = new_session(&faux).await;
    let live = record_live(&session);

    session
        .prompt("What does main do?", PromptOptions::default())
        .await
        .unwrap();

    let stored = session.with_session(session_timeline);
    let live = live.lock().unwrap().clone();
    assert_eq!(shown(&live), shown(&stored));
    // Inputs and outputs agree too.
    for (live, stored) in live.iter().zip(&stored) {
        assert_eq!(live.input, stored.input, "{}", live.id);
        assert_eq!(live.output, stored.output, "{}", live.id);
    }

    let kinds: Vec<&str> = stored.iter().map(|item| item.item_type.as_str()).collect();
    assert_eq!(kinds, ["message", "thinking", "message", "tool", "message"]);
    assert_eq!(stored[0].text.as_deref(), Some("What does main do?"));
    assert!(stored[0].id.starts_with('u'));
    let tool = &stored[3];
    assert_eq!(tool.title.as_deref(), Some("read: src/main.rs"));
    assert_eq!(tool.status.as_deref(), Some("completed"));
    assert_eq!(
        tool.output.as_ref().unwrap()["text"],
        "contents of src/main.rs"
    );
    // The row keeps the model's id for the call through its result, live
    // and stored, so a permission request about the call can name it.
    let call = tool.call_id.as_deref().expect("a tool row names its call");
    assert!(tool.id.ends_with(call), "{} for {call}", tool.id);
    assert_eq!(live[3].call_id, tool.call_id);
    assert_eq!(stored[4].text.as_deref(), Some("It prints hello."));
}

#[tokio::test]
async fn a_failed_reply_shows_its_error_and_a_retried_attempt_does_not() {
    let faux = FauxProvider::new();
    faux.push_error("503 Maple server error (status 503)");
    faux.push_text("Recovered.");
    let session = new_session(&faux).await;
    let live = record_live(&session);
    session
        .prompt("Hi", PromptOptions::default())
        .await
        .unwrap();

    let stored = session.with_session(session_timeline);
    // The retried failure is omitted from the stored timeline.
    assert_eq!(
        stored
            .iter()
            .map(|item| item.item_type.as_str())
            .collect::<Vec<_>>(),
        ["message", "message"]
    );
    // Live, it showed as an error while the retry waited.
    assert!(
        live.lock()
            .unwrap()
            .iter()
            .any(|item| item.item_type == "error")
    );

    let faux = FauxProvider::new();
    faux.push_error("Maple credits are exhausted");
    let session = new_session(&faux).await;
    session
        .prompt("Hi", PromptOptions::default())
        .await
        .unwrap();
    let stored = session.with_session(session_timeline);
    let error = stored.last().unwrap();
    assert_eq!(error.item_type, "error");
    assert_eq!(error.title.as_deref(), Some("Credits exhausted"));
    assert_eq!(error.text.as_deref(), Some("Maple credits are exhausted"));
}

#[tokio::test]
async fn a_usage_limit_reply_drops_the_status_wrapper() {
    use crate::agent::provider::USAGE_LIMIT_MESSAGE;

    let wrapped = format!("403: {{\"message\":\"{USAGE_LIMIT_MESSAGE}\"}}");
    for raw in [USAGE_LIMIT_MESSAGE, wrapped.as_str()] {
        let faux = FauxProvider::new();
        faux.push_error(raw);
        let session = new_session(&faux).await;
        session
            .prompt("Hi", PromptOptions::default())
            .await
            .unwrap();
        let stored = session.with_session(session_timeline);
        let error = stored.last().unwrap();
        assert_eq!(error.item_type, "error");
        assert_eq!(error.title.as_deref(), Some("Out of usage"));
        assert_eq!(error.text.as_deref(), Some(USAGE_LIMIT_MESSAGE));
    }
}

#[test]
fn notices_and_compactions_have_their_own_rows() {
    let mut session = SessionManager::in_memory("/project");
    session.append_message(SessionMessage::Llm(Message::User(pi_ai::UserMessage {
        content: vec![Content::text("Hi")],
        timestamp: 7,
    })));
    session.append_custom_entry(
        MAPLE_NOTICE_ENTRY,
        Some(notice_entry_data("stopped-1", STOPPED_NOTICE_TEXT)),
    );
    let first = session.entries()[0].id.clone();
    session.append_compaction("summary".into(), Some(first), 100, None, None, false);
    let items = session_timeline(&session);
    assert_eq!(items[0].id, "u7");
    assert_eq!(items[1].id, "stopped-1");
    assert_eq!(items[1].text.as_deref(), Some(STOPPED_NOTICE_TEXT));
    assert_eq!(items[1].item_type, "system");
    assert!(items[2].id.starts_with("compaction-"));
}

#[test]
fn tool_titles_name_what_the_call_is_about() {
    assert_eq!(
        descriptive_tool_title("bash", &json!({"command": "ls -la\nmore"})).as_deref(),
        Some("Terminal: ls -la")
    );
    assert_eq!(
        descriptive_tool_title("read", &json!({"path": "src/lib.rs"})).as_deref(),
        Some("read: src/lib.rs")
    );
    assert_eq!(
        descriptive_tool_title("load_skill", &json!({"name": "deploy"})).as_deref(),
        Some("Loading skill: deploy")
    );
    assert_eq!(descriptive_tool_title("todo_write", &json!({})), None);
    // An MCP tool reads as its server's.
    assert_eq!(
        format_tool_title("mcp__github__list_issues"),
        "github: list issues"
    );
    assert_eq!(
        descriptive_tool_title("mcp__github__get_file", &json!({"path": "README.md"})).as_deref(),
        Some("github: get file: README.md")
    );
}

#[test]
fn a_finished_skill_load_says_whether_it_loaded() {
    let loading = notice_item("t".into(), "x", "", 0);
    let mut previous = loading.clone();
    previous.title = Some("Loading skill: deploy".into());
    previous.label = Some(tool_label("load_skill", &json!({"name": "deploy"})));
    let mut done = loading;
    done.item_type = "tool".into();
    done.status = Some("completed".into());
    done.title = None;
    assert_eq!(
        merged_tool_title(&previous, &done).as_deref(),
        Some("Loaded skill: deploy")
    );
}

#[test]
fn english_skill_heading_does_not_create_semantics() {
    let mut previous = notice_item("legacy".into(), "Loading skill: deploy", "", 0);
    let mut incoming = previous.clone();
    incoming.item_type = "tool".into();
    incoming.status = Some("completed".into());
    incoming.title = None;
    merge_item(&mut previous, incoming);
    assert_eq!(previous.title.as_deref(), Some("Loaded skill: deploy"));
    assert!(previous.label.is_none());
}

#[test]
fn partial_tool_updates_preserve_semantic_detail() {
    for (name, args, detail) in [
        ("bash", json!({"command":"cargo test"}), "cargo test"),
        ("load_skill", json!({"name":"deploy"}), "deploy"),
    ] {
        let mut previous = notice_item("tool".into(), "", "", 0);
        previous.item_type = "tool".into();
        previous.label = Some(tool_label(name, &args));
        for status in ["running", "completed"] {
            let mut incoming = previous.clone();
            incoming.label = Some(tool_label(name, &Value::Null));
            incoming.status = Some(status.into());
            merge_item(&mut previous, incoming);
            assert_eq!(
                previous.label.as_ref().unwrap().detail.as_deref(),
                Some(detail)
            );
        }
        if name == "load_skill" {
            assert_eq!(previous.title.as_deref(), Some("Loaded skill: deploy"));
        }
    }
}

#[test]
fn errors_carry_heading_semantics_without_replacing_provider_detail() {
    use super::super::provider::{
        AUTHENTICATION_ERROR_MESSAGE, CONTEXT_OVERFLOW_MESSAGE, CREDITS_EXHAUSTED_MESSAGE,
    };
    for (message, kind) in [
        (AUTHENTICATION_ERROR_MESSAGE, "error-authentication"),
        (CREDITS_EXHAUSTED_MESSAGE, "error-credits"),
        (CONTEXT_OVERFLOW_MESSAGE, "error-context"),
        ("opaque provider diagnostic", "error-agent"),
    ] {
        let item = error_item(message.into());
        assert_eq!(item.label.unwrap().kind, kind);
        assert_eq!(item.text.as_deref(), Some(message));
    }
}

#[test]
fn provider_body_metadata_preserves_retry_diagnostics_and_clock_specificity() {
    use super::super::provider::*;
    for (message, code) in [
        (AUTHENTICATION_ERROR_MESSAGE, "authentication"),
        (CREDITS_EXHAUSTED_MESSAGE, "credits"),
        (CONTEXT_OVERFLOW_MESSAGE, "context"),
        (RATE_LIMIT_MESSAGE, "rate-limit"),
        (ENDPOINT_NOT_FOUND_MESSAGE, "endpoint"),
        (REQUEST_TIMEOUT_MESSAGE, "timeout"),
        (CONNECT_ERROR_MESSAGE, "connect"),
        (NETWORK_ERROR_MESSAGE, "network"),
        (STREAM_TIMEOUT_MESSAGE, "stream-timeout"),
        (STREAM_ERROR_MESSAGE, "stream"),
        (ATTESTATION_VERIFICATION_ERROR_MESSAGE, "attestation"),
        (DEVICE_CLOCK_ERROR_MESSAGE, "clock"),
        (SECURE_CONNECTION_ERROR_MESSAGE, "secure-connection"),
    ] {
        let raw = format!("Request failed (500): {message}");
        let row = error_item(raw.clone());
        assert_eq!(row.label.unwrap().name.as_deref(), Some(code));
        assert_eq!(row.text.as_deref(), Some(raw.as_str()));
    }
    let row = error_item("unknown provider diagnostic".into());
    assert!(row.label.unwrap().name.is_none());
    assert_eq!(row.text.as_deref(), Some("unknown provider diagnostic"));
}
