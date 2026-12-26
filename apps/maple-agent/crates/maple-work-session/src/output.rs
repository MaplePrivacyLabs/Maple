//! Bound what goes back to the model. The host decides whether it can
//! retain a larger result in the private project directory.
use pi_agent_core::AfterToolCallResult;
use pi_ai::Content;
use pi_coding_agent::extensions::{Extension, ExtensionContext, ToolResult, extension};
use pi_coding_agent::tools::truncate_middle;
use serde_json::Value;
use std::sync::Arc;

/// Hard ceiling for any tool result text before the universal spiller steps in.
/// Leaves ~2 KiB of headroom above Pi's 50 KiB built-in tools (`bash`, `read`,
/// `grep`, `find`, `ls`) so their own notices fit without double-spilling,
/// while still enforcing an unconditional upper bound on every tool.
pub const TOOL_OUTPUT_MAX_BYTES: usize = 52 * 1024;
/// Byte budget for the head+tail preview kept inline when spilling, leaving
/// room for the header and spill-path notice inside [`TOOL_OUTPUT_MAX_BYTES`].
pub const TOOL_OUTPUT_PREVIEW_BYTES: usize = 48 * 1024;
/// Hard line ceiling before spilling (50 lines of headroom above Pi's 2,000-line
/// built-in tools).
pub const TOOL_OUTPUT_MAX_LINES: usize = 2_050;
/// Line budget kept inline (head + tail) when spilling due to line count.
pub const TOOL_OUTPUT_PREVIEW_LINES: usize = 2_000;

#[derive(Clone, Copy)]
pub struct Limits {
    pub max_bytes: usize,
    pub preview_bytes: usize,
    pub max_lines: usize,
    pub preview_lines: usize,
}
pub const WORK: Limits = Limits {
    max_bytes: TOOL_OUTPUT_MAX_BYTES,
    preview_bytes: TOOL_OUTPUT_PREVIEW_BYTES,
    max_lines: TOOL_OUTPUT_MAX_LINES,
    preview_lines: TOOL_OUTPUT_PREVIEW_LINES,
};

pub struct Preview {
    pub header: String,
    pub text: String,
}
impl Limits {
    pub fn preview(self, text: &str) -> Option<Preview> {
        let Self {
            max_bytes,
            preview_bytes,
            max_lines,
            preview_lines,
        } = self;
        let total_bytes = text.len();
        let total_lines = count_lines(text);
        if total_bytes <= max_bytes && total_lines <= max_lines {
            return None;
        }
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
        Some(Preview {
            header: format!(
                "Warning: truncated output (original token count: {tokens})\nTotal output lines: {total_lines}"
            ),
            text: preview,
        })
    }
}

/// A chat with no workspace has no spill file or path to advertise.
pub fn inline() -> Arc<dyn Extension> {
    bounded(WORK, |_, _, p, _| {
        (format!("{}\n\n{}", p.header, p.text), None)
    })
}

/// The host may preserve the full output and update the tool's structured
/// details. Formatting an inline result and saving a file both happen off
/// the foreground executor. Only over-budget results cross this boundary.
pub fn bounded(
    limits: Limits,
    finish: impl Fn(&str, &str, Preview, Option<Value>) -> (String, Option<Value>)
    + Send
    + Sync
    + Clone
    + 'static,
) -> Arc<dyn Extension> {
    extension("maple-tool-output-spill", move |api| {
        let finish = finish.clone();
        api.on(move |event: ToolResult, _ctx: ExtensionContext| {
            let finish = finish.clone();
            async move {
                let combined = join_text_blocks(&event.content);
                if combined.len() <= limits.max_bytes && count_lines(&combined) <= limits.max_lines
                {
                    return Ok(None);
                }
                let result = tokio::task::spawn_blocking(move || {
                    let preview = limits.preview(&combined)?;
                    Some(finish(&event.tool_name, &combined, preview, event.details))
                })
                .await
                .map_err(|error| format!("Tool output spill worker failed: {error}"))?;
                let Some((text, details)) = result else {
                    return Ok(None);
                };
                let content = std::iter::once(Content::text(text))
                    .chain(
                        event
                            .content
                            .into_iter()
                            .filter(|block| !matches!(block, Content::Text(_))),
                    )
                    .collect();
                Ok(Some(AfterToolCallResult {
                    content: Some(content),
                    details,
                    ..Default::default()
                }))
            }
        });
    })
}

pub fn count_lines(text: &str) -> usize {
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

pub fn join_text_blocks(content: &[Content]) -> String {
    content
        .iter()
        .filter_map(|block| match block {
            Content::Text(text) => Some(text.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_limits_keep_unicode_boundaries_and_line_budget() {
        assert!(WORK.preview(&"x".repeat(WORK.max_bytes)).is_none());
        let bytes = WORK
            .preview(&format!("HEAD{}TAIL", "🌲".repeat(15_000)))
            .unwrap();
        assert!(bytes.text.starts_with("HEAD") && bytes.text.ends_with("TAIL"));
        assert!(bytes.text.len() < WORK.max_bytes);
        let lines = WORK
            .preview(&format!("HEAD\n{}TAIL", "é\n".repeat(2300)))
            .unwrap();
        assert!(lines.text.contains("lines truncated") && lines.text.ends_with("TAIL"));
        assert!(count_lines(&lines.text) <= WORK.max_lines);
    }
}
