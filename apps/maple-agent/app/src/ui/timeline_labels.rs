//! Presentation of host-owned timeline semantics. Unknown and legacy values
//! deliberately return None so callers retain the original raw content.
use gpui::SharedString;
use maple_agent::agent::AgentTimelineItem;

use super::i18n::{MessageCache, tr};

pub(crate) fn title(item: &AgentTimelineItem, cache: &MessageCache) -> Option<SharedString> {
    let label = item.label.as_ref()?;
    Some(match label.kind.as_str() {
        "error-authentication" => tr("runtime-timeline-error-authentication"),
        "error-credits" => tr("runtime-timeline-error-credits"),
        "error-context" => tr("runtime-timeline-error-context"),
        "error-agent" => tr("runtime-timeline-error-agent"),
        "error-usage" => tr("runtime-timeline-error-usage"),
        "thinking" => tr("runtime-timeline-thinking"),
        "notice" | "stopped" | "model-switched" | "fast-mode-on" | "fast-mode-off" => {
            tr("runtime-timeline-notice")
        }
        "compacted" => tr("runtime-timeline-compacted"),
        "branch-summary" => tr("runtime-timeline-branch-summary"),
        "tool" => {
            if label.name.as_deref() == Some("load_skill") {
                let name = label.detail.as_ref()?;
                let key = match item.status.as_deref() {
                    Some("completed") => "runtime-timeline-skill-loaded",
                    Some("failed") => "runtime-timeline-skill-failed",
                    _ => "runtime-timeline-skill-loading",
                };
                return Some(cache.get(key, [("name", name.clone().into())]));
            }
            let name = tool_name(item, cache)?;
            match &label.detail {
                Some(detail) => cache.get(
                    "runtime-timeline-tool-detail",
                    [
                        ("name", name.to_string().into()),
                        ("detail", detail.clone().into()),
                    ],
                ),
                None => name,
            }
        }
        _ => return None,
    })
}

pub(crate) fn body(item: &AgentTimelineItem, cache: &MessageCache) -> Option<SharedString> {
    let label = item.label.as_ref()?;
    if matches!(
        label.kind.as_str(),
        "error-agent" | "error-authentication" | "error-credits" | "error-context"
    ) {
        let key = match label.name.as_deref() {
            Some("clock") => Some("runtime-provider-clock"),
            Some("authentication") => Some("runtime-provider-authentication"),
            Some("credits") => Some("runtime-provider-credits"),
            Some("context") => Some("runtime-provider-context"),
            Some("rate-limit") => Some("runtime-provider-rate-limit"),
            Some("endpoint") => Some("runtime-provider-endpoint"),
            Some("timeout") => Some("runtime-provider-timeout"),
            Some("connect") => Some("runtime-provider-connect"),
            Some("network") => Some("runtime-provider-network"),
            Some("stream-timeout") => Some("runtime-provider-stream-timeout"),
            Some("stream") => Some("runtime-provider-stream"),
            Some("attestation") => Some("runtime-provider-attestation"),
            Some("secure-connection") => Some("runtime-provider-secure-connection"),
            Some("prepare") => Some("runtime-provider-prepare"),
            Some("cancelled") => Some("runtime-provider-cancelled"),
            _ => None,
        };
        if let Some(key) = key {
            return Some(tr(key));
        }
    }
    Some(match item.label.as_ref()?.kind.as_str() {
        "external-undelivered" => tr("runtime-timeline-external-undelivered"),
        "external-completed" | "external-failed" | "external-cancelled" => {
            let label = item.label.as_ref()?;
            let key = match label.kind.as_str() {
                "external-completed" => "runtime-timeline-external-completed",
                "external-failed" => "runtime-timeline-external-failed",
                _ => "runtime-timeline-external-cancelled",
            };
            cache.get(
                key,
                [
                    ("name", label.name.clone()?.into()),
                    ("provider", label.detail.clone()?.into()),
                ],
            )
        }
        "subagent-completed" | "subagent-failed" | "subagent-cancelled" => {
            let label = item.label.as_ref()?;
            let key = match label.kind.as_str() {
                "subagent-completed" => "runtime-timeline-subagent-completed",
                "subagent-failed" => "runtime-timeline-subagent-failed",
                _ => "runtime-timeline-subagent-cancelled",
            };
            cache.get(
                key,
                [
                    ("name", label.name.clone()?.into()),
                    ("model", label.detail.clone()?.into()),
                ],
            )
        }
        "error-usage" => tr("runtime-timeline-error-usage-body"),
        "stopped" => tr("runtime-timeline-stopped"),
        "model-switched" => cache.get(
            "runtime-timeline-model-switched",
            [("name", item.label.as_ref()?.name.clone()?.into())],
        ),
        "fast-mode-on" => tr("runtime-timeline-fast-mode-on"),
        "fast-mode-off" => tr("runtime-timeline-fast-mode-off"),
        "compacted" => tr("runtime-timeline-compacted-body"),
        _ => return None,
    })
}

fn is_maple_subagent_tool(item: &AgentTimelineItem) -> bool {
    let input_provider = item
        .input
        .as_ref()
        .and_then(|input| input.get("provider"))
        .and_then(|provider| provider.as_str())
        .map(str::trim);
    if let Some(provider) = input_provider {
        return provider == "maple";
    }
    item.output
        .as_ref()
        .and_then(|output| output.get("structuredContent"))
        .and_then(|content| content.get(maple_agent::agent::EXTERNAL_AGENT_ACTIVITY_KEY))
        .and_then(|activity| activity.get("provider"))
        .and_then(|provider| provider.as_str())
        .is_some_and(|provider| provider.trim() == "maple")
}

