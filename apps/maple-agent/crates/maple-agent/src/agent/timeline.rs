//! Desktop inputs and persisted notices for the shared Work timeline.

#[cfg(test)]
use pi_agent_core::AgentEvent;
#[cfg(test)]
use pi_ai::{AssistantMessage, ToolCall};
use pi_ai::{Content, Message, Timestamp, content_text};
use pi_coding_agent::SessionMessage;
use pi_coding_agent::session::{EntryKind, SessionManager};
use serde_json::{Value, json};
#[cfg(test)]
use std::collections::HashMap;

use super::attachments::split_attachment_prompt;
use super::external_agents;
use super::types::AgentTimelineItem;

pub(crate) use maple_work_session::timeline::*;

/// The custom entry type of a notice Maple adds to a session, such as
/// "Stopped by user". Notices are shown, never sent to the model.
pub(crate) const MAPLE_NOTICE_ENTRY: &str = "maple.notice";
pub(crate) const STOPPED_NOTICE_TEXT: &str = "Stopped by user";

/// Legacy notice data used to verify backward-compatible projection.
#[cfg(test)]
pub(crate) fn notice_entry_data(id: &str, text: &str) -> Value {
    json!({ "id": id, "text": text })
}

pub(crate) fn stored_notice_item(
    id: String,
    text: &str,
    data: &Value,
    timestamp: Timestamp,
) -> AgentTimelineItem {
    let mut item = labeled_notice_item(id, "notice", "Agent notice", text, timestamp);
    if let Some(value) = data.get("label") {
        item.label = serde_json::from_value(value.clone()).ok();
    }
    item
}

pub(crate) fn stopped_notice_data(id: &str) -> Value {
    json!({"id": id, "text": STOPPED_NOTICE_TEXT, "label": label("stopped")})
}

/// The row of the tool call `call_id` in a stored session: that of the
/// latest reply that made it, which the session stores before the call runs.
pub(crate) fn stored_tool_row_id(session: &SessionManager, call_id: &str) -> Option<String> {
    session
        .branch()
        .iter()
        .rev()
        .find_map(|entry| match &entry.kind {
            EntryKind::Message {
                message: SessionMessage::Llm(Message::Assistant(reply)),
            } if reply.tool_calls().any(|call| call.id == call_id) => {
                Some(tool_row_id(reply.timestamp, call_id))
            }
            _ => None,
        })
}

