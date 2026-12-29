//! The host owns the utility model. A controller can request a short label
//! and save the final result against a durable occurrence on that host.
use super::{Method, Request, StoredRow, request};
use serde_json::{Value, json};

pub fn summarize_thinking(account: &str, task: &str, text: &str) -> Request<Option<String>> {
    // Same limit as the host's thinking_summary_input.
    let excerpt: String = text.chars().take(2_000).collect();
    request(Method::SummarizeThinking, json!([account, task, excerpt]))
}

/// Use the input-only call only on a connection advertising
/// tool_summary_start_v1. Older hosts require the completed text output.
pub fn summarize_tool(
    account: &str,
    task: &str,
    name: &str,
    input: &Value,
    output: Option<&str>,
) -> Request<Option<String>> {
    match output {
        None => request(
            Method::SummarizeToolCallStart,
            json!([account, task, name, input]),
        ),
        Some(text) => {
            let excerpt: String = text.chars().take(4_000).collect();
            request(
                Method::SummarizeToolCall,
                json!([account, task, name, input, excerpt]),
            )
        }
    }
}

pub fn store_summary(account: &str, row: &StoredRow, label: &str) -> Request<()> {
    request(
        Method::StoreToolSummary,
        json!([account, {
            "task": row.task_id, "rowsEpoch": row.rows_epoch, "rowSeq": row.row_seq,
            "summary": label
        }]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_requests_keep_the_existing_host_shapes() {
        let input = json!({"command": "ls"});
        let start = summarize_tool("account", "task", "Terminal", &input, None);
        assert_eq!(start.method, Method::SummarizeToolCallStart);
        assert_eq!(start.params, json!(["account", "task", "Terminal", input]));
        let old = summarize_tool("account", "task", "Terminal", &input, Some("main.rs"));
        assert_eq!(old.method, Method::SummarizeToolCall);
        let fixture: Value = serde_json::from_str(include_str!(
            "../../../../app/src/remote/tool_summary_compat.json"
        ))
        .unwrap();
        assert_eq!(old.params, fixture["legacy_summarize_command"]["params"]);
        let thought = summarize_thinking("a", "t", &"🌙".repeat(2_001));
        assert_eq!(thought.params, json!(["a", "t", "🌙".repeat(2_000)]));
        let row = StoredRow {
            task_id: "t".into(),
            rows_epoch: 7,
            row_seq: 4,
            update_seq: 1,
        };
        let save = store_summary("a", &row, "Reading the guide");
        assert_eq!(
            save.params,
            json!(["a", {
                "task": "t", "rowsEpoch": 7, "rowSeq": 4, "summary": "Reading the guide"
            }])
        );
    }
}