/// The name of a tool the app knows, without what the call acts on.
pub(crate) fn tool_name(item: &AgentTimelineItem, cache: &MessageCache) -> Option<SharedString> {
    tool_label(item, cache).or_else(|| {
        let label = item.label.as_ref().filter(|label| label.kind == "tool")?;
        let maple = is_maple_subagent_tool(item);
        Some(match label.name.as_deref()? {
            "read" => tr("runtime-timeline-builtin-read"),
            "edit" => tr("runtime-timeline-builtin-edit"),
            "write" => tr("runtime-timeline-builtin-write"),
            "agent_start" => tr(if maple {
                "runtime-timeline-subagent-start"
            } else {
                "runtime-timeline-agent-start"
            }),
            "agent_send" => tr(if maple {
                "runtime-timeline-subagent-send"
            } else {
                "runtime-timeline-agent-send"
            }),
            "agent_status" => tr(if maple {
                "runtime-timeline-subagent-status"
            } else {
                "runtime-timeline-agent-status"
            }),
            "agent_cancel" => tr(if maple {
                "runtime-timeline-subagent-cancel"
            } else {
                "runtime-timeline-agent-cancel"
            }),
            "list_agent_providers" => tr("runtime-timeline-agent-providers"),
            "list_agent_models" => tr("runtime-timeline-agent-models"),
            _ => return None,
        })
    })
}

pub(crate) fn tool_label(item: &AgentTimelineItem, _cache: &MessageCache) -> Option<SharedString> {
    let label = item.label.as_ref()?;
    if label.kind != "tool" {
        return None;
    }
    // Exact first-party identifiers only: an MCP suffix cannot impersonate one.
    Some(match label.name.as_deref()? {
        "bash" | "powershell" | "shell" => tr("runtime-timeline-terminal"),
        "text_editor" | "str_replace_editor" | "str_replace_based_edit_tool" => {
            tr("runtime-timeline-editor")
        }
        "web_search" => tr("runtime-timeline-web-search"),
        "read_file" => tr("runtime-timeline-read-file"),
        "write_file" => tr("runtime-timeline-write-file"),
        "list_files" => tr("runtime-timeline-list-files"),
        "glob" => tr("runtime-timeline-find-files"),
        "grep" => tr("runtime-timeline-search"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use maple_agent::agent::AgentTimelineLabel;

    fn notice(kind: &str, name: &str, detail: &str) -> AgentTimelineItem {
        AgentTimelineItem {
            id: "n1".into(),
            item_type: "notice".into(),
            role: None,
            call_id: None,
            title: None,
            text: None,
            status: None,
            input: None,
            output: None,
            created_ms: 0,
            merge: "replace".into(),
            revision: 0,
            truncated: None,
            live: None,
            persisted: None,
            label: Some(AgentTimelineLabel {
                kind: kind.into(),
                name: Some(name.into()),
                detail: Some(detail.into()),
            }),
        }
    }

    #[test]
    fn subagent_and_external_notices_use_distinct_wording() {
        let cache = MessageCache::default();
        assert_eq!(
            body(
                &notice("subagent-completed", "maple-2", "DeepSeek Uncensored"),
                &cache
            )
            .as_deref(),
            Some("Maple subagent maple-2 (DeepSeek Uncensored) finished.")
        );
        assert_eq!(
            body(&notice("subagent-failed", "maple-2", "GLM Flash"), &cache).as_deref(),
            Some("Maple subagent maple-2 (GLM Flash) failed.")
        );
        assert_eq!(
            body(
                &notice("subagent-cancelled", "maple-2", "Inkling Uncensored"),
                &cache
            )
            .as_deref(),
            Some("Maple subagent maple-2 (Inkling Uncensored) was interrupted.")
        );
        assert_eq!(
            body(&notice("external-completed", "codex-1", "Codex"), &cache).as_deref(),
            Some("External agent codex-1 (Codex) finished.")
        );
    }

    #[test]
    fn maple_subagent_tool_rows_use_maple_subagent_titles() {
        let cache = MessageCache::default();
        let tool = |name: &str, provider: &str| {
            let mut item = notice("tool", name, "");
            item.item_type = "tool".into();
            item.label = Some(AgentTimelineLabel {
                kind: "tool".into(),
                name: Some(name.into()),
                detail: None,
            });
            item.input = Some(serde_json::json!({ "provider": provider }));
            item
        };
        assert_eq!(
            tool_name(&tool("agent_start", "maple"), &cache).as_deref(),
            Some("Maple subagent: start")
        );
        assert_eq!(
            tool_name(&tool("agent_send", "maple"), &cache).as_deref(),
            Some("Maple subagent: continue")
        );
        assert_eq!(
            tool_name(&tool("agent_status", "maple"), &cache).as_deref(),
            Some("Maple subagent: status")
        );
        assert_eq!(
            tool_name(&tool("agent_cancel", "maple"), &cache).as_deref(),
            Some("Maple subagent: stop")
        );
        assert_eq!(
            tool_name(&tool("agent_start", "codex"), &cache).as_deref(),
            Some("External agent: start")
        );
        assert_eq!(
            tool_name(&tool("agent_cancel", "codex"), &cache).as_deref(),
            Some("External agent: stop")
        );
    }

    #[test]
    fn fast_mode_notices_localize_title_and_body() {
        let cache = MessageCache::default();
        let on = notice("fast-mode-on", "", "");
        assert_eq!(title(&on, &cache).as_deref(), Some("Agent notice"));
        assert_eq!(body(&on, &cache).as_deref(), Some("Fast mode on"));
        let off = notice("fast-mode-off", "", "");
        assert_eq!(title(&off, &cache).as_deref(), Some("Agent notice"));
        assert_eq!(body(&off, &cache).as_deref(), Some("Fast mode off"));
    }
}
