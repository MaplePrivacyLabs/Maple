//! Universal tool-output bounding and disk spillover.
//!
//! Runs unconditionally as a Pi `ToolResult` extension on every tool result
//! (built-in, Maple, MCP, CUA, external agents, and extensions) so no tool can
//! exceed the context budget without spilling its complete output to the task's
//! private spill directory. Tools that already stay within budget pass through
//! untouched; any tool that exceeds the byte or line ceiling is middle-cut
//! (preserving head and tail) and saved to disk with a path the model can open
//! with `read` or `grep`.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pi_agent_core::AfterToolCallResult;
use pi_ai::Content;
use pi_coding_agent::extensions::{Extension, ExtensionContext, ToolResult, extension};
use pi_coding_agent::tools::{truncate_middle, write_output_file, write_output_file_in};
use serde_json::{Value, json};

/// Hard ceiling for any tool result text before the universal spiller steps in.
/// Leaves ~2 KiB of headroom above Pi's 50 KiB built-in tools (`bash`, `read`,
/// `grep`, `find`, `ls`) so their own notices fit without double-spilling,
/// while still enforcing an unconditional upper bound on every tool.
pub(crate) const TOOL_OUTPUT_MAX_BYTES: usize = 52 * 1024;
/// Byte budget for the head+tail preview kept inline when spilling, leaving
/// room for the header and spill-path notice inside [`TOOL_OUTPUT_MAX_BYTES`].
pub(crate) const TOOL_OUTPUT_PREVIEW_BYTES: usize = 48 * 1024;
/// Hard line ceiling before spilling (50 lines of headroom above Pi's 2,000-line
/// built-in tools).
pub(crate) const TOOL_OUTPUT_MAX_LINES: usize = 2_050;
/// Line budget kept inline (head + tail) when spilling due to line count.
pub(crate) const TOOL_OUTPUT_PREVIEW_LINES: usize = 2_000;

const MAX_TOOL_PREFIX_CHARS: usize = 32;

/// Outcome of bounding a piece of text with disk spillover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SpilledText {
    pub(crate) text: String,
    pub(crate) full_output_path: Option<PathBuf>,
}

/// Extension that unconditionally bounds every tool result's text content and
/// spills oversized outputs into `output_dir`.
pub(crate) fn output_spill_extension(output_dir: PathBuf) -> Arc<dyn Extension> {
    output_spill_extension_with_limits(
        output_dir,
        TOOL_OUTPUT_MAX_BYTES,
        TOOL_OUTPUT_PREVIEW_BYTES,
        TOOL_OUTPUT_MAX_LINES,
        TOOL_OUTPUT_PREVIEW_LINES,
    )
}

pub(crate) fn output_spill_extension_with_limits(
    output_dir: PathBuf,
    max_bytes: usize,
    preview_bytes: usize,
    max_lines: usize,
    preview_lines: usize,
) -> Arc<dyn Extension> {
    extension("maple-tool-output-spill", move |api| {
        let output_dir = output_dir.clone();
        api.on(move |event: ToolResult, _ctx: ExtensionContext| {
            let output_dir = output_dir.clone();
            async move {
                let combined = join_text_blocks(&event.content);
                if !exceeds_limits(&combined, max_bytes, max_lines) {
                    return Ok(None);
                }
                let prefix = spill_file_prefix(&event.tool_name);
                let spilled = tokio::task::spawn_blocking(move || {
                    bound_and_spill_text_with_limits(
                        &combined,
                        max_bytes,
                        preview_bytes,
                        max_lines,
                        preview_lines,
                        &prefix,
                        Some(&output_dir),
                    )
                })
                .await
                .map_err(|error| format!("Tool output spill worker failed: {error}"))?;
                let Some(spilled) = spilled else {
                    return Ok(None);
                };
                let content = std::iter::once(Content::text(spilled.text))
                    .chain(
                        event
                            .content
                            .into_iter()
                            .filter(|block| !matches!(block, Content::Text(_))),
                    )
                    .collect();
                let details =
                    merge_full_output_path(event.details, spilled.full_output_path.as_deref());
                Ok(Some(AfterToolCallResult {
                    content: Some(content),
                    details,
                    ..AfterToolCallResult::default()
                }))
            }
        });
    })
}

/// Bound `text` to Maple's universal limits, spilling the full text to
/// `output_dir` (or OS temp when `None`) if it exceeds the byte or line cap.
/// Returns `None` when `text` already fits within the limits.
pub(crate) fn bound_and_spill_text(
    text: &str,
    file_prefix: &str,
    output_dir: Option<&Path>,
) -> Option<SpilledText> {
    bound_and_spill_text_with_limits(
        text,
        TOOL_OUTPUT_MAX_BYTES,
        TOOL_OUTPUT_PREVIEW_BYTES,
        TOOL_OUTPUT_MAX_LINES,
        TOOL_OUTPUT_PREVIEW_LINES,
        file_prefix,
        output_dir,
    )
}