/// The timeline of a stored session: its current branch, oldest first.
#[cfg(test)]
pub(crate) fn session_timeline(session: &SessionManager) -> Vec<AgentTimelineItem> {
    let mut items: Vec<AgentTimelineItem> = Vec::new();
    // Repeated legacy keys deliberately select their first visible occurrence.
    // Keep the first index when inserting a duplicate, matching merge_into.
    let mut first_by_key: HashMap<String, usize> = HashMap::new();
    // A tool result's row is its call's row, found by call id.
    let mut tool_rows: HashMap<String, String> = HashMap::new();
    let branch = session.branch();
    // Context edits that omit an entry hide it: Pi omits a failed attempt it
    // retries, and a reply it compacts away to answer again.
    let omitted: std::collections::HashSet<&str> = branch
        .iter()
        .filter_map(|entry| match &entry.kind {
            EntryKind::ContextEdit {
                target_id,
                replacement: None,
            } => Some(target_id.as_str()),
            _ => None,
        })
        .collect();
    for entry in &branch {
        if omitted.contains(entry.id.as_str()) {
            continue;
        }
        let start = items.len();
        match &entry.kind {
            EntryKind::Message { message } => match message {
                SessionMessage::Llm(Message::User(user)) => {
                    items.push(user_item(user.timestamp, &user.content, "replace"));
                }
                SessionMessage::Llm(Message::Assistant(reply)) => {
                    for call in reply.tool_calls() {
                        tool_rows.insert(call.id.clone(), tool_row_id(reply.timestamp, &call.id));
                    }
                    items.extend(reply_items(reply));
                }
                SessionMessage::Llm(Message::ToolResult(result)) => {
                    let id = tool_rows
                        .get(&result.tool_call_id)
                        .cloned()
                        .unwrap_or_else(|| format!("tool-{}", result.tool_call_id));
                    merge_indexed(
                        &mut items,
                        &mut first_by_key,
                        tool_result_item(
                            id,
                            &result.content,
                            result.details.as_ref(),
                            result.is_error,
                            result.timestamp,
                        ),
                    );
                }
                SessionMessage::Llm(Message::System(_)) => {}
                SessionMessage::Custom(custom) if custom.display => {
                    items.push(labeled_notice_item(
                        format!("custom{}", custom.timestamp),
                        "notice",
                        "Agent notice",
                        &content_text(&custom.content),
                        custom.timestamp,
                    ));
                }
                // Maple's composer does not run the user's own shell commands yet.
                SessionMessage::BashExecution(_)
                | SessionMessage::Custom(_)
                | SessionMessage::CompactionSummary(_)
                | SessionMessage::BranchSummary(_) => {}
            },
            EntryKind::Custom {
                custom_type,
                data: Some(data),
            } if custom_type == MAPLE_NOTICE_ENTRY => {
                if let (Some(id), Some(text)) = (
                    data.get("id").and_then(Value::as_str),
                    data.get("text").and_then(Value::as_str),
                ) {
                    items.push(stored_notice_item(
                        id.to_string(),
                        text,
                        data,
                        entry.timestamp,
                    ));
                }
            }
            // An external agent's turn that ended after its tool call did
            // leaves what it did on the call's row.
            EntryKind::Custom {
                custom_type,
                data: Some(data),
            } if custom_type == external_agents::TURN_END_ENTRY => {
                if let Some(item) = external_agents::turn_end_row(data, created_ms(entry.timestamp))
                {
                    merge_indexed(&mut items, &mut first_by_key, item);
                }
            }
            EntryKind::Compaction { .. } => {
                items.push(labeled_notice_item(
                    format!("compaction-{}", entry.id),
                    "compacted",
                    "Context compacted",
                    "Earlier messages were summarized to make room in the context.",
                    entry.timestamp,
                ));
            }
            EntryKind::BranchSummary { summary, .. } if !summary.is_empty() => {
                items.push(labeled_notice_item(
                    format!("branch-summary-{}", entry.id),
                    "branch-summary",
                    "Branch summary",
                    summary,
                    entry.timestamp,
                ));
            }
            _ => {}
        }
        for (index, item) in items.iter().enumerate().skip(start) {
            first_by_key.entry(item.id.clone()).or_insert(index);
        }
    }
    items
}

/// A custom external-agent turn end, using the canonical external builder.
pub(crate) fn external_turn_end_row(
    data: &Value,
    timestamp: Timestamp,
) -> Option<AgentTimelineItem> {
    external_agents::turn_end_row(data, created_ms(timestamp))
}

pub(crate) fn is_external_turn_end(custom_type: &str) -> bool {
    custom_type == external_agents::TURN_END_ENTRY
}

#[cfg(test)]
fn merge_indexed(
    items: &mut Vec<AgentTimelineItem>,
    first_by_key: &mut HashMap<String, usize>,
    incoming: AgentTimelineItem,
) {
    if let Some(&index) = first_by_key.get(&incoming.id) {
        merge_item(&mut items[index], incoming);
    } else {
        first_by_key.insert(incoming.id.clone(), items.len());
        items.push(incoming);
    }
}

/// A user's message: what they typed, and the images they attached, which
/// the interface draws from the task's attachments.
pub(crate) fn user_item(
    timestamp: Timestamp,
    content: &[Content],
    merge: &str,
) -> AgentTimelineItem {
    let text = content_text(content);
    let (text, input) = match split_attachment_prompt(&text) {
        Some((typed, attachments)) => (typed, Some(json!({ "attachments": attachments }))),
        None => (text, None),
    };
    user_row(timestamp, text, input, merge)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod python_title_tests {
    use super::*;

    #[test]
    fn python_titles_keep_one_bounded_code_line_and_label_reset_only_calls() {
        assert_eq!(friendly_tool_label("python"), "Python");
        assert_eq!(
            descriptive_tool_title(
                "python",
                &json!({"code": "\nvalues = [2, 3, 5]\nsum(values)"})
            ),
            Some("Python: values = [2, 3, 5]".to_string())
        );
        assert_eq!(
            descriptive_tool_title("python", &json!({"code": "", "reset": true})),
            Some("Python".to_string())
        );
        let title = descriptive_tool_title("python", &json!({"code": "é".repeat(1_024)}))
            .expect("Python title");
        assert!(title.chars().count() <= "Python: ".len() + MAX_AGENT_SESSION_TITLE_CHARS + 1);
        assert!(!title.contains('\n'));
    }
}
