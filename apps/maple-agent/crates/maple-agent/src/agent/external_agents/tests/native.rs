//! Maple subagents through the desktop runtime and real tools: foreground
//! and background turns, follow-ups, Stop, the shared cap, and how they end
//! with their task or a restart.

use pi_ai::faux::{FauxProvider, FauxRequest, faux_message, faux_tool_call};
use pi_ai::{AssistantContent, Message, ThinkingLevel};

use super::end_to_end::{choose_for_task, declared_agent_tools, switch_on_in_settings};
use super::*;
use crate::agent::external_agents::driver::TurnOutcome;
use crate::agent::external_agents::native::{Ended, SubagentApprovalTarget, report, run_prompt};
use crate::agent::external_agents::owner::AgentInfo;
use crate::agent::provider::{MAPLE_API, MAPLE_PROVIDER};
use crate::agent::tests::{
    Harness, eventually, finished, last_user_text, permission_card, user_texts,
};
use crate::agent::{
    AgentIntegrationAvailability, AgentPermissionPrompt, AgentRunTerminal,
    AgentSessionIntegrationKind, AgentSessionMcpServer, AgentSetIntegrationEnabledRequest,
    AgentSetSessionMcpServerRequest, AgentSetSessionPermissionModeRequest,
    AgentSetToolEnabledRequest,
};

pub(super) async fn maple_task(harness: &Harness) -> String {
    let task = harness.create_task().await;
    switch_on_in_settings(harness, &["maple"]);
    let runtime = harness.runtime().await;
    choose_for_task(&runtime, &task, &["maple"]);
    task
}

pub(super) fn start(prompt: &str) -> AssistantContent {
    faux_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "maple", "prompt": prompt}),
    )
}

pub(super) fn tool_results(request: &FauxRequest) -> Vec<String> {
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

pub(super) fn activity_rows(harness: &Harness) -> Vec<ExternalAgentActivity> {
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
        listing.contains("- maple: Maple, built in. Runs another Maple model"),
        "{listing}"
    );
    assert!(
        listing.contains("use the MCP servers enabled for this task"),
        "{listing}"
    );
    assert!(
        listing.contains("no Python, computer use or subagents"),
        "{listing}"
    );
    for cli_wording in ["install", "version", "sign", "PATH"] {
        assert!(!listing.contains(cli_wording), "{listing}");
    }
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
        "data": [{"id": "child-model", "context_window": 64000, "capabilities": {"chat": true, "vision": true}}]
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
    harness.faux.push_tool_call(
        AGENT_SEND_TOOL,
        json!({"provider": "maple", "agent_id": "maple-1", "prompt": "Try again"}),
    );
    harness.faux.push_text("Second try.");
    harness.faux.push_text("Stopped and continued the child.");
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
    // The next send is a new turn in the same conversation.
    assert!(user_texts(&requests[4]).contains(&"Do some work".to_string()));
    assert_eq!(last_user_text(&requests[4]), "Try again");
    assert!(
        tool_results(&requests[5])
            .last()
            .unwrap()
            .contains("<agent-response>\nSecond try.\n</agent-response>")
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

pub(super) const DENY: &str = r#"{"answers":{"permission":{"answers":["Deny"]}}}"#;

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

fn assert_legacy_permission_prompt(encoded: Value, reason: crate::agent::AgentPermissionReason) {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct LegacyPrompt {
        reason: crate::agent::AgentPermissionReason,
        tool: String,
        action: String,
        call_id: Option<String>,
    }
    let earlier: LegacyPrompt = serde_json::from_value(encoded).unwrap();
    assert_eq!(earlier.reason, reason);
    assert_eq!(earlier.tool, "bash");
    assert_eq!(earlier.action, "touch denied.txt");
    assert_eq!(earlier.call_id, None);
}

/// Deny the task's first card, its subagent's request to write a file.
async fn deny_the_childs_first_card(harness: &Harness, task: &str) -> AgentPermissionPrompt {
    let (request_id, prompt) = permission_card(harness, task, 0).await;
    assert!(
        harness
            .service
            .answer_question(&request_id, DENY.into())
            .await
    );
    prompt
}

#[tokio::test]
async fn child_permission_card_belongs_to_parent_and_denial_prevents_execution() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    child_asks_to_write(&harness);
    harness.faux.push_text("I could not create it.");
    harness.faux.push_text("The child finished.");
    let mut run = harness.send(&task, "Delegate").await;
    let (_, prompt) = permission_card(&harness, &task, 0).await;
    assert_eq!(prompt.tool, "bash");
    assert_eq!(prompt.action, "touch denied.txt");
    assert_eq!(prompt.call_id, None);
    let encoded = serde_json::to_value(&prompt).unwrap();
    assert_eq!(
        encoded["subagent"]["row"],
        json!({"runId":"external-maple-1","occurrence":1})
    );
    assert_eq!(encoded["subagent"]["name"], "glm-5-3 (maple-1)");
    assert!(encoded.get("callId").is_none());
    assert_legacy_permission_prompt(encoded, prompt.reason);
    let target = prompt.subagent.unwrap();
    assert_eq!(target.name, "glm-5-3 (maple-1)");
    let runtime = harness.runtime().await;
    let live = runtime.external_agents.live_rows(&task).await;
    assert_eq!(live[0].live.as_ref(), Some(&target.row));
    assert_eq!(live[0].persisted, target.persisted);
    let waiting = harness.handle.session_subagents(&task).await;
    assert_eq!(
        waiting[0].activity.as_deref(),
        Some("Waiting for you to approve touch denied.txt")
    );

    deny_the_childs_first_card(&harness, &task).await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert!(
        activity_rows(&harness)
            .last()
            .unwrap()
            .pending_permission
            .is_none()
    );
    assert!(!harness.project.path().join("denied.txt").exists());
    assert!(tool_results(&harness.faux.requests()[2])[0].contains("declined this tool call"));
}

#[tokio::test]
async fn a_child_can_ask_again_after_a_denial_and_run_what_is_allowed() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    child_asks_to_write(&harness);
    harness
        .faux
        .push_tool_call("bash", json!({"command": "touch allowed.txt"}));
    harness.faux.push_text("Created the second file.");
    harness.faux.push_text("The child finished.");
    let mut run = harness.send(&task, "Delegate").await;
    let denied = deny_the_childs_first_card(&harness, &task).await;

    let (request_id, prompt) = permission_card(&harness, &task, 1).await;
    assert_eq!(prompt.subagent, denied.subagent);
    assert_eq!(prompt.action, "touch allowed.txt");
    let activity = activity_rows(&harness).pop().unwrap();
    assert_eq!(activity.status, "running");
    assert_eq!(
        activity.declined,
        ["touch denied.txt: the user declined it."]
    );
    assert!(
        harness
            .service
            .answer_question(&request_id, "Allow once".into())
            .await
    );
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert!(harness.project.path().join("allowed.txt").exists());
    let activity = activity_rows(&harness).pop().unwrap();
    assert_eq!(activity.status, "completed");
    assert_eq!(
        activity.declined,
        ["touch denied.txt: the user declined it."]
    );
    assert_eq!(activity.commands.len(), 1);
    assert_eq!(activity.commands[0].command, "touch allowed.txt");
}

#[tokio::test]
async fn a_childs_refusal_is_saved_on_its_transcript_row() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    child_asks_to_write(&harness);
    harness.faux.push_text("I could not create it.");
    harness.faux.push_text("The child finished.");
    let mut run = harness.send(&task, "Delegate").await;
    // The row the card names, while it is live.
    let (_, prompt) = permission_card(&harness, &task, 0).await;
    let target = prompt.subagent.unwrap().row;
    let live = harness
        .runtime()
        .await
        .external_agents
        .live_rows(&task)
        .await;
    let row_id = live
        .iter()
        .find(|row| row.live.as_ref() == Some(&target))
        .unwrap()
        .id
        .clone();
    deny_the_childs_first_card(&harness, &task).await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let activity = activity_rows(&harness).pop().unwrap();
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    let row = detail.timeline.iter().find(|row| row.id == row_id).unwrap();
    let payload = &row.output.as_ref().unwrap()["structuredContent"][ACTIVITY_KEY];
    assert_eq!(
        payload["declined"],
        json!(["touch denied.txt: the user declined it."])
    );
    assert_eq!(payload["declined"], json!(activity.declined));
    assert_eq!(
        payload["refusals"],
        json!([{"action": "touch denied.txt", "kind": "declined"}])
    );
}

#[tokio::test]
async fn a_child_approval_on_agent_send_marks_the_continuation_row() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness.faux.push_message(vec![start("Look around")]);
    harness.faux.push_text("Ready.");
    harness.faux.push_tool_call(
        AGENT_SEND_TOOL,
        json!({"provider": "maple", "agent_id": "maple-1", "prompt": "Create a file"}),
    );
    let classifier = harness.classifier.clone();
    harness.faux.push_fn(move |_| {
        classifier.set_hazard(Some("other_destructive"));
        faux_message(vec![faux_tool_call(
            "bash",
            json!({"command":"touch allowed.txt"}),
        )])
    });
    harness.faux.push_text("Created it.");
    harness.faux.push_text("Done.");

    let mut run = harness.send(&task, "Delegate twice").await;
    let (request_id, prompt) = permission_card(&harness, &task, 0).await;
    let target = prompt.subagent.unwrap();
    let runtime = harness.runtime().await;
    let rows = runtime.external_agents.live_rows(&task).await;
    assert_eq!(rows[0].live.as_ref(), Some(&target.row));
    assert_eq!(target.row.occurrence, 2);
    assert!(harness.recorder.events().iter().any(|event| matches!(
        event,
        AgentServiceEvent::Run { event: AgentRunEvent::TimelineItem(item), .. }
            if item.id == rows[0].id
                && item.label.as_ref().and_then(|label| label.name.as_deref()) == Some(AGENT_SEND_TOOL)
    )));
    assert!(
        harness
            .service
            .answer_question(&request_id, "Allow once".into())
            .await
    );
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert!(harness.project.path().join("allowed.txt").exists());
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

/// Switch Maple on or off under Settings > Integrations, as the card does
/// here or from a paired computer.
async fn switch_maple_in_settings(harness: &Harness, enabled: bool) {
    harness
        .handle
        .set_integration_enabled(AgentSetIntegrationEnabledRequest {
            id: "maple".into(),
            enabled,
        })
        .await
        .unwrap();
}

/// Switch Maple on or off for a task, as its composer row does.
async fn switch_maple_for_task(
    harness: &Harness,
    task: &str,
    enabled: bool,
) -> Result<Vec<AgentSessionMcpServer>, String> {
    harness
        .handle
        .set_session_mcp_server_enabled(AgentSetSessionMcpServerRequest {
            session_id: task.to_string(),
            name: "maple".into(),
            kind: AgentSessionIntegrationKind::ExternalAgent,
            enabled,
        })
        .await
}

/// The task's Maple row in the composer's Integrations menu, if it has one.
async fn maple_row(harness: &Harness, task: &str) -> Option<AgentSessionMcpServer> {
    harness
        .handle
        .list_session_mcp_servers(task.to_string())
        .await
        .unwrap()
        .into_iter()
        .find(|row| row.kind == AgentSessionIntegrationKind::ExternalAgent && row.name == "maple")
}

fn saved_choice(runtime: &AgentRuntime, task: &str) -> Value {
    runtime.store.get(task).unwrap().unwrap().settings["externalAgents"].clone()
}

