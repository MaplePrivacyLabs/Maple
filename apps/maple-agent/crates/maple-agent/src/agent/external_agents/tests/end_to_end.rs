//! External agents in the running runtime, with a scripted model and the
//! fake Codex: which tasks get the tools, a background agent's result
//! reaching the model and the transcript, and an agent that ends with its
//! task.

use pi_ai::faux::faux_tool_call;

use super::*;
use crate::agent::tests::{Harness, eventually, finished, last_user_text};
use crate::agent::{
    AgentRunTerminal, AgentSessionIntegrationKind, AgentSetSessionMcpServerRequest,
};

/// Switch external agents on in Settings, as the Integrations page saves
/// them.
pub(super) fn switch_on_in_settings(harness: &Harness, providers: &[&str]) {
    let entries: Vec<Value> = providers
        .iter()
        .map(|id| json!({"id": id, "enabled": true, "backend": "embedded"}))
        .collect();
    let store = harness.handle.store().unwrap();
    store
        .store()
        .set_account_setting(
            store.account(),
            "agent.integrations",
            &json!({"version": 2, "integrations": entries}),
            1,
        )
        .unwrap();
}

/// Switch external agents on for a task, as its MCP menu does once the
/// agent is installed.
pub(super) fn choose_for_task(runtime: &AgentRuntime, task: &str, providers: &[&str]) {
    runtime
        .store
        .update(task, |row| {
            task::set_chosen_providers(
                row,
                providers
                    .iter()
                    .map(|provider| provider.to_string())
                    .collect(),
            )
        })
        .unwrap();
}

