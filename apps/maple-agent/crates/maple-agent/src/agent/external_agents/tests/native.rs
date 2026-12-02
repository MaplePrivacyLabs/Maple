//! Foreground Maple delegation through the desktop runtime and real tools.

use pi_ai::faux::{FauxProvider, FauxRequest, faux_message, faux_tool_call};
use pi_ai::{AssistantContent, Message};

use super::end_to_end::{choose_for_task, switch_on_in_settings};
use super::*;
use crate::agent::provider::{MAPLE_API, MAPLE_PROVIDER};
use crate::agent::tests::{Harness, eventually, finished, last_user_text, permission_card};
use crate::agent::{
    AgentIntegrationAvailability, AgentRunTerminal, AgentSessionIntegrationKind,
    AgentSetIntegrationEnabledRequest, AgentSetSessionMcpServerRequest,
    AgentSetSessionPermissionModeRequest,
};

async fn maple_task(harness: &Harness) -> String {
    let task = harness.create_task().await;
    switch_on_in_settings(harness, &["maple"]);
    let runtime = harness.runtime().await;
    choose_for_task(&runtime, &task, &["maple"]);
    task
}

fn start(prompt: &str) -> AssistantContent {
    faux_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "maple", "prompt": prompt}),
    )
}

fn tool_results(request: &FauxRequest) -> Vec<String> {
    request
        .context
        .messages
        .iter()
        .filter_map(|message| match message {
            Message::ToolResult(result) => Some(content_text(&result.content)),
            _ => None,
        })
        .collect()
}

fn activity_rows(harness: &Harness) -> Vec<ExternalAgentActivity> {
    harness
        .recorder
        .events()
        .into_iter()
        .filter_map(|event| {
            let AgentServiceEvent::TimelineItem { item, .. } = event else {
                return None;
            };
            let output = item.output?;
            let payload = output.get("structuredContent")?.get(ACTIVITY_KEY)?.clone();
            Some(serde_json::from_value(payload).unwrap())
        })
        .collect()
}

#[tokio::test]
async fn foreground_maple_uses_its_own_context_and_returns_only_its_answer() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let cards = harness
        .handle
        .set_integration_enabled(AgentSetIntegrationEnabledRequest {
            id: "maple".into(),
            enabled: true,
        })
        .await
        .unwrap();
    let maple = cards.iter().find(|card| card.id == "maple").unwrap();
    assert_eq!(maple.availability, AgentIntegrationAvailability::Available);
    assert!(maple.version.is_none());
    harness
        .handle
        .set_session_mcp_server_enabled(AgentSetSessionMcpServerRequest {
            session_id: task.clone(),
            name: "maple".into(),
            kind: AgentSessionIntegrationKind::ExternalAgent,
            enabled: true,
        })
        .await
        .unwrap();
    std::fs::write(
        harness.project.path().join("AGENTS.md"),
        "Project instructions for the fixture",
    )
    .unwrap();
    std::fs::write(
        harness.project.path().join("notes.txt"),
        "private tool output",
    )
    .unwrap();

    harness
        .faux
        .push_tool_call(LIST_AGENT_PROVIDERS_TOOL, json!({}));
    harness.faux.push_message(vec![start("Read the notes")]);
    harness
        .faux
        .push_tool_call("read", json!({"path": "notes.txt"}));
    harness.faux.push_text("The notes are ready.");
    harness.faux.push_text("I got the report.");
    let mut run = harness.send(&task, "Parent-only conversation").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    let listing = &tool_results(&requests[1])[0];
    assert!(
        listing.contains("- maple: Maple is installed."),
        "{listing}"
    );
    assert!(!listing.contains("version"), "{listing}");
    let child = &requests[2];
    assert_eq!(last_user_text(child), "Read the notes");
    assert_eq!(child.model, requests[1].model);
    assert_eq!(child.model.api, MAPLE_API);
    assert_eq!(child.model.provider, MAPLE_PROVIDER);
    let context = serde_json::to_string(&child.context.messages).unwrap();
    assert!(
        context.contains("Project instructions for the fixture"),
        "{context}"
    );
    assert!(
        context.contains("You are a subagent working for another agent"),
        "{context}"
    );
    assert!(!context.contains("Parent-only conversation"), "{context}");

    let tools = pi_ai::transcript::current_tools(&child.context.messages);
    let mut names = tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "bash",
            "edit",
            "open_url",
            "read",
            "read_image",
            "todo_write",
            "web_search",
            "write"
        ]
    );
    assert!(tool_results(&requests[3])[0].contains("private tool output"));
    let parent = tool_results(&requests[4]).pop().unwrap();
    assert!(
        parent.starts_with("Status: completed\nProvider: maple\nAgent ID: maple-"),
        "{parent}"
    );
    assert!(parent.contains("<agent-response>\nThe notes are ready.\n</agent-response>"));
    assert!(!parent.contains("private tool output"));
}