/// Settings and the composer drive Maple through the host operations both
/// this computer and a paired one call, with the rules of the other agents:
/// off in Settings it is offered nowhere, on it is selected for each new
/// desktop task, and either switch turned off keeps it from the next run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn maple_follows_the_settings_and_task_switches() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;

    // Off in Settings: the composer has no row, and the task cannot pick it.
    let earlier = harness.create_task().await;
    assert!(maple_row(&harness, &earlier).await.is_none());
    assert!(declared_agent_tools(&runtime, &earlier).await.is_empty());
    let error = switch_maple_for_task(&harness, &earlier, true)
        .await
        .unwrap_err();
    assert!(
        error.contains("Enable this integration in Settings"),
        "{error}"
    );

    // On in Settings: a new desktop task selects it and delegates to it. A
    // task created earlier shows the row, switched off.
    switch_maple_in_settings(&harness, true).await;
    let task = harness.create_task().await;
    assert_eq!(saved_choice(&runtime, &task), json!(["maple"]));
    let row = maple_row(&harness, &task).await.expect("a Maple row");
    assert_eq!(row.display_name, "Maple");
    assert!(row.enabled && row.available);
    let earlier_row = maple_row(&harness, &earlier).await.expect("a Maple row");
    assert!(!earlier_row.enabled && earlier_row.available);
    harness.faux.push_message(vec![start("Count the files")]);
    harness.faux.push_text("Three files.");
    harness.faux.push_text("Maple counted three.");
    let mut run = harness.send(&task, "Delegate the count").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    eventually(|| !runtime.runs.is_running(&task)).await;
    let result = tool_results(harness.faux.requests().last().unwrap())
        .pop()
        .unwrap();
    assert!(
        result.starts_with("Status: completed\nProvider: maple"),
        "{result}"
    );

    // Off for the task: saved with it, and gone from its next run.
    let rows = switch_maple_for_task(&harness, &task, false).await.unwrap();
    assert!(rows.iter().any(|row| row.name == "maple" && !row.enabled));
    assert_eq!(saved_choice(&runtime, &task), json!([]));
    assert!(declared_agent_tools(&runtime, &task).await.is_empty());
    switch_maple_for_task(&harness, &task, true).await.unwrap();
    assert_eq!(
        declared_agent_tools(&runtime, &task).await,
        EXTERNAL_AGENT_TOOLS
    );

    // Off in Settings: the task keeps its choice, but the row is hidden and
    // the next run cannot use it.
    switch_maple_in_settings(&harness, false).await;
    assert!(maple_row(&harness, &task).await.is_none());
    assert!(declared_agent_tools(&runtime, &task).await.is_empty());
    assert_eq!(saved_choice(&runtime, &task), json!(["maple"]));

    // On again: the task's choice applies once more.
    switch_maple_in_settings(&harness, true).await;
    assert!(
        maple_row(&harness, &task)
            .await
            .is_some_and(|row| row.enabled)
    );
    assert_eq!(
        declared_agent_tools(&runtime, &task).await,
        EXTERNAL_AGENT_TOOLS
    );
}

/// `/handoff` with Maple the only agent switched on: the skill, brought up
/// to date when the runtime starts, leads the model to a Maple subagent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn handoff_with_only_maple_selected_starts_a_maple_subagent() {
    let mut harness = Harness::new().await;
    switch_maple_in_settings(&harness, true).await;
    let handoff = crate::agent::config::account_generated_resource_dir(
        harness.handle.paths(),
        &harness.handle.user_id,
    )
    .unwrap()
    .join("skills")
    .join("handoff")
    .join("SKILL.md");
    let current = std::fs::read_to_string(&handoff).unwrap();
    let outdated = current.replace(", Antigravity or Maple", " or Antigravity");
    crate::private_file::write_private_file(&handoff, outdated.as_bytes()).unwrap();
    harness.restart().await;
    harness.start().await;
    assert_eq!(std::fs::read_to_string(&handoff).unwrap(), current);

    let task = harness.create_task().await;
    let project = harness.project.path().to_string_lossy().into_owned();
    let prompt = harness
        .handle
        .expand_slash_command(Some(&project), "handoff", "Summarize notes.txt")
        .unwrap()
        .expect("the handoff skill");
    assert!(prompt.contains("A Maple subagent (`maple`)"), "{prompt}");

    harness
        .faux
        .push_tool_call(LIST_AGENT_PROVIDERS_TOOL, json!({}));
    harness
        .faux
        .push_message(vec![start("Summarize notes.txt for the parent")]);
    harness.faux.push_text("Notes summarized.");
    harness.faux.push_text("The subagent summarized the notes.");
    let mut run = harness.send(&task, &prompt).await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    let listing = &tool_results(&requests[1])[0];
    assert_eq!(listing.matches("\n- ").count(), 1, "{listing}");
    assert!(listing.contains("\n- maple: "), "{listing}");
    assert_eq!(
        last_user_text(&requests[2]),
        "Summarize notes.txt for the parent"
    );
    let result = tool_results(&requests[3]).pop().unwrap();
    assert!(
        result.starts_with("Status: completed\nProvider: maple"),
        "{result}"
    );
    assert!(result.contains("Notes summarized."), "{result}");
}

pub(super) fn maple_start(prompt: &str, background: bool) -> AgentStartParams {
    AgentStartParams {
        provider: "maple".into(),
        prompt: prompt.into(),
        background,
        model: None,
        effort: None,
        cwd: None,
    }
}

pub(super) fn maple_send(prompt: &str, background: bool) -> AgentSendParams {
    AgentSendParams {
        provider: "maple".into(),
        agent_id: "maple-1".into(),
        prompt: prompt.into(),
        answers: BTreeMap::new(),
        background,
        model: None,
        effort: None,
    }
}

fn maple_1() -> AgentRefParams {
    AgentRefParams {
        provider: "maple".into(),
        agent_id: "maple-1".into(),
    }
}

/// Run the task once, which loads it as its first message does, so the
/// registry can be called directly while no run of the task is in flight
/// and every scripted reply goes to the subagent.
pub(super) async fn load(harness: &Harness, task: &str) {
    harness.faux.push_text("Hi.");
    let mut run = harness.send(task, "Hello").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    // The run says it finished just before it leaves the task.
    let runtime = harness.runtime().await;
    eventually(|| !runtime.runs.is_running(task)).await;
}

/// A call of the task's agent tools on row `row`, with the task's own gate.
pub(super) async fn direct_call(harness: &Harness, task: &str, row: &str) -> ExternalAgentCall {
    let runtime = harness.runtime().await;
    ExternalAgentCall {
        session_id: task.to_string(),
        working_dir: harness.project.path().to_path_buf(),
        row_id: Some(row.to_string()),
        login_path: None,
        cancel_token: CancellationToken::new(),
        permissions: runtime.task_gate(task).await.unwrap(),
        subagent: SubagentContext::root(task, runtime.external_agents.max_subagent_depth()),
    }
}

#[tokio::test]
async fn a_follow_up_continues_the_same_conversation() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .faux
        .push_message(vec![start("Remember the word tangerine.")]);
    harness.faux.push_text("Noted the word.");
    harness.faux.push_tool_call(
        AGENT_SEND_TOOL,
        json!({"provider": "maple", "agent_id": "maple-1", "prompt": "Which word?"}),
    );
    harness.faux.push_text("The word was tangerine.");
    harness.faux.push_text("It remembered.");
    let mut run = harness.send(&task, "Delegate twice").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    let second = serde_json::to_string(&requests[3].context.messages).unwrap();
    assert!(second.contains("Remember the word tangerine."), "{second}");
    assert!(second.contains("Noted the word."), "{second}");
    assert_eq!(last_user_text(&requests[3]), "Which word?");
    // The parent reads only the subagent's answers.
    let parent = tool_results(&requests[4]);
    assert!(parent[0].contains("<agent-response>\nNoted the word.\n</agent-response>"));
    assert!(parent[1].starts_with("Status: completed\nProvider: maple\nAgent ID: maple-1\n"));
    assert!(parent[1].contains("<agent-response>\nThe word was tangerine.\n</agent-response>"));
}

