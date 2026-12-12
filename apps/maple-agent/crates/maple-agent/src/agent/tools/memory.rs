//! Model-directed recall and editing of the account's local Markdown notes.

use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use pi_agent_core::{AgentToolResult, FnTool};
use pi_ai::Tool;
use pi_coding_agent::extensions::{RegisteredTool, ToolPrompt};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent::store::TaskStore;
use crate::agent::tool_settings::{ToolSwitch, ToolSwitches};
use crate::store::{
    MAX_MEMORY_BODY_BYTES, MAX_MEMORY_QUERY_BYTES, MAX_MEMORY_ROWS, MemoryRecord, MemoryScope,
    StoreError,
};

const DEFAULT_LIMIT: u16 = 5;
const PREVIEW_CHARS: usize = 256;

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Create { body: String },
    List { limit: Option<u16> },
    Search { query: String, limit: Option<u16> },
    Read { id: String },
    Update { id: String, body: String },
    Delete { id: String },
}

pub(in crate::agent) fn memory_tools(
    store: &Arc<TaskStore>,
    task_id: &str,
    lifetime: &CancellationToken,
    switches: &ToolSwitches,
) -> [RegisteredTool; 2] {
    [
        (
            MemoryScope::Global,
            "Remember durable facts and preferences about the user across this account's projects on this computer.",
        ),
        (
            MemoryScope::Session,
            "Save durable decisions and their reasons with this task. Tasks in the same project can recall and edit them.",
        ),
    ]
    .map(|(scope, guidance)| {
        let switch = ToolSwitch::for_memory(scope);
        let store = Arc::clone(store);
        let task_id = task_id.to_owned();
        let lifetime = lifetime.clone();
        let tool = FnTool::new(declaration(switch.id(), guidance), move |invocation| {
            let store = Arc::clone(&store);
            let task_id = task_id.clone();
            let lifetime = lifetime.clone();
            async move {
                let result = tokio::task::spawn_blocking(move || {
                    ensure!(!lifetime.is_cancelled() && !invocation.cancel.is_cancelled(), "Memory call stopped.");
                    store.ensure_current()?;
                    let action = serde_json::from_value::<Action>(invocation.args)
                        .context("Invalid arguments for the memory action")?;
                    execute(&store, &task_id, scope, action)
                }).await?;
                Ok(match result {
                    Ok(text) => AgentToolResult::text(text),
                    Err(error) if error.downcast_ref() == Some(&StoreError::Conflict) => {
                        AgentToolResult::error(format!("Memory is unavailable. Check the active account and that {} is enabled.", switch.id()))
                    }
                    Err(error) => AgentToolResult::error(format!("{error:#}")),
                })
            }
        }).sequential();
        RegisteredTool {
            tool: tool.shared(),
            prompt: ToolPrompt {
                snippet: Some(guidance.to_owned()),
                guidelines: Vec::new(),
            },
            active: switches.enabled(switch),
            extension: None,
        }
    })
}

fn declaration(name: &str, guidance: &str) -> Tool {
    Tool::new(
        name,
        format!(
            "{guidance} Save details as they become clear. Skip one-off requests. Search when relevant, update a note to correct it, and delete it when asked to forget. The user's current instructions take precedence over saved notes."
        ),
        json!({
            "type": "object",
            "additionalProperties": false,
            "required": ["action"],
            "properties": {
                "action": {"type": "string", "enum": ["create", "list", "search", "read", "update", "delete"]},
                "id": {"type": "string", "description": "Note ID returned by this tool. Required for read, update, and delete."},
                "body": {"type": "string", "minLength": 1, "maxLength": MAX_MEMORY_BODY_BYTES, "description": "Complete Markdown note, up to 8 KiB of UTF-8. Required for create and update."},
                "query": {"type": "string", "minLength": 1, "maxLength": MAX_MEMORY_QUERY_BYTES, "description": "Case-insensitive literal text to match anywhere in the note. Required for search."},
                "limit": {"type": "integer", "minimum": 1, "maximum": MAX_MEMORY_ROWS, "default": DEFAULT_LIMIT, "description": "Maximum previews for list or search, newest updates first. Use read for the full note."}
            }
        }),
    )
}