#[tokio::test]
async fn named_maple_model_uses_the_catalog_and_clamps_effort() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness.serve_catalog(json!({
        "object": "list",
        "data": [{"id": "child-model", "context_window": 64000, "capabilities": {"vision": true}}]
    })).await;
    harness.faux.push_tool_call(AGENT_START_TOOL, json!({
        "provider": "maple", "prompt": "Use the catalog model", "model": "child-model", "effort": "max"
    }));
    harness.faux.push_text("Child report.");
    harness.faux.push_text("Parent reply.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    let child = &requests[1];
    assert_eq!(child.model.id, "child-model");
    assert_eq!(child.model.api, MAPLE_API);
    assert_eq!(child.model.provider, MAPLE_PROVIDER);
    assert!(child.model.supports_images());
    assert_eq!(child.model.context_window, 64_000);
    assert_eq!(
        child.model.clamp_thinking_level(pi_ai::ThinkingLevel::Max),
        pi_ai::ThinkingLevel::Off
    );
    assert!(child.options.reasoning.is_none());
}

#[tokio::test]
async fn a_failed_child_reply_is_reported_to_the_parent() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness.faux.push_message(vec![start("Delegate")]);
    harness.faux.push_error("Maple credits are exhausted");
    harness.faux.push_text("The child failed.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let result = &tool_results(&harness.faux.requests()[2])[0];
    assert!(result.starts_with("Status: failed"));
    assert!(result.contains("Maple credits are exhausted"));
}

#[tokio::test]
async fn unknown_maple_model_never_starts_a_child() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .serve_catalog(json!({"object": "list", "data": [{"id": "child-model"}]}))
        .await;
    harness.faux.push_tool_call(
        AGENT_START_TOOL,
        json!({
            "provider": "maple", "prompt": "Never sent", "model": "unknown"
        }),
    );
    harness.faux.push_text("Parent reply.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 2);
    let result = tool_results(&requests[1]).pop().unwrap();
    assert!(
        result.contains("Unknown Maple model 'unknown'. Available Maple models: child-model"),
        "{result}"
    );
    assert!(activity_rows(&harness).is_empty());
}

#[tokio::test]
async fn maple_subagent_cwd_cannot_leave_the_project() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness.faux.push_tool_call(
        AGENT_START_TOOL,
        json!({
            "provider": "maple", "prompt": "Never sent", "cwd": ".."
        }),
    );
    harness.faux.push_text("Parent reply.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 2);
    assert!(tool_results(&requests[1])[0].contains("outside the project root"));
    assert!(activity_rows(&harness).is_empty());
}

#[tokio::test]
async fn two_foreground_maple_calls_run_concurrently() {
    let harness =
        Harness::with_faux(FauxProvider::new().with_chunk_delay(Duration::from_millis(5))).await;
    let task = maple_task(&harness).await;
    harness
        .faux
        .push_message(vec![start("First job"), start("Second job")]);
    for _ in 0..2 {
        harness.faux.push_fn(|request| {
            let answer = format!(
                "Completed {}. {}",
                last_user_text(request),
                "Details. ".repeat(30)
            );
            faux_message(vec![AssistantContent::text(answer)])
        });
    }
    harness.faux.push_text("Both finished.");
    let mut run = harness.send(&task, "Delegate twice").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let rows = activity_rows(&harness);
    let first_end = rows
        .iter()
        .position(|row| row.status == "completed")
        .unwrap();
    let running = rows[..first_end]
        .iter()
        .map(|row| row.agent_id.as_str())
        .collect::<std::collections::HashSet<_>>();
    assert_eq!(running.len(), 2);
    let requests = harness.faux.requests();
    let results = tool_results(&requests[3]);
    assert!(
        results
            .iter()
            .any(|result| result.contains("Completed First job."))
    );
    assert!(
        results
            .iter()
            .any(|result| result.contains("Completed Second job."))
    );
}

#[tokio::test]
async fn row_streams_live_activity_and_stop_returns_control_to_parent() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    let cwd = harness.project.path().join("subdir");
    std::fs::create_dir(&cwd).unwrap();
    harness.faux.push_tool_call(
        AGENT_START_TOOL,
        json!({
            "provider": "maple", "prompt": "Do some work", "cwd": "subdir"
        }),
    );
    harness.faux.push_message(vec![
        AssistantContent::text("Working on it."),
        faux_tool_call("bash", json!({"command": "exit 7"})),
        faux_tool_call(
            "write",
            json!({"path": "out.txt", "content": "written by child"}),
        ),
        faux_tool_call(
            "todo_write",
            json!({"todos": [{"content": "Write output", "status": "completed"}]}),
        ),
    ]);
    harness.faux.push_hang();
    harness.faux.push_text("Stopped the child.");
    let mut run = harness.send(&task, "Delegate").await;
    eventually(|| harness.faux.requests().len() == 3).await;

    let rows = activity_rows(&harness);
    assert!(
        rows.iter()
            .any(|r| r.status == "running" && r.text.contains("Working on it."))
    );
    let live = rows.last().unwrap();
    assert_eq!(live.status, "running");
    assert_eq!(live.file_changes[0].path, "out.txt");
    assert_eq!(live.commands[0].command, "exit 7");
    assert_eq!(live.commands[0].exit_code, Some(7));
    assert_eq!(live.commands[0].status, "failed");
    assert_eq!(live.todos[0].text, "Write output");
    assert!(live.todos[0].completed);
    assert_eq!(
        std::fs::read_to_string(cwd.join("out.txt")).unwrap(),
        "written by child"
    );

    harness
        .handle
        .cancel_external_agent(&task, &live.agent_id)
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert!(requests[2].options.cancel.is_cancelled());
    assert!(
        tool_results(&requests[3])
            .last()
            .unwrap()
            .starts_with("Status: cancelled")
    );
}