#[tokio::test]
async fn a_turn_runs_at_the_model_and_effort_its_call_asks_for() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {"id": "child-model", "reasoning": {"supported_efforts": ["high", "low"], "default_effort": "low"}},
                {"id": "other-model"}
            ]
        }))
        .await;
    harness.faux.push_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "maple", "prompt": "First", "model": "child-model", "effort": "high"}),
    );
    harness.faux.push_text("One.");
    harness.faux.push_tool_call(
        AGENT_SEND_TOOL,
        json!({"provider": "maple", "agent_id": "maple-1", "prompt": "Second", "effort": "low"}),
    );
    harness.faux.push_text("Two.");
    harness.faux.push_tool_call(
        AGENT_SEND_TOOL,
        json!({"provider": "maple", "agent_id": "maple-1", "prompt": "Third", "model": " other-model ", "effort": " "}),
    );
    harness.faux.push_text("Three.");
    harness.faux.push_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "maple", "prompt": "Never sent", "effort": "hyper"}),
    );
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 8);
    assert_eq!(requests[1].model.id, "child-model");
    assert_eq!(requests[1].options.reasoning, Some(ThinkingLevel::High));
    assert_eq!(requests[3].model.id, "child-model");
    assert_eq!(requests[3].options.reasoning, Some(ThinkingLevel::Low));
    assert!(user_texts(&requests[3]).contains(&"First".to_string()));
    // A blank effort is omitted, and a new model keeps the conversation.
    assert_eq!(requests[5].model.id, "other-model");
    assert_eq!(requests[5].model.api, MAPLE_API);
    assert!(user_texts(&requests[5]).contains(&"Second".to_string()));
    let refusal = tool_results(&requests[7]).pop().unwrap();
    assert_eq!(
        refusal,
        "Unknown Maple thinking level 'hyper'. Use one of: off, minimal, low, medium, high, xhigh, max."
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_background_subagent_reports_to_its_idle_task() {
    // Streamed slowly, so the turn is still running when the call returns.
    let harness =
        Harness::with_faux(FauxProvider::new().with_chunk_delay(Duration::from_millis(10))).await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let answer = format!(
        "The parser skips signatures. {}",
        "Details follow. ".repeat(12)
    );
    harness.faux.push_text(&answer);
    harness.faux.push_text("Thanks, noted.");

    let started = runtime
        .external_agents
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("Audit the parser", true),
        )
        .await;
    let text = result_text(&started);
    assert!(text.starts_with("Status: running"), "{text}");
    assert!(text.contains("Maple will deliver its result"), "{text}");
    let working = harness.handle.session_subagents(&task).await;
    assert_eq!(working.len(), 1);
    assert!(working[0].background);

    // The result reaches the idle task, which starts a run for it.
    eventually(|| harness.faux.requests().len() == 3).await;
    eventually(|| !runtime.runs.is_running(&task)).await;
    let requests = harness.faux.requests();
    let result = last_user_text(&requests[2]);
    assert!(
        result.starts_with("A background agent has finished."),
        "{result}"
    );
    assert!(result.contains("The parser skips signatures."), "{result}");
    assert!(result.contains("\"agent\":\"external agent maple-1 (maple)\""));
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    assert!(
        detail
            .timeline
            .iter()
            .any(|item| item.text.as_deref() == Some("Maple subagent maple-1 (glm-5-3) finished."))
    );
    assert!(!detail.timeline.iter().any(|item| {
        item.text
            .as_deref()
            .is_some_and(|text| text.contains("A background agent has finished"))
    }));
    assert_eq!(activity_rows(&harness).last().unwrap().status, "completed");
    assert!(harness.handle.session_subagents(&task).await.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_working_subagent_refuses_a_send_and_continues_after_agent_cancel() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    harness.faux.push_hang();
    let started = registry
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("Find the bug", true),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: running"));
    eventually(|| harness.faux.requests().len() == 2).await;

    // It shows above the composer, holds maintenance off, and reads as
    // running.
    let working = harness.handle.session_subagents(&task).await;
    assert_eq!(working.len(), 1);
    assert_eq!(working[0].external.as_ref().unwrap().agent_id, "maple-1");
    let rows = registry.live_rows(&task).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, "row-1");
    assert!(registry.while_session_idle(&task, || Ok(())).is_err());
    let status = registry
        .status(&direct_call(&harness, &task, "row-2").await, maple_1())
        .await;
    let text = result_text(&status);
    assert!(text.starts_with("Status: running"), "{text}");
    assert!(text.contains("do not poll"), "{text}");

    // A send while it works gets the answer a CLI agent gives.
    let busy = registry
        .send(
            direct_call(&harness, &task, "row-3").await,
            maple_send("Also check the tests", false),
        )
        .await
        .unwrap_err();
    assert_eq!(busy, machine::busy_message("maple-1"));

    // agent_cancel ends the turn without waking an idle parent; once its
    // cancellation report finishes, maintenance sees the task idle again.
    let cancelled = registry
        .cancel_tool(&direct_call(&harness, &task, "row-4").await, maple_1())
        .await;
    assert!(result_text(&cancelled).starts_with("Status: cancelled"));
    assert!(harness.faux.requests()[1].options.cancel.is_cancelled());
    assert!(registry.snapshot(&task).await.is_empty());
    eventually(|| registry.while_session_idle(&task, || Ok(())).is_ok()).await;
    assert_eq!(harness.faux.requests().len(), 2);
    assert!(!runtime.runs.is_running(&task));

    // The next send is a new turn in the same conversation, and status
    // reads what it did.
    harness.faux.push_message(vec![
        AssistantContent::text("Checking."),
        faux_tool_call("bash", json!({"command": "exit 3"})),
        faux_tool_call("write", json!({"path": "notes.md", "content": "parse.rs"})),
    ]);
    harness.faux.push_text("Found it in parse.rs.");
    let done = registry
        .send(
            direct_call(&harness, &task, "row-5").await,
            maple_send("Carry on", false),
        )
        .await;
    assert!(result_text(&done).starts_with("Status: completed"));
    let requests = harness.faux.requests();
    assert!(user_texts(&requests[2]).contains(&"Find the bug".to_string()));
    assert_eq!(last_user_text(&requests[2]), "Carry on");
    let status = registry
        .status(&direct_call(&harness, &task, "row-6").await, maple_1())
        .await;
    let text = result_text(&status);
    assert!(text.starts_with("Status: completed"), "{text}");
    assert!(text.contains("Files changed (1): notes.md"), "{text}");
    assert!(text.contains("Commands run: 1 (1 failed)"), "{text}");
    assert!(
        text.contains("<agent-response>\nFound it in parse.rs.\n</agent-response>"),
        "{text}"
    );
    let activity = activity_of(&status);
    assert_eq!(activity["turns"], 2);
    assert_eq!(activity["commands"][0]["exitCode"], 3);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_cancel_withdraws_a_background_subagents_card() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let classifier = harness.classifier.clone();
    harness.faux.push_fn(move |_| {
        classifier.set_hazard(Some("other_destructive"));
        faux_message(vec![faux_tool_call(
            "bash",
            json!({"command": "touch denied.txt"}),
        )])
    });
    let started = runtime
        .external_agents
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("Create a file", true),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: running"));
    let (request_id, prompt) = permission_card(&harness, &task, 0).await;
    assert_eq!(prompt.action, "touch denied.txt");
    let rows = runtime.external_agents.live_rows(&task).await;
    assert_eq!(rows[0].id, "row-1");
    assert_eq!(rows[0].live, Some(prompt.subagent.unwrap().row));

    let cancelled = runtime
        .external_agents
        .cancel_tool(&direct_call(&harness, &task, "row-2").await, maple_1())
        .await;
    assert!(result_text(&cancelled).starts_with("Status: cancelled"));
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
    eventually(|| {
        runtime
            .external_agents
            .while_session_idle(&task, || Ok(()))
            .is_ok()
    })
    .await;
    assert_eq!(harness.faux.requests().len(), 2);
    assert!(!runtime.runs.is_running(&task));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn active_concurrency_cap_is_shared_and_frees_slots_when_turns_end() {
    let fixtures = Fixtures::new("approve");
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    assert_eq!(registry.max_concurrent_agents(), 8);
    registry.set_max_concurrent_agents(3);

    // Sequential runs beyond the concurrency cap all succeed because finished
    // turns immediately free their slots.
    let mut call = direct_call(&harness, &task, "row-codex").await;
    call.login_path = Some(fixtures.search_path());
    let codex = registry.start(call, codex_start("Fix it", false)).await;
    assert!(result_text(&codex).starts_with("Status: completed"));
    for job in 1..=3 {
        harness.faux.push_text(&format!("Job {job} done."));
        let started = registry
            .start(
                direct_call(&harness, &task, &format!("row-{job}")).await,
                maple_start(&format!("Job {job}"), false),
            )
            .await;
        assert!(result_text(&started).starts_with("Status: completed"));
    }

    // Start 3 concurrent background Maple subagents to fill the active cap.
    let mut running_ids = Vec::new();
    for job in 4..=6 {
        harness.faux.push_hang();
        let started = registry
            .start(
                direct_call(&harness, &task, &format!("row-{job}")).await,
                maple_start(&format!("Hold {job}"), true),
            )
            .await
            .unwrap();
        let text = result_text(&Ok(started));
        assert!(text.starts_with("Status: running"), "{text}");
        let id = text
            .lines()
            .find_map(|line| line.strip_prefix("Agent ID: "))
            .unwrap()
            .to_string();
        running_ids.push(id);
    }
    let requests = harness.faux.requests().len();

    // A 4th concurrent Maple start is refused before model lookup.
    let refused = registry
        .start(
            direct_call(&harness, &task, "row-over-maple").await,
            AgentStartParams {
                model: Some("not-in-the-catalog".into()),
                ..maple_start("One too many", false)
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused, too_many_agents(3));

    // A 4th concurrent Codex start shares the same active cap.
    let mut call = direct_call(&harness, &task, "row-over-codex").await;
    call.login_path = Some(fixtures.search_path());
    let refused = registry
        .start(call, codex_start("One too many", false))
        .await
        .unwrap_err();
    assert_eq!(refused, too_many_agents(3));

    // Resuming an idle subagent with agent_send also respects the active cap.
    let refused = registry
        .send(
            direct_call(&harness, &task, "row-over-send").await,
            AgentSendParams {
                agent_id: "maple-2".into(),
                ..maple_send("Resume idle maple-2", false)
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused, too_many_agents(3));
    assert_eq!(harness.faux.requests().len(), requests);

    // Stopping one running subagent frees a slot so a new start succeeds.
    registry.cancel(&task, &running_ids[0]).await.unwrap();
    eventually(|| registry.admission.try_enter(&task, 3).is_some()).await;
    harness.faux.push_text("Ran after cancel.");
    let after_cancel = registry
        .start(
            direct_call(&harness, &task, "row-after-cancel").await,
            maple_start("After cancel", false),
        )
        .await;
    assert!(result_text(&after_cancel).starts_with("Status: completed"));

    // Clean up remaining hanging subagents.
    for id in &running_ids[1..] {
        registry.cancel(&task, id).await.unwrap();
    }
    eventually(|| registry.while_session_idle(&task, || Ok(())).is_ok()).await;
}

/// A loaded task whose Maple subagent works in the background, waiting on
/// its model.
async fn task_with_a_waiting_subagent(harness: &Harness) -> String {
    let task = maple_task(harness).await;
    load(harness, &task).await;
    harness.faux.push_hang();
    let started = harness
        .runtime()
        .await
        .external_agents
        .start(
            direct_call(harness, &task, "row-1").await,
            maple_start("A long job", true),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: running"));
    eventually(|| harness.faux.requests().len() == 2).await;
    task
}

/// The subagent's turn was stopped, nothing of the task's works any more,
/// and no run starts to report it.
async fn assert_ended_quietly(harness: &Harness, task: &str) {
    let runtime = harness.runtime().await;
    assert!(harness.faux.requests()[1].options.cancel.is_cancelled());
    assert!(runtime.external_agents.snapshot(task).await.is_empty());
    assert!(
        runtime
            .external_agents
            .while_session_idle(task, || Ok(()))
            .is_ok()
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(harness.faux.requests().len(), 2);
    assert!(!runtime.runs.is_running(task));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unloading_a_task_ends_its_subagents_without_a_report() {
    let harness = Harness::new().await;
    let task = task_with_a_waiting_subagent(&harness).await;
    harness.runtime().await.unload_task(&task).await.unwrap();
    assert_ended_quietly(&harness, &task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deleting_a_task_ends_its_subagents_without_a_report() {
    let harness = Harness::new().await;
    let task = task_with_a_waiting_subagent(&harness).await;
    harness.handle.delete_session(task.clone()).await.unwrap();
    assert_ended_quietly(&harness, &task).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_reports_an_interrupted_child_once_and_agent_send_continues_its_history() {
    let mut harness = Harness::new().await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    harness.faux.push_hang();
    let started = runtime
        .external_agents
        .send(
            direct_call(&harness, &task, "row-2").await,
            maple_send("Keep working", true),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: running"));
    eventually(|| harness.faux.requests().len() == 3).await;
    drop(runtime);

    harness.restart().await;
    harness.start().await;
    assert!(harness.faux.requests()[2].options.cancel.is_cancelled());

    harness.faux.push_tool_call(
        AGENT_STATUS_TOOL,
        json!({"provider": "maple", "agent_id": "maple-1"}),
    );
    harness.faux.push_tool_call(
        AGENT_SEND_TOOL,
        json!({"provider": "maple", "agent_id": "maple-1", "prompt": "Carry on"}),
    );
    harness.faux.push_text("I continued.");
    harness.faux.push_message(vec![start("A new job")]);
    harness.faux.push_text("New job done.");
    harness.faux.push_text("Both done.");
    let mut run = harness.send(&task, "How is the agent doing?").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    harness.faux.push_text("Fine.");
    let mut run = harness.send(&task, "And now?").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    let status = &tool_results(&requests[4])[0];
    assert!(status.starts_with("Status: cancelled"), "{status}");
    assert!(status.contains("agent_send continues it"), "{status}");
    let resumed = &requests[5];
    assert_eq!(last_user_text(resumed), "Carry on");
    assert!(
        user_texts(resumed)
            .iter()
            .any(|text| text == "Keep working")
    );
    assert!(user_texts(resumed).iter().any(|text| text == "Begin"));
    assert!(resumed.context.messages.iter().any(|message| matches!(
        message, Message::Assistant(reply) if reply.text() == "Started."
    )));
    assert!(
        tool_results(&requests[8])
            .last()
            .unwrap()
            .contains("Agent ID: maple-2\n")
    );
    let told: Vec<String> = user_texts(requests.last().unwrap())
        .into_iter()
        .filter(|text| text.starts_with("Maple stopped while these external agents"))
        .collect();
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].contains(r#"maple-1 (provider: "maple")"#));
    assert!(told[0].contains("agent_send with its provider and agent ID continues it"));
    let detail = harness.handle.load_session(task).await.unwrap();
    let notices = detail
        .timeline
        .iter()
        .filter(|item| {
            item.text.as_deref() == Some("Maple subagent maple-1 (glm-5-3) was interrupted.")
        })
        .count();
    assert_eq!(notices, 1);
}

#[tokio::test]
async fn an_unloaded_child_reopens_with_current_tool_settings() {
    let harness = Harness::new().await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    runtime.unload_task(&task).await.unwrap();
    harness
        .handle
        .set_tool_enabled(AgentSetToolEnabledRequest {
            id: "web".into(),
            enabled: false,
        })
        .await
        .unwrap();
    load(&harness, &task).await;
    harness.faux.push_text("I remember.");
    let sent = runtime
        .external_agents
        .send(
            direct_call(&harness, &task, "row-2").await,
            maple_send("Continue", false),
        )
        .await;
    assert!(result_text(&sent).starts_with("Status: completed"));
    let requests = harness.faux.requests();
    let child = requests.last().unwrap();
    assert!(user_texts(child).iter().any(|text| text == "Begin"));
    let tools = offered_tools(child);
    assert!(
        !tools
            .iter()
            .any(|tool| matches!(tool.as_str(), "web_search" | "open_url"))
    );
}

#[tokio::test]
async fn restoring_a_child_refuses_missing_deleted_and_foreign_task_ids() {
    use crate::agent::external_agents::records::{AGENT_RECORD_ENTRY, AgentRecord};

    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    let other = harness.create_task().await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let store = runtime.store.store();
    let account = runtime.store.account();
    let foreign = uuid::Uuid::new_v4().to_string();
    let deleted = uuid::Uuid::new_v4().to_string();
    let missing = uuid::Uuid::new_v4().to_string();
    store
        .create_child_task(account, &other, &foreign, "glm-5-3", 1)
        .unwrap();
    store
        .create_child_task(account, &task, &deleted, "glm-5-3", 1)
        .unwrap();
    store.discard_child_task(account, &task, &deleted).unwrap();

    let parent = runtime.loaded_session(&task).await.unwrap();
    for child_id in [foreign, deleted, missing, other] {
        let record = AgentRecord {
            task: "Wrong task".into(),
            cwd: harness.project.path().to_path_buf(),
            activity: ExternalAgentActivity {
                agent_id: "maple-1".into(),
                provider: "maple".into(),
                thread_id: Some(child_id),
                status: "completed".into(),
                ..Default::default()
            },
        };
        parent
            .extension_context()
            .append_entry(AGENT_RECORD_ENTRY, Some(json!(record)));
        let error = runtime
            .external_agents
            .status(&direct_call(&harness, &task, "row-1").await, maple_1())
            .await
            .unwrap_err();
        assert!(error.contains("has no available saved session"), "{error}");
    }
    assert_eq!(harness.faux.requests().len(), 1);
}

/// The names of the tools a request offered the model.
pub(super) fn offered_tools(request: &FauxRequest) -> Vec<String> {
    pi_ai::transcript::current_tools(&request.context.messages)
        .iter()
        .map(|tool| tool.name.clone())
        .collect()
}

#[tokio::test]
async fn a_turn_stopped_before_its_prompt_begins_never_starts_it() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let parent = runtime.subagent_parent(&task).await.unwrap();
    let model = parent.session.model().unwrap();
    let child_id = uuid::Uuid::new_v4().to_string();
    runtime
        .store
        .store()
        .create_child_task(
            runtime.store.account(),
            &task,
            &child_id,
            &model.id,
            pi_ai::now_ms(),
        )
        .unwrap();
    let child = runtime
        .subagent_session(
            &direct_call(&harness, &task, "row-1").await,
            &parent,
            &child_id,
            harness.project.path(),
            Some((model, parent.session.thinking_level())),
            SubagentApprovalTarget::default(),
            SubagentContext::root(&task, 1)
                .child("maple-1".into(), SubagentApprovalTarget::default()),
        )
        .await
        .unwrap();
    let stop = CancellationToken::new();
    stop.cancel();

    let ended = run_prompt(child.session, "Never sent".into(), stop, None).await;
    assert!(matches!(ended, Ended::Stopped));
    assert_eq!(harness.faux.requests().len(), 1);
}

#[tokio::test]
async fn a_finished_turn_never_reopens_a_closed_task_to_report() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    runtime.unload_task(&task).await.unwrap();
    // The turn ended as its task closed, before the subagent itself was
    // ended.
    let info = AgentInfo {
        entry: catalog::entry("maple").unwrap(),
        provider: "maple".into(),
        agent_id: "maple-1".into(),
        session_id: task.clone(),
        root_task_id: task.clone(),
        depth: 1,
        lineage: vec!["maple-1".into()],
        task: "A long job".into(),
        cwd: harness.project.path().to_path_buf(),
        started: Instant::now(),
        cancel: CancellationToken::new(),
        host: runtime.external_agents.host.clone(),
    };
    let activity = ExternalAgentActivity {
        provider: "maple".into(),
        agent_id: "maple-1".into(),
        status: "completed".into(),
        text: "Done.".into(),
        ..Default::default()
    };

    let working = runtime.external_agents.admission.enter(&task);
    let full_text = Arc::new(activity.text.clone());
    report(
        &info,
        activity,
        full_text,
        "row-1".into(),
        TurnOutcome::Completed,
        working,
    )
    .await;
    assert!(runtime.loaded_session(&task).await.is_none());
    assert!(!runtime.runs.is_running(&task));
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    assert!(
        !detail
            .timeline
            .iter()
            .any(|item| item.text.as_deref() == Some("Maple subagent maple-1 (Maple) finished."))
    );
    assert_eq!(harness.faux.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_send_naming_a_model_while_a_turn_runs_is_refused_before_the_catalog() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .serve_catalog(json!({"object": "list", "data": [{"id": "child-model"}]}))
        .await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    harness.faux.push_hang();
    let started = registry
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("A long job", true),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: running"));
    eventually(|| harness.faux.requests().len() == 2).await;
    // Every catalog lookup from here waits until the test lets it through.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    runtime.api.set_test_catalog_gate(Arc::clone(&gate));

    let send = registry.send(
        direct_call(&harness, &task, "row-2").await,
        AgentSendParams {
            model: Some("child-model".into()),
            ..maple_send("Also check the tests", false)
        },
    );
    let refused = tokio::time::timeout(Duration::from_secs(5), send)
        .await
        .expect("refused without waiting on the catalog")
        .unwrap_err();
    assert_eq!(refused, machine::busy_message("maple-1"));

    // Once the turn is over and the catalog answers, nothing runs late.
    registry.cancel(&task, "maple-1").await.unwrap();
    eventually(|| registry.while_session_idle(&task, || Ok(())).is_ok()).await;
    gate.add_permits(10);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(harness.faux.requests().len(), 2);
    assert!(!runtime.runs.is_running(&task));
}

#[tokio::test]
async fn a_blocking_caller_hears_its_own_turn_even_after_another_starts() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    harness.faux.push_text("Started.");
    let started = registry
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("Begin", false),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: completed"));

    // The first caller sends its turn and is not polled again until a
    // second turn has started.
    harness.faux.push_text("First answer.");
    let call = direct_call(&harness, &task, "row-2").await;
    let mut first = Box::pin(registry.send(call, maple_send("First", false)));
    assert!(futures_util::FutureExt::now_or_never(&mut first).is_none());
    eventually(|| {
        activity_rows(&harness)
            .last()
            .is_some_and(|row| row.turns == 2 && row.status == "completed")
    })
    .await;
    harness.faux.push_hang();
    let second = registry
        .send(
            direct_call(&harness, &task, "row-3").await,
            maple_send("Second", true),
        )
        .await;
    assert!(result_text(&second).starts_with("Status: running"));

    let first = first.await;
    let text = result_text(&first);
    assert!(text.starts_with("Status: completed"), "{text}");
    assert!(
        text.contains("<agent-response>\nFirst answer.\n</agent-response>"),
        "{text}"
    );
    registry.shutdown_all(WAIT).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_a_tool_off_reaches_a_working_subagent_and_its_next_turn() {
    // Streamed slowly, so Settings changes while the first reply streams.
    let harness =
        Harness::with_faux(FauxProvider::new().with_chunk_delay(Duration::from_millis(10))).await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    harness.faux.push_message(vec![
        AssistantContent::text("Looking around. ".repeat(20)),
        faux_tool_call("bash", json!({"command": "exit 0"})),
    ]);
    harness.faux.push_text("Done looking.");
    harness.faux.push_text("Noted.");
    let started = runtime
        .external_agents
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("Look around", true),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: running"));
    eventually(|| harness.faux.requests().len() == 2).await;
    harness
        .handle
        .set_tool_enabled(AgentSetToolEnabledRequest {
            id: "web".into(),
            enabled: false,
        })
        .await
        .unwrap();

    // The turn's next request no longer offers the web tools.
    eventually(|| harness.faux.requests().len() == 3).await;
    let requests = harness.faux.requests();
    let before = offered_tools(&requests[1]);
    assert!(before.contains(&"web_search".to_string()), "{before:?}");
    let after = offered_tools(&requests[2]);
    assert!(!after.contains(&"web_search".to_string()), "{after:?}");
    assert!(!after.contains(&"open_url".to_string()), "{after:?}");
    assert!(after.contains(&"read".to_string()), "{after:?}");

    // Nor does its next turn, which keeps the conversation.
    eventually(|| harness.faux.requests().len() == 4).await;
    eventually(|| !runtime.runs.is_running(&task)).await;
    harness.faux.push_text("Again.");
    let again = runtime
        .external_agents
        .send(
            direct_call(&harness, &task, "row-2").await,
            maple_send("Look again", false),
        )
        .await;
    assert!(result_text(&again).starts_with("Status: completed"));
    let request = harness.faux.requests().pop().unwrap();
    assert!(user_texts(&request).contains(&"Look around".to_string()));
    assert!(!offered_tools(&request).contains(&"web_search".to_string()));
}

/// Poll `future` once, which is enough to queue what it asks of an owner or
/// a lock, and say whether it is still waiting.
fn pending<F: std::future::Future + Unpin>(future: &mut F) -> bool {
    futures_util::FutureExt::now_or_never(future).is_none()
}

/// Let the owner tasks run until they wait on something.
async fn let_owners_run() {
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wake_up_dropped_while_it_waits_for_its_task_leaves_the_task_free() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let held = runtime.hold_loaded_sessions_for_test().await;
    let waking = tokio::spawn({
        let runtime = Arc::clone(&runtime);
        let task = task.clone();
        async move {
            runtime
                .deliver_hidden(&task, BACKGROUND_RESULT_MESSAGE, "A result.".into())
                .await
        }
    });
    // Its run is registered, and it waits for the task.
    eventually(|| runtime.runs.is_running(&task)).await;
    waking.abort();
    assert!(waking.await.unwrap_err().is_cancelled());
    drop(held);

    assert!(!runtime.runs.is_running(&task));
    harness.faux.push_text("Still here.");
    let mut run = harness.send(&task, "Are you there?").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
}

#[tokio::test]
async fn an_unload_that_starts_during_a_report_takes_nothing_more_from_it() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let info = AgentInfo {
        entry: catalog::entry("maple").unwrap(),
        provider: "maple".into(),
        agent_id: "maple-1".into(),
        session_id: task.clone(),
        root_task_id: task.clone(),
        depth: 1,
        lineage: vec!["maple-1".into()],
        task: "A long job".into(),
        cwd: harness.project.path().to_path_buf(),
        started: Instant::now(),
        cancel: CancellationToken::new(),
        host: runtime.external_agents.host.clone(),
    };
    let activity = ExternalAgentActivity {
        provider: "maple".into(),
        agent_id: "maple-1".into(),
        status: "completed".into(),
        text: "Done.".into(),
        ..Default::default()
    };

    // The report waits for the task first, and the unload's mark second.
    let held = runtime.hold_loaded_sessions_for_test().await;
    let working = runtime.external_agents.admission.enter(&task);
    let full_text = Arc::new(activity.text.clone());
    let mut reporting = Box::pin(report(
        &info,
        activity,
        full_text,
        "row-1".into(),
        TurnOutcome::Completed,
        working,
    ));
    assert!(pending(&mut reporting));
    let mut marking = Box::pin(runtime.mark_unloading(&task));
    assert!(pending(&mut marking));
    drop(held);
    let ((), unloading) = tokio::join!(reporting, marking);

    // The result entry and notice went in before the unload began; the
    // undelivered result's fallback, after it, did not.
    assert!(!runtime.runs.is_running(&task));
    drop(unloading);
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    let shown = |text: &str| {
        detail
            .timeline
            .iter()
            .any(|item| item.text.as_deref() == Some(text))
    };
    assert!(shown("Maple subagent maple-1 (Maple) finished."));
    assert!(!shown(
        "The task could not be resumed. Send a message to read the agent's result."
    ));
    assert_eq!(harness.faux.requests().len(), 1);
}

#[tokio::test]
async fn a_stop_that_comes_while_a_turn_is_set_up_keeps_its_prompt_from_starting() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    harness.faux.push_text("Started.");
    let started = registry
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("Begin", false),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: completed"));
    let call = direct_call(&harness, &task, "row-2").await;

    // The owner takes the turn and waits for the task to set it up, and
    // Stop comes meanwhile.
    let held = runtime.hold_loaded_sessions_for_test().await;
    let mut sending = Box::pin(registry.send(call, maple_send("Next", false)));
    assert!(pending(&mut sending));
    let_owners_run().await;
    let mut stopping = Box::pin(registry.cancel(&task, "maple-1"));
    assert!(pending(&mut stopping));
    drop(held);
    let (sent, stopped) = tokio::join!(sending, stopping);

    assert!(result_text(&sent).starts_with("Status: cancelled"));
    assert_eq!(stopped.unwrap().status, "cancelled");
    assert_eq!(harness.faux.requests().len(), 2);
}

#[tokio::test]
async fn a_turn_takes_tool_settings_saved_while_it_waited_to_be_set_up() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    harness.faux.push_text("Started.");
    let started = registry
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("Begin", false),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: completed"));
    assert!(offered_tools(&harness.faux.requests()[1]).contains(&"web_search".to_string()));
    let call = direct_call(&harness, &task, "row-2").await;

    // The owner takes the turn and waits for the task to set it up. Web is
    // saved off meanwhile, before its change reaches any session.
    let held = runtime.hold_loaded_sessions_for_test().await;
    harness.faux.push_text("Again.");
    let mut sending = Box::pin(registry.send(call, maple_send("Again", false)));
    assert!(pending(&mut sending));
    let_owners_run().await;
    let store = harness.handle.store().unwrap();
    store
        .store()
        .set_account_setting(
            store.account(),
            "agent.tools",
            &json!({"version": 1, "tools": {"web": false}}),
            1,
        )
        .unwrap();
    drop(held);

    let sent = sending.await;
    assert!(result_text(&sent).starts_with("Status: completed"));
    let offered = offered_tools(harness.faux.requests().last().unwrap());
    assert!(!offered.contains(&"web_search".to_string()), "{offered:?}");
    assert!(!offered.contains(&"open_url".to_string()), "{offered:?}");
}

#[tokio::test]
async fn a_follow_up_with_answers_is_refused_as_it_asked_no_question() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    harness.faux.push_text("Started.");
    let started = registry
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("Begin", false),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: completed"));

    let refused = registry
        .send(
            direct_call(&harness, &task, "row-2").await,
            AgentSendParams {
                answers: BTreeMap::from([("q1".to_string(), "Yes".to_string())]),
                ..maple_send("", false)
            },
        )
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        "This agent has no open question. Send instructions in prompt instead of answers."
    );
    assert_eq!(harness.faux.requests().len(), 2);
}

/// A loaded task with an idle Maple subagent, `maple-1`, whose first turn
/// finished.
pub(super) async fn task_with_an_idle_subagent(harness: &Harness) -> String {
    let task = maple_task(harness).await;
    load(harness, &task).await;
    harness.faux.push_text("Started.");
    let started = harness
        .runtime()
        .await
        .external_agents
        .start(
            direct_call(harness, &task, "row-1").await,
            maple_start("Begin", false),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: completed"));
    task
}

/// Give `maple-1` a turn whose parent stops while the owner waits for the
/// task to set the turn up, and return what the call answered.
async fn send_stopped_during_setup(
    harness: &Harness,
    task: &str,
    background: bool,
) -> Result<AgentToolResult, String> {
    let runtime = harness.runtime().await;
    let call = direct_call(harness, task, "row-2").await;
    let parent_stop = call.cancel_token.clone();
    let held = runtime.hold_loaded_sessions_for_test().await;
    let mut sending = Box::pin(
        runtime
            .external_agents
            .send(call, maple_send("Next", background)),
    );
    assert!(pending(&mut sending));
    let_owners_run().await;
    parent_stop.cancel();
    drop(held);
    sending.await
}

#[tokio::test]
async fn a_parent_stop_while_a_blocking_turn_is_set_up_keeps_it_from_starting() {
    let harness = Harness::new().await;
    let task = task_with_an_idle_subagent(&harness).await;

    let sent = send_stopped_during_setup(&harness, &task, false).await;
    assert_eq!(sent.unwrap_err(), "Maple subagent start cancelled.");
    assert_eq!(harness.faux.requests().len(), 2);
    let runtime = harness.runtime().await;
    assert!(runtime.external_agents.snapshot(&task).await.is_empty());
    let status = runtime
        .external_agents
        .status(&direct_call(&harness, &task, "row-3").await, maple_1())
        .await;
    assert_eq!(activity_of(&status)["turns"], 1);
}

#[tokio::test]
async fn a_parent_stop_while_a_background_turn_is_set_up_keeps_it_from_starting() {
    let harness = Harness::new().await;
    let task = task_with_an_idle_subagent(&harness).await;

    let sent = send_stopped_during_setup(&harness, &task, true).await;
    assert_eq!(sent.unwrap_err(), "Maple subagent start cancelled.");
    let runtime = harness.runtime().await;
    assert!(runtime.external_agents.snapshot(&task).await.is_empty());
    assert!(
        runtime
            .external_agents
            .while_session_idle(&task, || Ok(()))
            .is_ok()
    );
    // Nothing runs on, and no report wakes the task later.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(harness.faux.requests().len(), 2);
    assert!(!runtime.runs.is_running(&task));
}

fn agent_ref(provider: &str, agent_id: &str) -> AgentRefParams {
    AgentRefParams {
        provider: provider.into(),
        agent_id: agent_id.into(),
    }
}

#[tokio::test]
async fn a_cli_provider_naming_a_maple_subagent_is_told_it_belongs_to_another() {
    const OTHER_PROVIDER: &str = "This agent belongs to a different provider.";
    let harness = Harness::new().await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    let call = direct_call(&harness, &task, "row-2").await;
    let status = registry.status(&call, agent_ref("codex", "maple-1")).await;
    assert_eq!(status.unwrap_err(), OTHER_PROVIDER);
    let cancelled = registry
        .cancel_tool(&call, agent_ref("codex", "maple-1"))
        .await;
    assert_eq!(cancelled.unwrap_err(), OTHER_PROVIDER);
    let unknown = registry.status(&call, agent_ref("codex", "maple-9")).await;
    assert!(
        unknown
            .unwrap_err()
            .starts_with("No external agent 'maple-9'")
    );

    // Once its task is unloaded, only the task's record knows it.
    runtime.unload_task(&task).await.unwrap();
    load(&harness, &task).await;
    let call = direct_call(&harness, &task, "row-3").await;
    let status = registry.status(&call, agent_ref("codex", "maple-1")).await;
    assert_eq!(status.unwrap_err(), OTHER_PROVIDER);
}

#[tokio::test]
async fn a_subagents_commands_name_its_task_and_its_spills_stay_with_its_history() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .handle
        .set_session_permission_mode(AgentSetSessionPermissionModeRequest {
            session_id: task.clone(),
            mode: AgentPermissionMode::FullAccess,
        })
        .await
        .unwrap();
    harness.faux.push_message(vec![start("Note the session")]);
    // More lines than the shell tool returns, so the rest spills to a file.
    harness.faux.push_tool_call(
        "bash",
        json!({"command": "printf '%s' \"$AGENT_SESSION_ID\" > session.txt; seq 1 3000"}),
    );
    harness.faux.push_text("Noted.");
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let session = std::fs::read_to_string(harness.project.path().join("session.txt")).unwrap();
    assert_eq!(session, task);
    let runtime = harness.runtime().await;
    let child_id = runtime
        .loaded_session(&task)
        .await
        .unwrap()
        .with_session(crate::agent::external_agents::records::latest)
        .into_iter()
        .find_map(|record| record.activity.thread_id)
        .unwrap();
    let child_spills = crate::store::spill::SpillRoot::new(runtime.store.store().paths())
        .unwrap()
        .output_dir(&child_id)
        .unwrap();
    let output = tool_results(&harness.faux.requests()[2]).pop().unwrap();
    let (_, full) = output.rsplit_once("Full output: ").unwrap();
    let full = std::path::Path::new(full.trim_end_matches(']'));
    assert!(full.starts_with(&child_spills), "{}", full.display());
    assert!(full.is_file());
}

#[tokio::test]
async fn a_subagent_saved_by_a_retry_after_a_failed_unload_takes_its_next_turn() {
    let harness = Harness::new().await;
    let task = task_with_an_idle_subagent(&harness).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;
    let store = runtime.store.store();
    // Its next turn cannot be saved, so unloading the task fails.
    store
        .execute_batch_for_test(
            "CREATE TEMP TRIGGER fail_entries BEFORE INSERT ON entries
             BEGIN SELECT RAISE(ABORT,'fixture'); END;",
        )
        .unwrap();
    harness.faux.push_text("I will remember plum.");
    let sent = registry
        .send(
            direct_call(&harness, &task, "row-2").await,
            maple_send("Remember the word plum.", false),
        )
        .await;
    // The turn answers, but reports that its history was not saved.
    let text = result_text(&sent);
    assert!(text.contains("Failed to save Agent history"), "{text}");
    assert!(text.contains("I will remember plum."), "{text}");
    assert!(runtime.unload_task(&task).await.is_err());

    // Retry Saving succeeds, and the subagent opens again from what it saved.
    store
        .execute_batch_for_test("DROP TRIGGER fail_entries")
        .unwrap();
    runtime.flush_loaded_sessions().await.unwrap();
    harness.faux.push_text("The word was plum.");
    let sent = registry
        .send(
            direct_call(&harness, &task, "row-3").await,
            maple_send("Which word?", false),
        )
        .await;
    let text = result_text(&sent);
    assert!(text.contains("The word was plum."), "{text}");
    let history =
        serde_json::to_string(&harness.faux.requests().pop().unwrap().context.messages).unwrap();
    assert!(history.contains("Remember the word plum."), "{history}");
}

#[tokio::test]
async fn list_agent_providers_lists_selectable_maple_models_and_current_model() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {
                    "id": "deepseek-uncensored",
                    "short_name": "DeepSeek Uncensored",
                    "display_name": "DeepSeek Uncensored",
                    "reasoning": {
                        "mandatory": false,
                        "supported_efforts": ["low", "medium", "high"]
                    }
                },
                {
                    "id": "glm-4-5-flash",
                    "short_name": "GLM Flash",
                    "display_name": "GLM 4.5 Flash"
                },
                {
                    "id": "disabled-model",
                    "display_name": "Disabled",
                    "enabled": false
                },
                {
                    "id": "old-model",
                    "display_name": "Deprecated",
                    "deprecated": true
                },
                {
                    "id": "chat-only-model",
                    "display_name": "Chat Only",
                    "available_in_agent": false
                },
                {
                    "id": "whisper-large",
                    "display_name": "Whisper"
                }
            ]
        }))
        .await;
    harness
        .faux
        .push_tool_call(LIST_AGENT_PROVIDERS_TOOL, json!({}));
    harness.faux.push_text("Listed.");
    let mut run = harness.send(&task, "List providers").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let result = tool_results(&harness.faux.requests()[1]).pop().unwrap();
    assert!(result.contains("Available Maple models:"), "{result}");
    assert!(
        result.contains("use your current model (glm-5-3)"),
        "{result}"
    );
    assert!(
        result.contains(
            "  - deepseek-uncensored (DeepSeek Uncensored) [effort: off, low, medium, high]"
        ),
        "{result}"
    );
    assert!(
        result.contains("  - glm-4-5-flash (GLM Flash / GLM 4.5 Flash)"),
        "{result}"
    );
    for hidden in [
        "disabled-model",
        "old-model",
        "chat-only-model",
        "whisper-large",
    ] {
        assert!(!result.contains(hidden), "{hidden} leaked into {result}");
    }
}