pub(crate) fn bound_and_spill_text_with_limits(
    text: &str,
    max_bytes: usize,
    preview_bytes: usize,
    max_lines: usize,
    preview_lines: usize,
    file_prefix: &str,
    output_dir: Option<&Path>,
) -> Option<SpilledText> {
    let total_bytes = text.len();
    let total_lines = count_lines(text);
    if total_bytes <= max_bytes && total_lines <= max_lines {
        return None;
    }

    let saved = save_output(output_dir, file_prefix, ".txt", text.as_bytes());
    let location = match &saved {
        Ok(path) => format!(
            "[Full output: {} (read it with offset/limit or grep)]",
            path.display()
        ),
        Err(error) => format!("[Could not save the full output: {error}]"),
    };

    let line_bounded;
    let candidate = if total_lines > max_lines && preview_lines >= 2 {
        line_bounded = truncate_middle_lines(text, preview_lines);
        line_bounded.as_str()
    } else {
        text
    };
    let preview = if candidate.len() > preview_bytes {
        truncate_middle(candidate, preview_bytes).content
    } else {
        candidate.to_string()
    };

    let tokens = total_bytes.div_ceil(4);
    let formatted = format!(
        "Warning: truncated output (original token count: {tokens})\nTotal output lines: {total_lines}\n\n{preview}\n\n{location}"
    );
    Some(SpilledText {
        text: formatted,
        full_output_path: saved.ok(),
    })
}

fn exceeds_limits(text: &str, max_bytes: usize, max_lines: usize) -> bool {
    text.len() > max_bytes || count_lines(text) > max_lines
}

fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.split('\n').count()
    }
}

/// Keep the first half and last half of lines, replacing the middle with a
/// line-omission marker.
fn truncate_middle_lines(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() <= max_lines || max_lines < 2 {
        return text.to_string();
    }
    let head_count = max_lines / 2;
    let tail_count = max_lines - head_count;
    let omitted = lines.len().saturating_sub(head_count + tail_count);
    let head = lines[..head_count].join("\n");
    let tail = lines[lines.len() - tail_count..].join("\n");
    format!("{head}\n…{omitted} lines truncated…\n{tail}")
}

fn join_text_blocks(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Sanitize a tool name into a safe spill filename prefix.
pub(crate) fn spill_file_prefix(tool_name: &str) -> String {
    let sanitized: String = tool_name
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
                ch
            } else {
                '_'
            }
        })
        .take(MAX_TOOL_PREFIX_CHARS)
        .collect();
    let trimmed = sanitized.trim_matches('_');
    if trimmed.is_empty() {
        "maple-tool".to_string()
    } else {
        format!("maple-tool-{trimmed}")
    }
}

fn merge_full_output_path(details: Option<Value>, path: Option<&Path>) -> Option<Value> {
    let path = path?;
    let value = Value::String(path.display().to_string());
    match details {
        Some(Value::Object(mut map)) => {
            map.insert("fullOutputPath".to_string(), value);
            Some(Value::Object(map))
        }
        None => Some(json!({ "fullOutputPath": value })),
        // Preserve non-object structured details untouched; the path is still in
        // the text notice.
        Some(other) => Some(other),
    }
}