fn execute(store: &TaskStore, task: &str, scope: MemoryScope, action: Action) -> Result<String> {
    let account = store.account();
    let store = store.store();
    let record = match action {
        Action::Create { body } => store.create_memory(account, task, scope, &body)?,
        Action::Read { id } => store
            .read_memory(account, task, scope, &id)?
            .ok_or(StoreError::NotFound)?,
        Action::Update { id, body } => store
            .update_memory(account, task, scope, &id, &body)?
            .ok_or(StoreError::NotFound)?,
        Action::Delete { id } => {
            if !store.delete_memory(account, task, scope, &id)? {
                return Err(StoreError::NotFound.into());
            }
            return Ok(json!({"deleted": id}).to_string());
        }
        Action::List { limit } => {
            return previews(store.list_memories(
                account,
                task,
                scope,
                "",
                limit.unwrap_or(DEFAULT_LIMIT),
            )?);
        }
        Action::Search { query, limit } => {
            ensure!(!query.trim().is_empty(), "Provide search text or use list.");
            return previews(store.list_memories(
                account,
                task,
                scope,
                &query,
                limit.unwrap_or(DEFAULT_LIMIT),
            )?);
        }
    };
    Ok(serde_json::to_string(&record)?)
}

fn previews(records: Vec<MemoryRecord>) -> Result<String> {
    #[derive(Serialize)]
    struct Preview {
        #[serde(flatten)]
        note: MemoryRecord,
        truncated: bool,
    }
    let items: Vec<_> = records
        .into_iter()
        .map(|mut note| {
            let cutoff = note.body.char_indices().nth(PREVIEW_CHARS);
            if let Some((offset, _)) = cutoff {
                note.body.truncate(offset);
            }
            Preview {
                note,
                truncated: cutoff.is_some(),
            }
        })
        .collect();
    Ok(serde_json::to_string(&items)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentSetToolEnabledRequest;
    use crate::agent::tests::Harness;
    use pi_agent_core::{ToolInvocation, ToolUpdates};
    use serde_json::Value;

    #[test]
    fn actions_accept_only_their_fields_and_cannot_select_an_owner() {
        for args in [
            json!({"action":"create","body":"test","scope":"global"}),
            json!({"action":"list","session_id":"another task"}),
            json!({"action":"list","account_id":"another account"}),
            json!({"action":"search"}),
            json!({"action":"update","body":"test"}),
            json!({"action":"delete","id":"note","body":"extra"}),
        ] {
            assert!(
                serde_json::from_value::<Action>(args.clone()).is_err(),
                "{args}"
            );
        }
    }

    async fn call(tool: &RegisteredTool, args: Value) -> AgentToolResult {
        tool.tool
            .execute(ToolInvocation {
                call_id: "memory-call".into(),
                args,
                cancel: CancellationToken::new(),
                updates: ToolUpdates::none(),
            })
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_retained_memory_tool_rechecks_the_switch_and_the_runtime_account() {
        let harness = Harness::new().await;
        let runtime = harness.runtime().await;
        let session_id = harness.create_task().await;
        let [global, _] = memory_tools(
            &runtime.store,
            &session_id,
            &runtime.lifetime,
            &ToolSwitches::default(),
        );
        let write = json!({"action":"create","body":"One note"});
        let toggle = |enabled| {
            harness.handle.set_tool_enabled(AgentSetToolEnabledRequest {
                id: "global_memory".into(),
                enabled,
            })
        };
        assert!(call(&global, write.clone()).await.is_error);
        toggle(true).await.unwrap();
        assert!(!call(&global, write.clone()).await.is_error);
        toggle(false).await.unwrap();
        assert!(call(&global, write.clone()).await.is_error);
        toggle(true).await.unwrap();
        runtime.store.revoke();
        assert!(call(&global, write).await.is_error);
        let persisted = runtime
            .store
            .store()
            .list_memories(
                runtime.store.account(),
                &session_id,
                MemoryScope::Global,
                "",
                5,
            )
            .unwrap();
        assert_eq!(persisted.len(), 1);
    }
}