#[tokio::test]
async fn list_agent_providers_falls_back_when_the_maple_catalog_is_unavailable() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .faux
        .push_tool_call(LIST_AGENT_PROVIDERS_TOOL, json!({}));
    harness.faux.push_text("Listed.");
    let mut run = harness.send(&task, "List providers").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let result = tool_results(&harness.faux.requests()[1]).pop().unwrap();
    assert!(result.contains("- maple: Maple, built in."), "{result}");
    assert!(
        result.contains("use your current model (glm-5-3)"),
        "{result}"
    );
    assert!(!result.contains("Available Maple models:"), "{result}");
}

#[tokio::test]
async fn list_agent_models_returns_selectable_maple_models_and_efforts() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {
                    "id": "glm-5-3",
                    "short_name": "GLM 5.3",
                    "display_name": "GLM 5.3",
                    "reasoning": {
                        "mandatory": false,
                        "supported_efforts": ["low", "medium", "high"]
                    }
                },
                {
                    "id": "glm-4-5-flash",
                    "short_name": "GLM Flash",
                    "display_name": "GLM 4.5 Flash"
                },
                {
                    "id": "disabled-model",
                    "display_name": "Disabled",
                    "enabled": false
                }
            ]
        }))
        .await;
    harness
        .faux
        .push_tool_call(LIST_AGENT_MODELS_TOOL, json!({ "provider": "maple" }));
    harness.faux.push_text("Listed models.");
    let mut run = harness.send(&task, "List Maple models").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let result = tool_results(&harness.faux.requests()[1]).pop().unwrap();
    assert!(
        result.contains("Models offered by Maple (maple):"),
        "{result}"
    );
    assert!(
        result.contains("- glm-5-3 (GLM 5.3, default) — effort: off, low, medium (default), high"),
        "{result}"
    );
    assert!(
        result.contains("- glm-4-5-flash (GLM Flash / GLM 4.5 Flash)\n"),
        "{result}"
    );
    assert!(!result.contains("disabled-model"), "{result}");
}