#[tokio::test]
async fn stopping_the_parent_aborts_its_waiting_child() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness.faux.push_message(vec![start("Wait")]);
    harness.faux.push_hang();
    let mut run = harness.send(&task, "Delegate").await;
    eventually(|| harness.faux.requests().len() == 2).await;
    harness
        .handle
        .cancel_desktop_run(run.run_id.clone())
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Cancelled);
    assert!(harness.faux.requests()[1].options.cancel.is_cancelled());
    assert_eq!(activity_rows(&harness).last().unwrap().status, "cancelled");
}

const DENY: &str = r#"{"answers":{"permission":{"answers":["Deny"]}}}"#;

fn child_asks_to_write(harness: &Harness) {
    harness.faux.push_message(vec![start("Create a file")]);
    let classifier = harness.classifier.clone();
    harness.faux.push_fn(move |_| {
        classifier.set_hazard(Some("other_destructive"));
        faux_message(vec![faux_tool_call(
            "bash",
            json!({"command": "touch denied.txt"}),
        )])
    });
}

#[tokio::test]
async fn child_permission_card_belongs_to_parent_and_denial_prevents_execution() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    child_asks_to_write(&harness);
    harness.faux.push_text("Permission was denied.");
    harness.faux.push_text("The child could not write.");
    let mut run = harness.send(&task, "Delegate").await;
    let (request_id, prompt) = permission_card(&harness, &task, 0).await;
    assert_eq!(prompt.tool, "bash");
    assert_eq!(prompt.action, "touch denied.txt");
    assert!(
        harness
            .service
            .answer_question(&request_id, DENY.into())
            .await
    );
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert!(!harness.project.path().join("denied.txt").exists());
    assert!(tool_results(&harness.faux.requests()[2])[0].contains("declined this tool call"));
}

#[tokio::test]
async fn stopping_a_child_withdraws_its_pending_card() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    child_asks_to_write(&harness);
    harness.faux.push_text("The child was stopped.");
    let mut run = harness.send(&task, "Delegate").await;
    let (request_id, _) = permission_card(&harness, &task, 0).await;
    let agent_id = &activity_rows(&harness)[0].agent_id;
    harness
        .handle
        .cancel_external_agent(&task, agent_id)
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 3);
    assert!(tool_results(&requests[2])[0].starts_with("Status: cancelled"));
    assert!(harness.recorder.events().iter().any(|event| matches!(event,
        AgentServiceEvent::QuestionResolved { request_id: resolved } if resolved == &request_id
    )));
    assert!(
        !harness
            .service
            .answer_question(&request_id, DENY.into())
            .await
    );
    assert!(!harness.project.path().join("denied.txt").exists());
}

#[tokio::test]
async fn maple_starts_require_both_settings_and_task_selection() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    harness
        .handle
        .set_session_permission_mode(AgentSetSessionPermissionModeRequest {
            session_id: task.clone(),
            mode: AgentPermissionMode::FullAccess,
        })
        .await
        .unwrap();

    for (enabled, chosen) in [
        (&["codex", "maple"][..], &["codex"][..]),
        (&["codex"][..], &["codex", "maple"][..]),
    ] {
        switch_on_in_settings(&harness, enabled);
        choose_for_task(&runtime, &task, chosen);
        harness
            .faux
            .push_tool_call(LIST_AGENT_PROVIDERS_TOOL, json!({}));
        harness.faux.push_message(vec![start("Try to start Maple")]);
        harness.faux.push_text("No Maple delegation.");
        let mut run = harness.send(&task, "List providers and delegate").await;
        assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
        let requests = harness.faux.requests();
        let results = tool_results(requests.last().unwrap());
        let [listing, refusal] = &results[results.len() - 2..] else {
            unreachable!()
        };
        assert!(listing.contains("- codex:"), "{listing}");
        assert!(!listing.contains("- maple:"), "{listing}");
        assert!(refusal.contains("not enabled for this task"), "{refusal}");
    }
    assert!(activity_rows(&harness).is_empty());
}