/// The external agent tools a run of the task would declare to the model.
pub(super) async fn declared_agent_tools(runtime: &AgentRuntime, task: &str) -> Vec<String> {
    let row = runtime.store.get(task).unwrap().unwrap();
    let model = runtime.pi_model(&runtime.model, None, Some(false)).await;
    runtime
        .task_session(&row, model)
        .await
        .unwrap()
        .active_tools()
        .into_iter()
        .filter(|name| EXTERNAL_AGENT_TOOLS.contains(&name.as_str()))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_tools_follow_settings_and_the_tasks_choice() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;

    // Chosen for the task, but off in Settings.
    choose_for_task(&runtime, &task, &["codex"]);
    assert!(declared_agent_tools(&runtime, &task).await.is_empty());
    let rows = harness
        .handle
        .list_session_mcp_servers(task.clone())
        .await
        .unwrap();
    assert!(
        rows.iter()
            .all(|row| row.kind != AgentSessionIntegrationKind::ExternalAgent)
    );
    let switch = |provider: &str, enabled| AgentSetSessionMcpServerRequest {
        session_id: task.clone(),
        name: provider.to_string(),
        kind: AgentSessionIntegrationKind::ExternalAgent,
        enabled,
    };
    let error = harness
        .handle
        .set_session_mcp_server_enabled(switch("codex", true))
        .await
        .unwrap_err();
    assert!(
        error.contains("Enable this integration in Settings"),
        "{error}"
    );
    let error = harness
        .handle
        .set_session_mcp_server_enabled(switch("cursor", false))
        .await
        .unwrap_err();
    assert_eq!(error, "Unknown external agent integration");

    // On in Settings and chosen: the model sees the tools from the next run.
    switch_on_in_settings(&harness, &["codex"]);
    assert_eq!(
        declared_agent_tools(&runtime, &task).await,
        EXTERNAL_AGENT_TOOLS
    );
    let skills = crate::agent::config::account_generated_resource_dir(
        harness.handle.paths(),
        &harness.handle.user_id,
    )
    .unwrap()
    .join("skills");
    // Settings is where the skills follow the switch; the page was not used.
    assert!(!skills.join("handoff").exists());

    // Switched off for the task: gone again, and the row says so.
    let rows = harness
        .handle
        .set_session_mcp_server_enabled(switch("codex", false))
        .await
        .unwrap();
    let codex = rows
        .iter()
        .find(|row| row.kind == AgentSessionIntegrationKind::ExternalAgent)
        .unwrap();
    assert_eq!(codex.name, "codex");
    assert_eq!(codex.display_name, "Codex");
    assert!(!codex.enabled);
    assert!(declared_agent_tools(&runtime, &task).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unreadable_integration_settings_leave_new_tasks_without_agents() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let store = harness.handle.store().unwrap();
    store
        .store()
        .set_account_setting(
            store.account(),
            "agent.integrations",
            &json!({"version": 2, "integrations": "not an array"}),
            1,
        )
        .unwrap();

    let task = harness.create_task().await;
    assert_eq!(
        runtime.store.get(&task).unwrap().unwrap().settings["externalAgents"],
        json!([])
    );
    assert!(declared_agent_tools(&runtime, &task).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_desktop_tasks_snapshot_settings_without_rewriting_existing_tasks() {
    let mut harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let existing = harness.create_task().await;
    // Tasks from older builds have no externalAgents key. Enabling Settings
    // later must not reinterpret one as opted in.
    runtime
        .store
        .update(&existing, |row| {
            row.settings
                .as_object_mut()
                .unwrap()
                .remove("externalAgents");
        })
        .unwrap();

    switch_on_in_settings(&harness, &["grok", "codex"]);
    let new = harness.create_task().await;
    assert!(declared_agent_tools(&runtime, &existing).await.is_empty());
    assert_eq!(
        declared_agent_tools(&runtime, &new).await,
        EXTERNAL_AGENT_TOOLS
    );
    let row = runtime.store.get(&new).unwrap().unwrap();
    assert_eq!(row.settings["externalAgents"], json!(["codex", "grok"]));
    assert!(
        runtime
            .store
            .get(&existing)
            .unwrap()
            .unwrap()
            .settings
            .get("externalAgents")
            .is_none()
    );

    // An explicit off survives a Settings round trip and an app restart.
    choose_for_task(&runtime, &new, &[]);
    switch_on_in_settings(&harness, &[]);
    switch_on_in_settings(&harness, &["grok", "codex"]);
    harness.restart().await;
    harness.start().await;
    let runtime = harness.runtime().await;
    assert!(declared_agent_tools(&runtime, &new).await.is_empty());
    assert!(declared_agent_tools(&runtime, &existing).await.is_empty());
    assert_eq!(
        runtime.store.get(&new).unwrap().unwrap().settings["externalAgents"],
        json!([])
    );

    // ACP-created tasks keep their existing no-default external-agent choices.
    let session = harness
        .handle
        .create_surface_session(
            crate::agent::AgentCreateSessionRequest {
                project_root: Some(harness.project.path().to_string_lossy().into_owned()),
                title: None,
                model: None,
                context_limit: None,
                mcp_server_names: None,
            },
            vec![],
            crate::agent::AgentSurfaceCapabilities::default(),
        )
        .await
        .unwrap();
    let acp = session.detail.session.id.as_str();
    assert!(
        runtime
            .store
            .get(acp)
            .unwrap()
            .unwrap()
            .settings
            .get("externalAgents")
            .is_none()
    );
    assert!(declared_agent_tools(&runtime, acp).await.is_empty());
    session.lease.discard_created_if_untouched().await;

    // Settings-disabled providers are omitted; no provider names are
    // hard-coded into the default-selection logic.
    switch_on_in_settings(&harness, &["codex"]);
    let next = harness.create_task().await;
    assert_eq!(
        runtime.store.get(&next).unwrap().unwrap().settings["externalAgents"],
        json!(["codex"])
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_delegates_in_the_background_and_hears_back() {
    let fixtures = Fixtures::new("approve");
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    runtime
        .external_agents
        .set_test_search_path(fixtures.search_path());
    switch_on_in_settings(&harness, &["codex"]);
    let task = harness.create_task().await;
    choose_for_task(&runtime, &task, &["codex"]);

    harness.faux.push_message(vec![faux_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "codex", "prompt": "Work in the background", "background": true}),
    )]);
    harness.faux.push_text("Started it.");
    harness.faux.push_text("The agent is done.");
    let mut run = harness.send(&task, "Delegate this").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert!(
        pi_ai::transcript::current_tools(&requests[0].context.messages)
            .iter()
            .any(|tool| tool.name == AGENT_START_TOOL)
    );

    // The result reaches the model as a message of its own, behind the run
    // or in a run of its own.
    eventually(|| harness.faux.requests().len() >= 3).await;
    eventually(|| !runtime.runs.is_running(&task)).await;
    let requests = harness.faux.requests();
    let result = last_user_text(&requests[2]);
    assert!(
        result.starts_with("A background agent has finished."),
        "{result}"
    );
    assert!(result.contains("Done: accept"), "{result}");
    assert!(result.contains("\"agent\":\"external agent codex-1 (codex)\""));

    // The call's row carries what the agent did; the user never sees the
    // message, and a notice says the agent finished.
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    let row = detail
        .timeline
        .iter()
        .find(|item| item.item_type == "tool")
        .unwrap();
    assert_eq!(row.title.as_deref(), Some("External agent: start"));
    let output = row.output.as_ref().unwrap();
    assert_eq!(
        output["structuredContent"][ACTIVITY_KEY]["status"],
        "completed"
    );
    assert_eq!(
        output["structuredContent"][ACTIVITY_KEY]["fileChanges"][0]["path"],
        "src/lib.rs"
    );
    assert!(
        detail.timeline.iter().any(|item| {
            item.text.as_deref() == Some("External agent codex-1 (Codex) finished.")
        })
    );
    assert!(!detail.timeline.iter().any(|item| {
        item.text
            .as_deref()
            .is_some_and(|text| text.contains("A background agent has finished"))
    }));
    // The agent's progress joined the call's row as it streamed.
    assert!(harness.recorder.events().iter().any(|event| matches!(
        event,
        AgentServiceEvent::TimelineItem { item, .. }
            if item.id == row.id && item.output.as_ref().is_some_and(|output| {
                output["structuredContent"][ACTIVITY_KEY]["agentId"] == "codex-1"
            })
    )));
    assert!(harness.handle.session_subagents(&task).await.is_empty());
    runtime.external_agents.shutdown_all(WAIT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_agents_question_reaches_the_model_which_answers_it() {
    let fixtures = Fixtures::new("question");
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    runtime
        .external_agents
        .set_test_search_path(fixtures.search_path());
    switch_on_in_settings(&harness, &["codex"]);
    let task = harness.create_task().await;
    choose_for_task(&runtime, &task, &["codex"]);

    harness.faux.push_message(vec![faux_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "codex", "prompt": "Ask me something", "background": true}),
    )]);
    harness.faux.push_text("Started it.");
    harness.faux.push_message(vec![faux_tool_call(
        AGENT_SEND_TOOL,
        json!({"provider": "codex", "agent_id": "codex-1", "prompt": "Spaces"}),
    )]);
    harness.faux.push_text("Answered.");
    let mut run = harness.send(&task, "Delegate this").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    // The question reaches the model as a message of its own; the model
    // answers it, and the user's question card never shows.
    eventually(|| harness.faux.requests().len() >= 4).await;
    eventually(|| !runtime.runs.is_running(&task)).await;
    let requests = harness.faux.requests();
    let question = last_user_text(&requests[2]);
    assert!(
        question.starts_with("A background agent asked a question and is waiting for your answer."),
        "{question}"
    );
    assert!(question.contains("style: Tabs or spaces?"), "{question}");
    assert!(
        question.contains(r#"Answer with agent_send(provider: "codex", agent_id: "codex-1")."#),
        "{question}"
    );

    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    let answer = detail
        .timeline
        .iter()
        .find(|item| item.title.as_deref() == Some("External agent: continue"))
        .unwrap();
    let activity = &answer.output.as_ref().unwrap()["structuredContent"][ACTIVITY_KEY];
    assert_eq!(activity["status"], "completed");
    assert!(
        activity["text"]
            .as_str()
            .unwrap()
            .contains("Chosen: Spaces"),
        "{activity}"
    );
    // The answering call waited for the turn, so its end is no notice.
    assert_eq!(harness.faux.requests().len(), 4);
    runtime
        .external_agents
        .shutdown_all(Duration::from_secs(5))
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_working_agent_shows_until_it_stops_and_goes_with_its_task() {
    let fixtures = Fixtures::new("slow");
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    let call = || ExternalAgentCall {
        session_id: task.clone(),
        working_dir: harness.project.path().to_path_buf(),
        row_id: Some("row-1".to_string()),
        login_path: Some(fixtures.search_path()),
        cancel_token: CancellationToken::new(),
        permissions: task_gate(
            AgentPermissionMode::FullAccess,
            AgentEventDispatcher::new(Arc::new(RecordingSink::default())),
        ),
        subagent: SubagentContext::root(&task, DEFAULT_MAX_SUBAGENT_DEPTH),
    };
    let started = runtime
        .external_agents
        .start(call(), codex_start("Take your time", true))
        .await;
    assert!(result_text(&started).starts_with("Status: running"));
    let pid = fixtures.fixture_pid().await;

    // A task opened again shows the agent above its composer, and its row
    // as the agent left it.
    let working = harness.handle.session_subagents(&task).await;
    assert_eq!(working.len(), 1);
    assert_eq!(working[0].external.as_ref().unwrap().provider, "codex");
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    let row = detail
        .timeline
        .iter()
        .find(|item| item.id == "row-1")
        .unwrap();
    assert_eq!(row.status.as_deref(), Some("running"));

    // Stopped from its row: the model hears of it, and its process goes.
    harness.faux.push_text("Noted.");
    harness
        .handle
        .cancel_external_agent(&task, "codex-1")
        .await
        .unwrap();
    wait_for(|| (!process_alive(pid)).then_some(())).await;
    assert!(harness.handle.session_subagents(&task).await.is_empty());
    eventually(|| harness.faux.requests().len() == 1).await;
    assert!(last_user_text(&harness.faux.requests()[0]).contains("\"status\":\"cancelled\""));
    eventually(|| !runtime.runs.is_running(&task)).await;

    // Deleting the task ends its agents, and tells no one.
    fs::remove_file(&fixtures.pid_file).unwrap();
    let resumed = runtime
        .external_agents
        .send(
            call(),
            AgentSendParams {
                provider: "codex".into(),
                agent_id: "codex-1".into(),
                prompt: "Carry on".into(),
                answers: BTreeMap::new(),
                background: true,
                model: None,
                effort: None,
            },
        )
        .await;
    assert!(result_text(&resumed).starts_with("Status: running"));
    let pid = fixtures.fixture_pid().await;
    harness.handle.delete_session(task.clone()).await.unwrap();
    wait_for(|| (!process_alive(pid)).then_some(())).await;
    assert!(harness.handle.session_subagents(&task).await.is_empty());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(harness.faux.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_external_agent_output_spills_to_disk_and_stays_full_in_transcript() {
    let fixtures = Fixtures::new("big-output");
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    runtime
        .external_agents
        .set_test_search_path(fixtures.search_path());
    switch_on_in_settings(&harness, &["codex"]);
    let task = harness.create_task().await;
    choose_for_task(&runtime, &task, &["codex"]);

    harness.faux.push_message(vec![faux_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "codex", "prompt": "Write a long report", "background": false}),
    )]);
    harness.faux.push_text("Got the spilled report.");
    let mut run = harness.send(&task, "Run codex for a big report").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 2);
    let tool_result = requests[1]
        .context
        .messages
        .iter()
        .find_map(|msg| match msg {
            pi_ai::Message::ToolResult(tr) if tr.tool_name == AGENT_START_TOOL => Some(tr),
            _ => None,
        })
        .expect("agent_start tool result sent to model");
    let model_text = content_text(&tool_result.content);
    assert!(model_text.contains("HEAD_MARKER_ALPHA"), "{model_text}");
    assert!(model_text.contains("TAIL_MARKER_OMEGA"), "{model_text}");
    assert!(
        !model_text.contains("MIDDLE_NEEDLE_4242"),
        "middle should be omitted from inline preview"
    );
    assert!(
        model_text.contains("[Full output: "),
        "model must receive spill file pointer: {model_text}"
    );
    let details = tool_result
        .details
        .as_ref()
        .expect("tool result details preserved");
    let spill_path = PathBuf::from(
        details["fullOutputPath"]
            .as_str()
            .expect("fullOutputPath recorded in details"),
    );
    let spilled_full = fs::read_to_string(&spill_path).expect("spill file readable");
    assert!(spilled_full.contains("HEAD_MARKER_ALPHA"));
    assert!(spilled_full.contains("MIDDLE_NEEDLE_4242"));
    assert!(spilled_full.contains("TAIL_MARKER_OMEGA"));
    // The UI's structured external-agent activity still carries the full text.
    let ui_text = details[ACTIVITY_KEY]["text"]
        .as_str()
        .expect("mapleExternalAgent details preserved");
    assert!(ui_text.contains("HEAD_MARKER_ALPHA"));
    assert!(ui_text.contains("MIDDLE_NEEDLE_4242"));
    assert!(ui_text.contains("TAIL_MARKER_OMEGA"));

    runtime.external_agents.shutdown_all(WAIT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_agent_response_over_512k_spills_full_original_while_bounding_transcript() {
    let fixtures = Fixtures::new("huge-output");
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    runtime
        .external_agents
        .set_test_search_path(fixtures.search_path());
    switch_on_in_settings(&harness, &["codex"]);
    let task = harness.create_task().await;
    choose_for_task(&runtime, &task, &["codex"]);

    harness.faux.push_message(vec![faux_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "codex", "prompt": "Write a >512 KiB report", "background": false}),
    )]);
    harness.faux.push_text("Got the huge report.");
    let mut run = harness.send(&task, "Run codex for a >512 KiB report").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 2);
    let tool_result = requests[1]
        .context
        .messages
        .iter()
        .find_map(|msg| match msg {
            pi_ai::Message::ToolResult(tr) if tr.tool_name == AGENT_START_TOOL => Some(tr),
            _ => None,
        })
        .expect("agent_start tool result sent to model");
    let details = tool_result.details.as_ref().expect("details preserved");
    // Transcript preview stays bounded at MAX_ACTIVITY_TEXT_BYTES.
    let ui_text = details[ACTIVITY_KEY]["text"]
        .as_str()
        .expect("mapleExternalAgent text present");
    assert!(
        !ui_text.contains("OVER_512K_MIDDLE_MARKER"),
        "transcript preview should have cut the middle above 512 KiB"
    );
    // The spill file preserves the full original >512 KiB response including the middle marker.
    let spill_path = PathBuf::from(
        details["fullOutputPath"]
            .as_str()
            .expect("fullOutputPath recorded"),
    );
    let spilled_full = fs::read_to_string(&spill_path).expect("spill file readable");
    assert!(
        spilled_full.len() > MAX_ACTIVITY_TEXT_BYTES,
        "spill file must contain the original >512 KiB response (got {} bytes)",
        spilled_full.len()
    );
    assert!(spilled_full.contains("OVER_512K_HEAD"));
    assert!(spilled_full.contains("OVER_512K_MIDDLE_MARKER"));
    assert!(spilled_full.contains("OVER_512K_TAIL"));

    runtime.external_agents.shutdown_all(WAIT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn background_external_agent_response_over_512k_spills_full_original_to_task_dir() {
    let fixtures = Fixtures::new("huge-output");
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    runtime
        .external_agents
        .set_test_search_path(fixtures.search_path());
    switch_on_in_settings(&harness, &["codex"]);
    let task = harness.create_task().await;
    choose_for_task(&runtime, &task, &["codex"]);

    harness.faux.push_message(vec![faux_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "codex", "prompt": "Write a >512 KiB report", "background": true}),
    )]);
    harness.faux.push_text("Started it.");
    harness.faux.push_text("Got the background huge report.");
    let mut run = harness.send(&task, "Delegate huge report").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    eventually(|| harness.faux.requests().len() >= 3).await;
    eventually(|| !runtime.runs.is_running(&task)).await;
    let requests = harness.faux.requests();
    let notice = last_user_text(&requests[2]);
    let json: Value = serde_json::from_str(notice.rsplit("\n\n").next().unwrap()).unwrap();
    assert_eq!(json["truncated"], true);
    let spill_path = PathBuf::from(
        json["fullOutputPath"]
            .as_str()
            .expect("background notice carries fullOutputPath"),
    );
    let task_spill_dir = runtime.spill_output_dir(&task).unwrap();
    assert!(
        spill_path.starts_with(&task_spill_dir),
        "background spill must stay inside the task spill dir: {}",
        spill_path.display()
    );
    let spilled_full = fs::read_to_string(&spill_path).expect("spill file readable");
    assert!(spilled_full.len() > MAX_ACTIVITY_TEXT_BYTES);
    assert!(spilled_full.contains("OVER_512K_HEAD"));
    assert!(spilled_full.contains("OVER_512K_MIDDLE_MARKER"));
    assert!(spilled_full.contains("OVER_512K_TAIL"));

    // The persisted transcript row stays bounded at MAX_ACTIVITY_TEXT_BYTES.
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    let row = detail
        .timeline
        .iter()
        .find(|item| item.item_type == "tool")
        .unwrap();
    let ui_text = row.output.as_ref().unwrap()["structuredContent"][ACTIVITY_KEY]["text"]
        .as_str()
        .unwrap();
    assert!(!ui_text.contains("OVER_512K_MIDDLE_MARKER"));

    runtime.external_agents.shutdown_all(WAIT).await;
}