#[tokio::test]
async fn unselectable_maple_model_is_refused_with_selectable_alternatives() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {
                    "id": "glm-4-5-flash",
                    "short_name": "GLM Flash",
                    "display_name": "GLM 4.5 Flash"
                },
                {
                    "id": "chat-only-model",
                    "display_name": "Chat Only",
                    "available_in_agent": false
                }
            ]
        }))
        .await;
    harness.faux.push_tool_call(
        AGENT_START_TOOL,
        json!({
            "provider": "maple",
            "prompt": "Never sent",
            "model": "chat-only-model"
        }),
    );
    harness.faux.push_text("Parent reply.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let result = tool_results(&harness.faux.requests()[1]).pop().unwrap();
    assert!(
        result.contains(
            "Unknown Maple model 'chat-only-model'. Available Maple models: glm-4-5-flash (GLM Flash / GLM 4.5 Flash)"
        ),
        "{result}"
    );
    assert!(activity_rows(&harness).is_empty());
}

#[tokio::test]
async fn stopping_the_parent_stops_background_maple_subagents_without_waking_it() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness.faux.push_message(vec![
        faux_tool_call(
            AGENT_START_TOOL,
            json!({"provider": "maple", "prompt": "Background one", "background": true}),
        ),
        faux_tool_call(
            AGENT_START_TOOL,
            json!({"provider": "maple", "prompt": "Background two", "background": true}),
        ),
        start("Foreground three"),
    ]);
    harness.faux.push_hang();
    harness.faux.push_hang();
    harness.faux.push_hang();
    let mut run = harness.send(&task, "Start three").await;
    eventually(|| harness.faux.requests().len() == 4).await;

    harness
        .handle
        .cancel_desktop_run(run.run_id.clone())
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Cancelled);
    eventually(|| {
        harness.faux.requests()[1..4]
            .iter()
            .all(|r| r.options.cancel.is_cancelled())
    })
    .await;
    // Give any background report task a moment to run and confirm no wake-up turn starts.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(harness.faux.requests().len(), 4);
    assert!(harness.handle.session_subagents(&task).await.is_empty());
}