fn save_output(
    dir: Option<&Path>,
    prefix: &str,
    extension: &str,
    data: &[u8],
) -> std::io::Result<PathBuf> {
    match dir {
        Some(dir) => write_output_file_in(dir, prefix, extension, data),
        None => write_output_file(prefix, extension, data),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pi_agent_core::AgentToolResult;
    use pi_ai::faux::FauxProvider;
    use pi_ai::{Message, Tool};
    use pi_coding_agent::session::SessionManager;
    use pi_coding_agent::{
        AgentSession, AgentSessionOptions, ModelRegistry, PromptOptions, StaticKeys,
    };
    use tempfile::tempdir;

    fn private_temp_dir() -> tempfile::TempDir {
        let dir = tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        dir
    }

    #[test]
    fn small_text_passes_through_without_spilling() {
        let dir = private_temp_dir();
        let result = bound_and_spill_text_with_limits(
            "hello\nworld",
            100,
            80,
            10,
            8,
            "maple-tool-test",
            Some(dir.path()),
        );
        assert!(result.is_none());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn oversized_bytes_spill_full_text_and_keep_head_and_tail() {
        let dir = private_temp_dir();
        let original = format!("HEADER_START\n{}\nFOOTER_END", "a".repeat(2_000));
        let spilled = bound_and_spill_text_with_limits(
            &original,
            500,
            200,
            100,
            80,
            "maple-tool-agent_status",
            Some(dir.path()),
        )
        .expect("should spill");

        let path = spilled.full_output_path.expect("should save file");
        assert!(path.starts_with(dir.path()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(spilled.text.contains("HEADER_START"));
        assert!(spilled.text.contains("FOOTER_END"));
        assert!(spilled.text.contains("chars truncated"));
        assert!(spilled.text.contains(&format!(
            "[Full output: {} (read it with offset/limit or grep)]",
            path.display()
        )));
    }

    #[test]
    fn oversized_lines_spill_full_text_even_when_bytes_fit() {
        let dir = private_temp_dir();
        let original = (1..=50)
            .map(|n| format!("line-{n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let spilled = bound_and_spill_text_with_limits(
            &original,
            50_000,
            40_000,
            20,
            10,
            "maple-tool-many_lines",
            Some(dir.path()),
        )
        .expect("should spill on line count");

        let path = spilled.full_output_path.expect("should save file");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        assert!(spilled.text.contains("line-1\n"));
        assert!(spilled.text.contains("…40 lines truncated…"));
        assert!(spilled.text.contains("\nline-50\n"));
        assert!(spilled.text.contains("Total output lines: 50"));
    }

    #[test]
    fn spill_prefix_sanitizes_tool_names() {
        assert_eq!(
            spill_file_prefix("mcp__server/weird:name"),
            "maple-tool-mcp__server_weird_name"
        );
        assert_eq!(spill_file_prefix("agent_status"), "maple-tool-agent_status");
        assert_eq!(spill_file_prefix("///"), "maple-tool");
    }

    #[test]
    fn merge_full_output_path_preserves_existing_details_keys() {
        let merged = merge_full_output_path(
            Some(json!({ "mapleExternalAgent": { "agentId": "codex-1" } })),
            Some(Path::new("/tmp/spill.txt")),
        )
        .unwrap();
        assert_eq!(merged["mapleExternalAgent"]["agentId"], "codex-1");
        assert_eq!(merged["fullOutputPath"], "/tmp/spill.txt");
    }

    #[tokio::test]
    async fn extension_spills_oversized_tool_result_and_preserves_images_and_details() {
        let dir = private_temp_dir();
        let full_text = format!("START\n{}\nEND", "x".repeat(1_000));
        let expected_full = full_text.clone();
        let tool = pi_agent_core::FnTool::new(
            Tool::new(
                "big_tool",
                "returns a big output",
                json!({"type": "object"}),
            ),
            move |_| {
                let full_text = full_text.clone();
                async move {
                    Ok(AgentToolResult {
                        content: vec![
                            Content::text(full_text),
                            Content::image("YWJj", "image/png"),
                        ],
                        details: Some(json!({ "custom": 42 })),
                        ..AgentToolResult::default()
                    })
                }
            },
        );
        let faux = FauxProvider::new();
        faux.push_tool_call("big_tool", json!({}));
        faux.push_text("done");
        let registry = ModelRegistry::new(Arc::new(StaticKeys::default()));
        registry.register_api("faux", Arc::new(faux.clone()));
        let mut options = AgentSessionOptions::new(
            dir.path(),
            "maple-test",
            SessionManager::in_memory(dir.path().to_string_lossy().into_owned()),
            registry,
        );
        options.model = Some(faux.model());
        options.builtin_tools = Some(Vec::new());
        options
            .tools
            .push(pi_coding_agent::extensions::RegisteredTool {
                tool: Arc::new(tool),
                prompt: Default::default(),
                active: true,
                extension: None,
            });
        options.extensions.push(output_spill_extension_with_limits(
            dir.path().to_path_buf(),
            300,
            160,
            100,
            80,
        ));

        let session = AgentSession::new(options).await.unwrap();
        session
            .prompt("run big_tool", PromptOptions::default())
            .await
            .unwrap();

        let requests = faux.requests();
        assert_eq!(requests.len(), 2);
        let tr = requests[1]
            .context
            .messages
            .iter()
            .find_map(|msg| match msg {
                Message::ToolResult(tr) => Some(tr),
                _ => None,
            })
            .expect("tool result seen by LLM");
        let text = join_text_blocks(&tr.content);
        assert!(text.contains("START"));
        assert!(text.contains("END"));
        assert!(text.contains("[Full output: "));
        assert!(
            tr.content
                .iter()
                .any(|block| matches!(block, Content::Image(_))),
            "image block must be preserved"
        );
        let details = tr.details.as_ref().expect("details preserved");
        assert_eq!(details["custom"], 42);
        let path = PathBuf::from(details["fullOutputPath"].as_str().unwrap());
        assert_eq!(std::fs::read_to_string(path).unwrap(), expected_full);
    }
}
