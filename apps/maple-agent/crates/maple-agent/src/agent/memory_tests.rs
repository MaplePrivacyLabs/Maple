use super::*;

/// Run a model tool call and read the exact result sent back to the model.
async fn call(
    harness: &Harness,
    task: &str,
    tool: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    harness.faux.push_message(vec![faux_tool_call(tool, args)]);
    harness.faux.push_text("Done.");
    let mut run = harness.send(task, "Use the memory tool.").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let request = harness.faux.requests().pop().unwrap();
    let result = request
        .context
        .messages
        .iter()
        .rev()
        .find_map(|message| {
            if let pi_ai::Message::ToolResult(result) = message {
                Some(result)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(result.tool_name, tool);
    let text = pi_ai::content_text(&result.content);
    assert!(!result.is_error, "{text}");
    serde_json::from_str(&text).unwrap()
}

#[tokio::test]
async fn memory_tools_recall_across_fresh_tasks_after_restart_within_scope() {
    let mut harness = Harness::new().await;
    for name in ["global_memory", "session_memory"] {
        harness
            .handle
            .set_tool_enabled(AgentSetToolEnabledRequest {
                id: name.to_owned(),
                enabled: true,
            })
            .await
            .unwrap();
    }
    let original = harness.create_task().await;
    let preference = "For reports, lead with the decision.";
    let decision = "Render reports offline so the field team can read them.";
    for (tool, note) in [("global_memory", preference), ("session_memory", decision)] {
        call(
            &harness,
            &original,
            tool,
            json!({"action":"create","body":note}),
        )
        .await;
    }

    harness.restart().await;
    harness.start().await;
    let sibling = harness.create_task().await;
    let search = json!({"action":"search","query":"reports"});
    let same_project = call(&harness, &sibling, "session_memory", search.clone()).await;
    assert_eq!(same_project.as_array().unwrap().len(), 1);
    assert_eq!(same_project[0]["body"], decision);

    let folder = tempfile::tempdir().unwrap();
    let other_project = harness
        .handle
        .create_session(Some(AgentCreateSessionRequest {
            project_root: Some(folder.path().to_string_lossy().into_owned()),
            title: None,
            model: None,
            context_limit: None,
            mcp_server_names: None,
        }))
        .await
        .unwrap()
        .session
        .id;
    let session = call(&harness, &other_project, "session_memory", search.clone()).await;
    assert_eq!(session, json!([]));
    let global = call(&harness, &other_project, "global_memory", search).await;
    assert_eq!(global.as_array().unwrap().len(), 1);
    assert_eq!(global[0]["body"], preference);

    let id = &same_project[0]["id"];
    let revised = "Cache reports on the device before field visits.";
    call(
        &harness,
        &sibling,
        "session_memory",
        json!({"action":"update", "id":id, "body":revised}),
    )
    .await;
    let saved = call(
        &harness,
        &original,
        "session_memory",
        json!({"action":"read","id":id}),
    )
    .await;
    assert_eq!(saved["body"], revised);
    call(
        &harness,
        &sibling,
        "session_memory",
        json!({"action":"delete","id":id}),
    )
    .await;
    let remaining = call(
        &harness,
        &original,
        "session_memory",
        json!({"action":"list"}),
    )
    .await;
    assert_eq!(remaining, json!([]));
}