#[tokio::test]
async fn stopping_a_background_maple_subagent_does_not_wake_an_idle_parent() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness.faux.push_message(vec![faux_tool_call(
        AGENT_START_TOOL,
        json!({"provider": "maple", "prompt": "Work in background", "background": true}),
    )]);
    harness.faux.push_hang();
    harness.faux.push_text("Started in background.");
    let mut run = harness.send(&task, "Delegate").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    eventually(|| harness.faux.requests().len() == 3).await;

    let agent_id = harness
        .handle
        .session_subagents(&task)
        .await
        .into_iter()
        .find_map(|row| row.external.map(|ext| ext.agent_id))
        .expect("background subagent running");
    harness
        .handle
        .cancel_external_agent(&task, &agent_id)
        .await
        .unwrap();
    // Wait for the cancellation report to settle; the idle parent must not start a run
    // or emit a misleading undelivered-result failure notice.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(harness.faux.requests().len(), 3);
    assert!(harness.handle.session_subagents(&task).await.is_empty());
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    assert!(!detail.timeline.iter().any(|item| {
        item.label
            .as_ref()
            .is_some_and(|label| label.kind == "external-undelivered")
    }));

    // The cancellation notice is delivered on the user's next prompt.
    harness.faux.push_text("Noted.");
    let mut follow_up = harness.send(&task, "What happened?").await;
    assert_eq!(finished(&mut follow_up).await, AgentRunTerminal::Completed);
    let context = serde_json::to_string(&harness.faux.requests()[3].context.messages).unwrap();
    assert!(context.contains("Status: cancelled"), "{context}");
}

#[tokio::test]
async fn parallel_starts_keep_call_order_ids_and_carry_catalog_model_labels() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {"id": "inkling-uncensored", "short_name": "Inkling Uncensored"},
                {"id": "deepseek-uncensored", "short_name": "DeepSeek Uncensored"},
                {"id": "glm-4-5-flash", "short_name": "GLM Flash"}
            ]
        }))
        .await;
    harness.faux.push_message(vec![
        faux_tool_call(
            AGENT_START_TOOL,
            json!({
                "provider": "maple",
                "model": "inkling-uncensored",
                "prompt": "Subagent 1 of 3",
                "background": true
            }),
        ),
        faux_tool_call(
            AGENT_START_TOOL,
            json!({
                "provider": "maple",
                "model": "deepseek-uncensored",
                "prompt": "Subagent 2 of 3",
                "background": true
            }),
        ),
        faux_tool_call(
            AGENT_START_TOOL,
            json!({
                "provider": "maple",
                "model": "glm-4-5-flash",
                "prompt": "Subagent 3 of 3",
                "background": true
            }),
        ),
    ]);
    // 1st and 3rd hang; 2nd completes quickly so we can verify its notice.
    harness.faux.push_hang();
    harness.faux.push_text("DeepSeek report ready.");
    harness.faux.push_hang();
    harness.faux.push_text("Launched all three.");
    harness.faux.push_text("Received DeepSeek report.");

    let mut run = harness.send(&task, "Delegate three models").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    // Every SubagentStarted event preserves call order and carries its catalog model label.
    eventually(|| {
        harness
            .recorder
            .events()
            .iter()
            .filter(|event| {
                matches!(
                    event,
                    AgentServiceEvent::Run {
                        event: AgentRunEvent::SubagentStarted { .. },
                        ..
                    }
                )
            })
            .count()
            == 3
    })
    .await;

    let mut started: Vec<(String, String, Option<String>)> = harness
        .recorder
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentServiceEvent::Run {
                event:
                    AgentRunEvent::SubagentStarted {
                        task,
                        external: Some(ext),
                        ..
                    },
                ..
            } => Some((ext.agent_id, task, ext.model)),
            _ => None,
        })
        .collect();
    started.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        started,
        vec![
            (
                "maple-1".into(),
                "Subagent 1 of 3".into(),
                Some("Inkling Uncensored".into())
            ),
            (
                "maple-2".into(),
                "Subagent 2 of 3".into(),
                Some("DeepSeek Uncensored".into())
            ),
            (
                "maple-3".into(),
                "Subagent 3 of 3".into(),
                Some("GLM Flash".into())
            ),
        ]
    );

    // Wait for the one that completed and check its Maple subagent notice.
    eventually(|| {
        harness.recorder.events().iter().any(|event| {
            matches!(
                event,
                AgentServiceEvent::TimelineItem { item, .. }
                    if item.label.as_ref().is_some_and(|label| label.kind == "subagent-completed")
            )
        })
    })
    .await;

    let notice = harness
        .recorder
        .events()
        .into_iter()
        .find_map(|event| match event {
            AgentServiceEvent::TimelineItem { item, .. }
                if item
                    .label
                    .as_ref()
                    .is_some_and(|label| label.kind == "subagent-completed") =>
            {
                Some(item)
            }
            _ => None,
        })
        .expect("subagent completion notice");
    let label = notice.label.as_ref().unwrap();
    assert_eq!(label.kind, "subagent-completed");
    let finished_id = label.name.as_deref().unwrap();
    let finished_model = label.detail.as_deref().unwrap();
    assert_eq!(
        notice.text.as_deref(),
        Some(format!("Maple subagent {finished_id} ({finished_model}) finished.").as_str())
    );

    // Remaining running subagents snapshot carries model labels and excludes the finished one.
    let mut remaining: Vec<(String, Option<String>)> = harness
        .handle
        .session_subagents(&task)
        .await
        .into_iter()
        .filter_map(|row| row.external.map(|ext| (ext.agent_id, ext.model)))
        .collect();
    remaining.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(remaining.len(), 2, "{remaining:?}");
    assert!(!remaining.iter().any(|(id, _)| id == finished_id));
    for (_, model) in &remaining {
        assert!(model.is_some());
    }

    // Stop the remaining two cleanly.
    for (id, _) in remaining {
        harness
            .handle
            .cancel_external_agent(&task, &id)
            .await
            .unwrap();
    }
    assert!(harness.handle.session_subagents(&task).await.is_empty());
}

#[tokio::test]
async fn default_max_depth_1_keeps_subagents_from_spawning_children() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    let runtime = harness.runtime().await;
    assert_eq!(runtime.external_agents.max_subagent_depth(), 1);
    drop(runtime);

    harness.faux.push_message(vec![start("Inspect at depth 1")]);
    harness.faux.push_text("Inspected.");
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Delegate once").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    assert!(
        offered_tools(&requests[0])
            .iter()
            .any(|tool| tool == AGENT_START_TOOL)
    );
    assert!(
        !offered_tools(&requests[1])
            .iter()
            .any(|tool| tool == AGENT_START_TOOL),
        "depth-1 subagent must not be offered agent_start when max_depth == 1"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recursive_subagents_run_foreground_and_background_up_to_max_depth() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    load(&harness, &task).await;
    harness
        .runtime()
        .await
        .external_agents
        .set_max_subagent_depth(3);

    // Foreground chain: depth 0 -> depth 1 (maple-1) -> depth 2 (maple-2) -> depth 3 (maple-3).
    harness.faux.push_message(vec![start("Coordinate depth 1")]);
    harness.faux.push_message(vec![start("Coordinate depth 2")]);
    harness
        .faux
        .push_message(vec![start("Leaf work at depth 3")]);
    harness.faux.push_text("Leaf result from depth 3.");
    harness.faux.push_text("Depth 2 rolled up depth 3.");
    harness.faux.push_text("Depth 1 rolled up depth 2.");
    harness.faux.push_text("Root complete.");

    let start_idx = harness.faux.requests().len();
    let mut run = harness.send(&task, "Run 3 levels deep").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let all_requests = harness.faux.requests();
    let requests = &all_requests[start_idx..];
    // Depth 1 (req 1) and depth 2 (req 2) receive agent_start; depth 3 (req 3) is at max_depth=3 so it does not.
    assert!(
        offered_tools(&requests[1])
            .iter()
            .any(|tool| tool == AGENT_START_TOOL)
    );
    assert!(
        offered_tools(&requests[2])
            .iter()
            .any(|tool| tool == AGENT_START_TOOL)
    );
    assert!(
        !offered_tools(&requests[3])
            .iter()
            .any(|tool| tool == AGENT_START_TOOL),
        "depth-3 leaf must not receive agent_start when max_depth == 3"
    );
    // Depth 2 saw depth 3's result; depth 1 saw depth 2's; root saw depth 1's.
    assert!(
        tool_results(&requests[4])
            .iter()
            .any(|text| text.contains("Leaf result from depth 3.")),
        "{:?}",
        tool_results(&requests[4])
    );
    assert!(
        tool_results(&requests[5])
            .iter()
            .any(|text| text.contains("Depth 2 rolled up depth 3.")),
        "{:?}",
        tool_results(&requests[5])
    );
    assert!(
        tool_results(&requests[6])
            .iter()
            .any(|text| text.contains("Depth 1 rolled up depth 2.")),
        "{:?}",
        tool_results(&requests[6])
    );

    // Every depth emits SubagentStarted cards keyed by its lineage path so
    // nested background work stays visible and stoppable in the Subagents card.
    let started_ids: Vec<String> = harness
        .recorder
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentServiceEvent::Run {
                event: AgentRunEvent::SubagentStarted { external, .. },
                ..
            } => external.map(|ext| ext.agent_id),
            _ => None,
        })
        .collect();
    assert_eq!(
        started_ids,
        vec![
            "maple-1",
            "maple-1 › maple-2",
            "maple-1 › maple-2 › maple-3"
        ]
    );

    // Background depth-2 child waking an idle depth-1 parent:
    // Depth-0 starts depth-1 in background; depth-1 starts depth-2 in background and finishes;
    // when depth-2 finishes, depth-1 wakes up automatically, synthesizes, and reports up to depth-0.
    let hold = harness.project.path().join("hold-depth-2");
    std::fs::write(&hold, b"wait").unwrap();
    let hold_cmd = format!(
        "while [ -e '{}' ]; do sleep 0.02; done; echo depth2-unblocked",
        hold.display()
    );
    for _ in 0..9 {
        let hold_cmd = hold_cmd.clone();
        harness.faux.push_fn(move |request| {
            let users = user_texts(request);
            let results = tool_results(request);
            if users
                .iter()
                .any(|text| text.contains("Depth-1 synthesized background depth-2 finding."))
            {
                return faux_message(vec![AssistantContent::text(
                    "Root received final synthesis.",
                )]);
            }
            if users
                .iter()
                .any(|text| text.contains("Background depth-2 finding."))
            {
                return faux_message(vec![AssistantContent::text(
                    "Depth-1 synthesized background depth-2 finding.",
                )]);
            }
            if users
                .iter()
                .any(|text| text.contains("Depth-1 waiting for bg depth-2."))
            {
                return faux_message(vec![AssistantContent::text(
                    "Root noted depth-1 initial reply.",
                )]);
            }
            if results.iter().any(|text| text.contains("depth2-unblocked")) {
                return faux_message(vec![AssistantContent::text("Background depth-2 finding.")]);
            }
            if last_user_text(request) == "Bg depth-2 job" {
                return faux_message(vec![faux_tool_call("bash", json!({"command": hold_cmd}))]);
            }
            if last_user_text(request) == "Start bg depth-1" {
                if results
                    .iter()
                    .any(|text| text.starts_with("Status: running"))
                {
                    return faux_message(vec![AssistantContent::text(
                        "Depth-1 waiting for bg depth-2.",
                    )]);
                }
                return faux_message(vec![faux_tool_call(
                    AGENT_START_TOOL,
                    json!({"provider": "maple", "prompt": "Bg depth-2 job", "background": true}),
                )]);
            }
            if last_user_text(request) == "Run bg recursive" {
                if results
                    .iter()
                    .any(|text| text.starts_with("Status: running"))
                {
                    return faux_message(vec![AssistantContent::text("Root started bg depth-1.")]);
                }
                return faux_message(vec![faux_tool_call(
                    AGENT_START_TOOL,
                    json!({"provider": "maple", "prompt": "Start bg depth-1", "background": true}),
                )]);
            }
            faux_message(vec![AssistantContent::text("Fallback.")])
        });
    }

    let before = harness.faux.requests().len();
    let mut run = harness.send(&task, "Run bg recursive").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    // Wait until depth-2 has started its bash command and depth-1 has finished its initial turn.
    eventually(|| {
        let requests = harness.faux.requests();
        requests
            .iter()
            .skip(before)
            .any(|req| last_user_text(req) == "Bg depth-2 job")
            && requests.iter().skip(before).any(|req| {
                user_texts(req)
                    .iter()
                    .any(|text| text.contains("Depth-1 waiting for bg depth-2."))
            })
    })
    .await;
    let runtime = harness.runtime().await;
    // Depth-2 stays surfaced in snapshot() and store_activity() even after depth-1 goes idle.
    let active_snapshot = runtime.external_agents.snapshot(&task).await;
    assert!(
        active_snapshot.iter().any(|row| {
            row.external
                .as_ref()
                .is_some_and(|ext| ext.agent_id.contains(" › "))
        }),
        "expected depth-2 row in snapshot while depth-1 is idle: {active_snapshot:?}"
    );
    assert!(
        runtime.store_activity().await.1 >= 1,
        "store_activity must count running depth-2 background subagents"
    );
    std::fs::remove_file(&hold).unwrap();
    eventually(|| {
        harness.faux.requests().iter().skip(before).any(|req| {
            user_texts(req)
                .iter()
                .any(|text| text.contains("Depth-1 synthesized background depth-2 finding."))
        })
    })
    .await;
    eventually(|| {
        !runtime.runs.is_running(&task)
            && runtime
                .external_agents
                .while_session_idle(&task, || Ok(()))
                .is_ok()
    })
    .await;
    // Background follow-up reused depth-1's existing tool row (no orphan titleless turn rows).
    let orphan_rows: Vec<String> = harness
        .recorder
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentServiceEvent::TimelineItem { item, .. }
                if item.id.starts_with("external-maple-") && item.id.contains("-turn-") =>
            {
                Some(item.id)
            }
            _ => None,
        })
        .collect();
    assert!(
        orphan_rows.is_empty(),
        "background follow-up must not emit orphan turn rows: {orphan_rows:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn depth_2_approval_card_anchors_to_depth_1_row_with_breadcrumb_and_stop_cascades_bottom_up()
{
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .handle
        .set_session_permission_mode(AgentSetSessionPermissionModeRequest {
            session_id: task.clone(),
            mode: AgentPermissionMode::ReadOnly,
        })
        .await
        .unwrap();
    load(&harness, &task).await;
    harness
        .runtime()
        .await
        .external_agents
        .set_max_subagent_depth(2);

    // Depth-0 starts depth-1, depth-1 starts depth-2, depth-2 runs a command that asks for approval.
    let classifier = harness.classifier.clone();
    harness.faux.push_message(vec![start("Depth-1 manager")]);
    harness.faux.push_message(vec![start("Depth-2 worker")]);
    harness.faux.push_fn(move |_| {
        classifier.set_hazard(Some("other_destructive"));
        faux_message(vec![faux_tool_call(
            "bash",
            json!({"command": "touch nested-denied.txt"}),
        )])
    });
    harness.faux.push_text("Should stop before this.");

    let mut run = harness.send(&task, "Run nested approval").await;

    let (request_id, prompt) = permission_card(&harness, &task, 0).await;
    assert_eq!(prompt.tool, "bash");
    assert_eq!(prompt.action, "touch nested-denied.txt");
    let target = prompt
        .subagent
        .expect("nested approval must carry subagent target");
    assert_eq!(target.name, "glm-5-3 (maple-1 › maple-2)");

    // Anchored to the visible depth-1 row, and depth-1's live activity reflects the pending approval.
    let runtime = harness.runtime().await;
    let live = runtime.external_agents.live_rows(&task).await;
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].live.as_ref(), Some(&target.row));
    let snapshot = runtime.external_agents.snapshot(&task).await;
    assert_eq!(snapshot.len(), 2);
    assert!(
        snapshot.iter().all(|row| {
            row.activity.as_deref() == Some("Waiting for you to approve touch nested-denied.txt")
        }),
        "{snapshot:?}"
    );

    // Stopping depth-1 stops depth-2 bottom-up, withdraws the approval card, and frees admission.
    harness
        .handle
        .cancel_external_agent(&task, "maple-1")
        .await
        .unwrap();
    assert!(
        !harness
            .service
            .answer_question(&request_id, DENY.into())
            .await,
        "stopping maple-1 must withdraw maple-2's pending approval card"
    );
    harness.faux.push_text("Handled stop.");
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    eventually(|| {
        runtime
            .external_agents
            .while_session_idle(&task, || Ok(()))
            .is_ok()
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_maple_subagent_output_spills_full_text_to_disk() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    std::fs::write(harness.project.path().join("notes.txt"), "subagent note").unwrap();

    // > 52 KiB (exceeds TOOL_OUTPUT_MAX_BYTES and the old 4,000-char cut) with
    // a unique middle marker to verify Maple subagent outputs spill to disk
    // while keeping full text in the spill file and transcript row.
    let pad = "n".repeat(32 * 1024);
    let huge_reply =
        format!("START_NATIVE_MARKER\n{pad}\nMIDDLE_NATIVE_MARKER_42\n{pad}\nEND_NATIVE_MARKER");

    harness
        .faux
        .push_message(vec![start("Write a long report")]);
    harness
        .faux
        .push_tool_call("read", json!({"path": "notes.txt"}));
    harness.faux.push_text(&huge_reply);
    harness.faux.push_text("Got the report.");

    let mut run = harness.send(&task, "Delegate report").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    let parent_result = &tool_results(requests.last().unwrap())[0];
    assert!(
        parent_result.contains("Other tools used: read (1)"),
        "{parent_result}"
    );
    assert!(
        parent_result.contains("START_NATIVE_MARKER"),
        "{parent_result}"
    );
    assert!(
        parent_result.contains("END_NATIVE_MARKER"),
        "{parent_result}"
    );
    assert!(
        !parent_result.contains("MIDDLE_NATIVE_MARKER_42"),
        "middle should be omitted from inline preview"
    );
    let path_marker = "[Full output: ";
    let saved_path = parent_result
        .split(path_marker)
        .nth(1)
        .and_then(|rest| rest.split(" (read it").next())
        .expect("oversized Maple subagent result must spill to disk");
    let spilled = std::fs::read_to_string(saved_path).expect("spilled file must exist");
    assert!(
        spilled.contains("MIDDLE_NATIVE_MARKER_42"),
        "spilled file must contain the original un-truncated middle text"
    );
    assert!(spilled.len() > huge_reply.len());

    // Persisted transcript row preserves the full response and tool counts.
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    let row_activity = detail
        .timeline
        .iter()
        .find_map(|item| {
            item.output
                .as_ref()?
                .get("structuredContent")?
                .get(ACTIVITY_KEY)
                .and_then(|v| serde_json::from_value::<ExternalAgentActivity>(v.clone()).ok())
        })
        .expect("persisted subagent activity row");
    assert!(row_activity.text.contains("MIDDLE_NATIVE_MARKER_42"));
    assert_eq!(row_activity.tool_counts.get("read"), Some(&1));
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn depth_two_background_approval_succeeds_after_depth_one_finishes_and_clears_label() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    let runtime = harness.runtime().await;
    runtime.external_agents.set_max_subagent_depth(2);

    // Depth-1 spawns a background depth-2 child that waits on a gate file,
    // then depth-1 finishes its turn while depth-2 is still running. Once
    // depth-1 is idle, depth-2 attempts a write in ReadOnly mode: the approval
    // card must still anchor to depth-1's row instead of failing Stopped, and
    // answering it must clear "Waiting for you to approve ..." back to "Working".
    let gate = harness.project.path().join("depth2-approval-gate");
    std::fs::write(&gate, b"hold").unwrap();
    let gate_cmd = format!(
        "while [ -e '{}' ]; do sleep 0.02; done; echo ready",
        gate.display()
    );
    let classifier = harness.classifier.clone();
    for _ in 0..10 {
        let gate_cmd = gate_cmd.clone();
        let classifier = classifier.clone();
        harness.faux.push_fn(move |request| {
            let users = user_texts(request);
            let results = tool_results(request);
            if users
                .iter()
                .any(|text| text.contains("Depth-1 rolled up approved depth-2."))
            {
                return faux_message(vec![AssistantContent::text("Root done.")]);
            }
            if users
                .iter()
                .any(|text| text.contains("Depth-2 finished after approval."))
            {
                return faux_message(vec![AssistantContent::text(
                    "Depth-1 rolled up approved depth-2.",
                )]);
            }
            if users
                .iter()
                .any(|text| text.contains("Depth-1 handed off to bg depth-2."))
            {
                return faux_message(vec![AssistantContent::text("Root noted handoff.")]);
            }
            if results.iter().any(|text| text.contains("depth2-touched")) {
                return faux_message(vec![AssistantContent::text(
                    "Depth-2 finished after approval.",
                )]);
            }
            if results.iter().any(|text| text.contains("ready")) {
                classifier.set_hazard(Some("other_destructive"));
                return faux_message(vec![faux_tool_call(
                    "bash",
                    json!({"command": "touch approved-depth2.txt && echo depth2-touched"}),
                )]);
            }
            if last_user_text(request) == "Depth-2 gated write" {
                return faux_message(vec![faux_tool_call("bash", json!({"command": gate_cmd}))]);
            }
            if last_user_text(request) == "Depth-1 launch bg" {
                if results
                    .iter()
                    .any(|text| text.starts_with("Status: running"))
                {
                    return faux_message(vec![AssistantContent::text(
                        "Depth-1 handed off to bg depth-2.",
                    )]);
                }
                return faux_message(vec![faux_tool_call(
                    AGENT_START_TOOL,
                    json!({"provider": "maple", "prompt": "Depth-2 gated write", "background": true}),
                )]);
            }
            if results
                .iter()
                .any(|text| text.starts_with("Status: running"))
            {
                return faux_message(vec![AssistantContent::text("Root launched depth-1.")]);
            }
            faux_message(vec![faux_tool_call(
                AGENT_START_TOOL,
                json!({"provider": "maple", "prompt": "Depth-1 launch bg", "background": true}),
            )])
        });
    }

    let mut run = harness.send(&task, "Start depth-2 approval test").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    // Wait until depth-1 is idle while depth-2 is still running.
    eventually(|| {
        harness.faux.requests().iter().any(|req| {
            user_texts(req)
                .iter()
                .any(|text| text.contains("Depth-1 handed off to bg depth-2."))
        })
    })
    .await;
    eventually(|| !runtime.runs.is_running(&task)).await;
    std::fs::remove_file(&gate).unwrap();

    let (request_id, prompt) = permission_card(&harness, &task, 0).await;
    let target = prompt
        .subagent
        .expect("depth-2 approval should carry target");
    assert!(
        target.name.contains("maple-1 › maple-2"),
        "expected lineage breadcrumb, got {}",
        target.name
    );
    // Approval activity label appeared on the depth-2 card before answering.
    eventually(|| {
        harness.recorder.events().iter().any(|event| {
            matches!(
                event,
                AgentServiceEvent::Run {
                    event: AgentRunEvent::SubagentActivity { tool, .. },
                    ..
                } if tool.contains("Waiting for you to approve")
            )
        })
    })
    .await;
    assert!(
        harness
            .service
            .answer_question(&request_id, "Allow once".into())
            .await
    );
    eventually(|| {
        !runtime.runs.is_running(&task)
            && runtime
                .external_agents
                .while_session_idle(&task, || Ok(()))
                .is_ok()
    })
    .await;
    assert!(harness.project.path().join("approved-depth2.txt").exists());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn depth_two_subagent_can_be_stopped_directly_by_lineage_path() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    let runtime = harness.runtime().await;
    runtime.external_agents.set_max_subagent_depth(2);

    let hold = harness.project.path().join("hold-stop-depth2");
    std::fs::write(&hold, b"wait").unwrap();
    let hold_cmd = format!(
        "while [ -e '{}' ]; do sleep 0.02; done; echo done",
        hold.display()
    );
    for _ in 0..8 {
        let hold_cmd = hold_cmd.clone();
        harness.faux.push_fn(move |request| {
            let users = user_texts(request);
            let results = tool_results(request);
            if users.iter().any(|text| text.contains("Depth-1 waiting.")) {
                return faux_message(vec![AssistantContent::text("Root noted.")]);
            }
            if last_user_text(request) == "Depth-2 sleeper" {
                return faux_message(vec![faux_tool_call("bash", json!({"command": hold_cmd}))]);
            }
            if last_user_text(request) == "Depth-1 starter" {
                if results
                    .iter()
                    .any(|text| text.starts_with("Status: running"))
                {
                    return faux_message(vec![AssistantContent::text("Depth-1 waiting.")]);
                }
                return faux_message(vec![faux_tool_call(
                    AGENT_START_TOOL,
                    json!({"provider": "maple", "prompt": "Depth-2 sleeper", "background": true}),
                )]);
            }
            if results
                .iter()
                .any(|text| text.starts_with("Status: running"))
            {
                return faux_message(vec![AssistantContent::text("Root started.")]);
            }
            faux_message(vec![faux_tool_call(
                AGENT_START_TOOL,
                json!({"provider": "maple", "prompt": "Depth-1 starter", "background": true}),
            )])
        });
    }

    let mut run = harness.send(&task, "Start stoppable depth-2").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    eventually(|| {
        harness
            .faux
            .requests()
            .iter()
            .any(|req| last_user_text(req) == "Depth-2 sleeper")
    })
    .await;
    let snapshot = runtime.external_agents.snapshot(&task).await;
    let depth2_id = snapshot
        .iter()
        .find_map(|row| {
            row.external
                .as_ref()
                .map(|ext| ext.agent_id.clone())
                .filter(|id| id.contains(" › "))
        })
        .expect("depth-2 lineage id in snapshot");
    let stopped = runtime
        .external_agents
        .cancel(&task, &depth2_id)
        .await
        .expect("cancel by lineage path should stop depth-2");
    assert_eq!(stopped.status, "cancelled");
    let _ = std::fs::remove_file(&hold);
    eventually(|| {
        !runtime.runs.is_running(&task)
            && runtime
                .external_agents
                .while_session_idle(&task, || Ok(()))
                .is_ok()
    })
    .await;
}

#[tokio::test]
async fn list_agent_providers_and_agent_start_reflect_recursive_max_depth() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    runtime.external_agents.set_max_subagent_depth(2);
    let task = maple_task(&harness).await;

    harness
        .faux
        .push_tool_call(LIST_AGENT_PROVIDERS_TOOL, json!({}));
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Check recursive providers").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    let start_desc = pi_ai::transcript::current_tools(&requests[0].context.messages)
        .into_iter()
        .find(|tool| tool.name == AGENT_START_TOOL)
        .map(|tool| tool.description)
        .unwrap_or_default();
    assert!(
        start_desc.contains("can spawn nested Maple subagents (up to depth 2 total)"),
        "{start_desc}"
    );
    let providers_out = tool_results(&requests[1]).pop().unwrap();
    assert!(
        providers_out.contains("can spawn nested Maple subagents (up to depth 2 total)"),
        "{providers_out}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn subagent_approval_label_clears_to_working_when_no_prior_tool_ran() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    harness
        .faux
        .push_message(vec![start("Write a single file")]);
    let classifier = harness.classifier.clone();
    harness.faux.push_fn(move |_| {
        classifier.set_hazard(Some("other_destructive"));
        faux_message(vec![faux_tool_call(
            "write",
            json!({"path": "first-write.txt", "content": "hi\n"}),
        )])
    });
    harness.faux.push_text("Denied cleanly.");
    harness.faux.push_text("Done.");

    let mut run = harness.send(&task, "Trigger first-action approval").await;
    let (request_id, _) = permission_card(&harness, &task, 0).await;
    eventually(|| {
        harness.recorder.events().iter().any(|event| {
            matches!(
                event,
                AgentServiceEvent::Run {
                    event: AgentRunEvent::SubagentActivity { tool, .. },
                    ..
                } if tool.contains("Waiting for you to approve")
            )
        })
    })
    .await;
    assert!(
        harness
            .service
            .answer_question(&request_id, "Deny".into())
            .await
    );
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let activities: Vec<String> = harness
        .recorder
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentServiceEvent::Run {
                event: AgentRunEvent::SubagentActivity { tool, .. },
                ..
            } => Some(tool),
            _ => None,
        })
        .collect();
    let waiting_idx = activities
        .iter()
        .position(|label| label.contains("Waiting for you to approve"))
        .expect("waiting activity label");
    assert!(
        activities[waiting_idx + 1..]
            .iter()
            .any(|label| label == "Working"),
        "expected Working to clear approval label, got {activities:?}"
    );
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn foreground_depth_two_under_background_depth_one_stays_detached_from_root_card() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    let runtime = harness.runtime().await;
    runtime.external_agents.set_max_subagent_depth(2);

    let hold = harness.project.path().join("hold-fg-depth2");
    std::fs::write(&hold, b"wait").unwrap();
    let hold_cmd = format!(
        "while [ -e '{}' ]; do sleep 0.02; done; echo done",
        hold.display()
    );
    for _ in 0..8 {
        let hold_cmd = hold_cmd.clone();
        harness.faux.push_fn(move |request| {
            let users = user_texts(request);
            let results = tool_results(request);
            if users.iter().any(|text| text.contains("Depth-1 rolled up.")) {
                return faux_message(vec![AssistantContent::text("Root done.")]);
            }
            if results.iter().any(|text| text.contains("Depth-2 fg done.")) {
                return faux_message(vec![AssistantContent::text("Depth-1 rolled up.")]);
            }
            if results.iter().any(|text| text.contains("done")) {
                return faux_message(vec![AssistantContent::text("Depth-2 fg done.")]);
            }
            if last_user_text(request) == "Fg depth-2 under bg depth-1" {
                return faux_message(vec![faux_tool_call("bash", json!({"command": hold_cmd}))]);
            }
            if last_user_text(request) == "Bg depth-1 parent" {
                return faux_message(vec![faux_tool_call(
                    AGENT_START_TOOL,
                    json!({
                        "provider": "maple",
                        "prompt": "Fg depth-2 under bg depth-1",
                        "background": false
                    }),
                )]);
            }
            if results
                .iter()
                .any(|text| text.starts_with("Status: running"))
            {
                return faux_message(vec![AssistantContent::text("Root finished.")]);
            }
            faux_message(vec![faux_tool_call(
                AGENT_START_TOOL,
                json!({
                    "provider": "maple",
                    "prompt": "Bg depth-1 parent",
                    "background": true
                }),
            )])
        });
    }

    let mut run = harness
        .send(&task, "Start bg depth-1 with fg depth-2")
        .await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    eventually(|| {
        harness
            .faux
            .requests()
            .iter()
            .any(|req| last_user_text(req) == "Fg depth-2 under bg depth-1")
    })
    .await;

    // Both the live SubagentStarted event and snapshot() must mark depth-2 as
    // background (detached from depth-0) even though depth-1 started it in foreground.
    let started_bg = harness
        .recorder
        .events()
        .into_iter()
        .find_map(|event| match event {
            AgentServiceEvent::Run {
                event:
                    AgentRunEvent::SubagentStarted {
                        background,
                        external: Some(ext),
                        ..
                    },
                ..
            } if ext.agent_id.contains(" › ") => Some(background),
            _ => None,
        });
    assert_eq!(
        started_bg,
        Some(true),
        "foreground depth-2 under background depth-1 must emit background=true"
    );
    let snapshot = runtime.external_agents.snapshot(&task).await;
    let depth2 = snapshot
        .iter()
        .find(|row| {
            row.external
                .as_ref()
                .is_some_and(|ext| ext.agent_id.contains(" › "))
        })
        .expect("depth-2 row in snapshot");
    assert!(
        depth2.background,
        "foreground depth-2 under background depth-1 must report background=true in snapshot"
    );

    std::fs::remove_file(&hold).unwrap();
    eventually(|| {
        !runtime.runs.is_running(&task)
            && runtime
                .external_agents
                .while_session_idle(&task, || Ok(()))
                .is_ok()
    })
    .await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stopping_depth_one_while_report_waits_on_active_desktop_run_does_not_deadlock() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    let runtime = harness.runtime().await;

    let hold_bg = harness.project.path().join("hold-bg-report");
    let hold_r0 = harness.project.path().join("hold-r0-run");
    std::fs::write(&hold_bg, b"wait").unwrap();
    std::fs::write(&hold_r0, b"wait").unwrap();
    let bg_cmd = format!(
        "while [ -e '{}' ]; do sleep 0.02; done; echo bg-done",
        hold_bg.display()
    );
    let r0_cmd = format!(
        "while [ -e '{}' ]; do sleep 0.02; done; echo r0-done",
        hold_r0.display()
    );

    for _ in 0..8 {
        let bg_cmd = bg_cmd.clone();
        let r0_cmd = r0_cmd.clone();
        harness.faux.push_fn(move |request| {
            let results = tool_results(request);
            if last_user_text(request) == "Bg job" {
                if results.iter().any(|text| text.contains("bg-done")) {
                    return faux_message(vec![AssistantContent::text("Bg finished.")]);
                }
                return faux_message(vec![faux_tool_call("bash", json!({"command": bg_cmd}))]);
            }
            if last_user_text(request) == "Hold R0" {
                if results.iter().any(|text| text.contains("r0-done")) {
                    return faux_message(vec![AssistantContent::text("R0 done.")]);
                }
                return faux_message(vec![faux_tool_call("bash", json!({"command": r0_cmd}))]);
            }
            if results
                .iter()
                .any(|text| text.starts_with("Status: running"))
            {
                return faux_message(vec![AssistantContent::text("Started bg.")]);
            }
            faux_message(vec![faux_tool_call(
                AGENT_START_TOOL,
                json!({"provider": "maple", "prompt": "Bg job", "background": true}),
            )])
        });
    }

    // Start maple-1 in background; depth-0 finishes turn 1.
    let mut run1 = harness.send(&task, "Kick off bg").await;
    assert_eq!(finished(&mut run1).await, AgentRunTerminal::Completed);
    eventually(|| {
        harness
            .faux
            .requests()
            .iter()
            .any(|req| last_user_text(req) == "Bg job")
    })
    .await;

    // Start a second desktop run R0 that stays active while maple-1 finishes
    // and spawns its `deliver_hidden` report task waiting on R0.
    let mut run2 = harness.send(&task, "Hold R0").await;
    eventually(|| {
        harness
            .faux
            .requests()
            .iter()
            .any(|req| last_user_text(req) == "Hold R0")
    })
    .await;
    std::fs::remove_file(&hold_bg).unwrap();
    eventually(|| {
        harness.recorder.events().iter().any(|event| {
            matches!(
                event,
                AgentServiceEvent::Run {
                    event: AgentRunEvent::SubagentFinished { .. },
                    ..
                }
            )
        })
    })
    .await;

    // Cancelling R0 (which calls `stop_native_turns` while R0 is unstageable
    // and `deliver_hidden` is waiting on R0) must complete promptly without
    // deadlocking on `maple-1`'s in-flight `self.reports`.
    tokio::time::timeout(Duration::from_secs(5), async {
        harness
            .handle
            .cancel_desktop_run(run2.run_id.clone())
            .await
            .expect("cancel_desktop_run should not deadlock");
    })
    .await
    .expect("cancel_run deadlocked waiting on depth-1 report task");
    let _ = std::fs::remove_file(&hold_r0);
    let _ = finished(&mut run2).await;
    eventually(|| {
        !runtime.runs.is_running(&task)
            && runtime
                .external_agents
                .while_session_idle(&task, || Ok(()))
                .is_ok()
    })
    .await;
}

fn subagent_activities(harness: &Harness) -> Vec<String> {
    harness
        .recorder
        .events()
        .into_iter()
        .filter_map(|event| match event {
            AgentServiceEvent::Run {
                event: AgentRunEvent::SubagentActivity { tool, .. },
                ..
            } => Some(tool),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn non_shell_subagent_emits_activity_labels_and_updates_subagent_snapshot() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    std::fs::write(harness.project.path().join("notes.txt"), "research notes").unwrap();
    load(&harness, &task).await;
    let runtime = harness.runtime().await;
    let registry = &runtime.external_agents;

    harness
        .faux
        .push_tool_call("read", json!({"path": "notes.txt"}));
    harness.faux.push_tool_call(
        "todo_write",
        json!({"todos": [{"content": "Summarize notes", "status": "in_progress"}]}),
    );
    harness.faux.push_hang();

    let started = registry
        .start(
            direct_call(&harness, &task, "row-1").await,
            maple_start("Research notes", true),
        )
        .await;
    assert!(result_text(&started).starts_with("Status: running"));

    // Wait until both non-shell tools ran and the third child model request is in flight.
    eventually(|| harness.faux.requests().len() == 4).await;

    let working = harness.handle.session_subagents(&task).await;
    assert_eq!(working.len(), 1);
    assert_eq!(working[0].activity.as_deref(), Some("Updated plan"));

    let activities = subagent_activities(&harness);
    for expected in [
        "Reading: notes.txt",
        "Read: notes.txt",
        "Updating plan",
        "Updated plan",
    ] {
        assert!(
            activities.iter().any(|label| label == expected),
            "missing '{expected}' in {activities:?}"
        );
    }

    registry.cancel(&task, "maple-1").await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn denied_subagent_permission_clears_waiting_label_back_to_working() {
    let harness = Harness::new().await;
    let task = maple_task(&harness).await;
    child_asks_to_write(&harness);
    harness.faux.push_hang();

    let mut run = harness.send(&task, "Delegate").await;
    deny_the_childs_first_card(&harness, &task).await;

    // Wait until the child is back in the model after the refusal.
    eventually(|| harness.faux.requests().len() == 3).await;

    let working = harness.handle.session_subagents(&task).await;
    assert_eq!(working.len(), 1);
    assert_eq!(working[0].activity.as_deref(), Some("Working"));

    let activities = subagent_activities(&harness);
    let waiting = activities
        .iter()
        .position(|label| label == "Waiting for you to approve touch denied.txt");
    assert!(
        waiting.is_some_and(|at| activities[at + 1..].iter().any(|label| label == "Working")),
        "{activities:?}"
    );

    harness
        .handle
        .cancel_desktop_run(run.run_id.clone())
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Cancelled);
}
