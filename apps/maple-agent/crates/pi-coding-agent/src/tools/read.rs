//! `read`: a text file, a page at a time, or an image as an attachment.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use pi_agent_core::{AgentTool, AgentToolResult, ToolError, ToolInvocation};
use pi_ai::{Content, Tool};
use serde::Deserialize;
use serde_json::json;
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio_util::sync::CancellationToken;

use super::image::{ImageResizeOptions, detect_supported_image_mime_type_from_file, process_image};
use super::output::decode_available;
use super::path_utils::{FileLookup, find_file, try_read_candidates};
use super::truncate::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, TruncationResult, format_size, truncate_head,
};
use super::{PREFER_STRICT, ToolContext};

pub const READ_SNIPPET: &str = "Read file contents";
pub const READ_GUIDELINES: [&str; 1] = ["Use read to examine files instead of cat or sed."];

/// Where files are read from. Replace it to read them somewhere else, for example over
/// SSH.
#[async_trait]
pub trait ReadOperations: Send + Sync {
    async fn read_file(&self, path: &Path) -> std::io::Result<Vec<u8>>;
    /// Fails when the file cannot be read. Return `ErrorKind::NotFound` for a missing
    /// path so the tool tries fallback spellings.
    async fn access(&self, path: &Path) -> std::io::Result<()>;
    /// The file's image type, or `None` for a file to read as text. Operations that
    /// cannot tell read every file as text.
    async fn detect_image_mime_type(&self, _path: &Path) -> std::io::Result<Option<String>> {
        Ok(None)
    }
    /// Stream file contents in chunks. When `Ok(Some(_))`, text files are read through
    /// the stream and only the lines that will be shown are kept in memory; otherwise
    /// `read_file` loads the whole file.
    async fn open_read_stream(
        &self,
        _path: &Path,
    ) -> std::io::Result<Option<Box<dyn AsyncRead + Unpin + Send>>> {
        Ok(None)
    }
}

/// Files on this machine.
pub struct LocalReadOperations;

#[async_trait]
impl ReadOperations for LocalReadOperations {
    async fn read_file(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        tokio::fs::read(path).await
    }

    async fn access(&self, path: &Path) -> std::io::Result<()> {
        tokio::fs::File::open(path).await.map(drop)
    }

    async fn detect_image_mime_type(&self, path: &Path) -> std::io::Result<Option<String>> {
        Ok(detect_supported_image_mime_type_from_file(path)
            .await?
            .map(str::to_string))
    }

    async fn open_read_stream(
        &self,
        path: &Path,
    ) -> std::io::Result<Option<Box<dyn AsyncRead + Unpin + Send>>> {
        let file = tokio::fs::File::open(path).await?;
        let meta = file.metadata().await?;
        // Regular files with non-zero size are capped at their initial size, so text
        // appended during the read is ignored and growing files terminate. Size-0 files
        // (such as /proc entries) and non-regular files read until EOF.
        if meta.is_file() && meta.len() > 0 {
            Ok(Some(Box::new(file.take(meta.len()))))
        } else {
            Ok(Some(Box::new(file)))
        }
    }
}

#[derive(Clone)]
pub struct ReadToolOptions {
    /// Resize images to fit inline image limits.
    pub auto_resize_images: bool,
    pub resize: ImageResizeOptions,
    /// Where files are read from; this machine when `None`.
    pub operations: Option<Arc<dyn ReadOperations>>,
}

impl Default for ReadToolOptions {
    fn default() -> Self {
        Self {
            auto_resize_images: true,
            resize: ImageResizeOptions::default(),
            operations: None,
        }
    }
}

pub struct ReadTool {
    declaration: Tool,
    cwd: PathBuf,
    options: ReadToolOptions,
    operations: Arc<dyn ReadOperations>,
    is_custom_ops: bool,
    context: ToolContext,
}

#[derive(Deserialize)]
struct ReadParams {
    path: String,
    #[serde(default)]
    offset: Option<f64>,
    #[serde(default)]
    limit: Option<f64>,
}

struct SelectedLines {
    total_file_lines: usize,
    truncation: TruncationResult,
    first_line_bytes: usize,
}

fn is_streamable_range(offset: Option<f64>, limit: Option<f64>) -> bool {
    offset.is_none_or(|o| o.is_finite() && o.fract() == 0.0)
        && limit.is_none_or(|l| l.is_finite() && l.fract() == 0.0 && l >= 0.0)
}

fn select_lines_from_buffer(
    bytes: &[u8],
    start_line: usize,
    limit: Option<usize>,
) -> SelectedLines {
    let text = String::from_utf8_lossy(bytes);
    let all_lines: Vec<&str> = text.split('\n').collect();
    let total_file_lines = all_lines.len();
    let selected = if start_line >= all_lines.len() {
        String::new()
    } else {
        match limit {
            Some(limit) => {
                let end = start_line.saturating_add(limit).min(all_lines.len());
                all_lines[start_line..end].join("\n")
            }
            None => all_lines[start_line..].join("\n"),
        }
    };
    let truncation = truncate_head(&selected, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES);
    let first_line_bytes = if truncation.first_line_exceeds_limit {
        all_lines.get(start_line).map_or(0, |line| line.len())
    } else {
        0
    };
    SelectedLines {
        total_file_lines,
        truncation,
        first_line_bytes,
    }
}

/// Select lines from a file read in chunks. Only lines `truncate_head` can show are
/// stored; the rest are counted so memory stays bounded.
async fn select_lines_from_stream(
    mut stream: Box<dyn AsyncRead + Unpin + Send>,
    start_line: usize,
    limit: Option<usize>,
    cancel: &CancellationToken,
) -> Result<SelectedLines, ToolError> {
    let end_line = limit.map(|l| start_line.saturating_add(l));
    let mut pending = Vec::new();
    let mut stored_lines: Vec<String> = Vec::new();
    let mut stored_bytes = 0usize;
    let mut stored_past_caps = false;
    let mut line = 0usize;
    let mut selected_lines = 0usize;
    let mut selected_bytes = 0usize;
    let mut first_line_bytes = 0usize;
    let mut last_line_empty = true;
    let mut pieces: Option<String> = Some(String::new());
    let mut line_bytes = 0usize;
    let mut line_has_text = false;

    let mut select = |text: &str| {
        let mut position = 0usize;
        let mut selection_start: Option<usize> = None;
        loop {
            let selected = line >= start_line && end_line.is_none_or(|end| line < end);
            if selected && selection_start.is_none() {
                selection_start = Some(position);
            }
            let newline = text[position..].find('\n').map(|rel| position + rel);
            let end = newline.unwrap_or(text.len());
            if selected && end > position {
                let piece = &text[position..end];
                line_has_text = true;
                if let Some(buf) = &mut pieces {
                    if line_bytes <= DEFAULT_MAX_BYTES {
                        buf.push_str(piece);
                    }
                    line_bytes += piece.len();
                }
            }
            let Some(nl) = newline else {
                break;
            };
            if selected {
                if let Some(text) = pieces.take() {
                    if selected_lines == 0 {
                        first_line_bytes = line_bytes;
                    }
                    if stored_lines.len() > DEFAULT_MAX_LINES || stored_bytes > DEFAULT_MAX_BYTES {
                        stored_past_caps = true;
                    }
                    stored_bytes += text.len() + usize::from(!stored_lines.is_empty());
                    stored_lines.push(text);
                }
                selected_lines += 1;
                last_line_empty = !line_has_text;
                pieces = if stored_past_caps {
                    None
                } else {
                    Some(String::new())
                };
                line_bytes = 0;
                line_has_text = false;

                if end_line == Some(line + 1)
                    && let Some(sel_start) = selection_start.take()
                {
                    selected_bytes += nl - sel_start;
                }
            }
            line += 1;
            position = nl + 1;
        }
        if let Some(sel_start) = selection_start {
            selected_bytes += text.len() - sel_start;
        }
    };

    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        if cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        let read = stream.read(&mut chunk).await?;
        if cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        if read == 0 {
            break;
        }
        pending.extend_from_slice(&chunk[..read]);
        let decoded = decode_available(&mut pending, false);
        if !decoded.is_empty() {
            select(&decoded);
        }
    }
    let decoded = decode_available(&mut pending, true);
    if !decoded.is_empty() {
        select(&decoded);
    }
    if line >= start_line && end_line.is_none_or(|end| line < end) {
        if let Some(text) = pieces.take() {
            if selected_lines == 0 {
                first_line_bytes = line_bytes;
            }
            stored_lines.push(text);
        }
        selected_lines += 1;
        last_line_empty = !line_has_text;
    }

    let mut truncation = truncate_head(
        &stored_lines.join("\n"),
        DEFAULT_MAX_LINES,
        DEFAULT_MAX_BYTES,
    );
    truncation.total_lines = if selected_bytes == 0 {
        0
    } else {
        selected_lines.saturating_sub(usize::from(last_line_empty))
    };
    truncation.total_bytes = selected_bytes;
    Ok(SelectedLines {
        total_file_lines: line + 1,
        first_line_bytes: if truncation.first_line_exceeds_limit {
            first_line_bytes
        } else {
            0
        },
        truncation,
    })
}

impl ReadTool {
    pub fn new(cwd: impl Into<PathBuf>, options: ReadToolOptions, context: ToolContext) -> Self {
        let is_custom_ops = options.operations.is_some();
        let operations = options
            .operations
            .clone()
            .unwrap_or_else(|| Arc::new(LocalReadOperations));
        Self {
            declaration: Tool::new(
                "read",
                format!(
                    "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are sent as attachments. For text files, output is truncated to {DEFAULT_MAX_LINES} lines or {}KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete.",
                    DEFAULT_MAX_BYTES / 1024
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "path": {
                            "type": "string",
                            "description": "Path to the file to read (relative or absolute)"
                        },
                        "offset": {
                            "type": "number",
                            "description": "Line number to start reading from (1-indexed)"
                        },
                        "limit": { "type": "number", "description": "Maximum number of lines to read" }
                    },
                    "required": ["path"]
                }),
            )
            .with_constrained_sampling(PREFER_STRICT),
            cwd: cwd.into(),
            options,
            operations,
            is_custom_ops,
            context,
        }
    }

    async fn read(
        &self,
        params: ReadParams,
        cancel: &CancellationToken,
    ) -> Result<AgentToolResult, ToolError> {
        let cwd = self.context.cwd().unwrap_or_else(|| self.cwd.clone());
        let candidates = try_read_candidates(&params.path, &cwd)?;
        let lookup = find_file(
            candidates,
            |candidate| {
                let ops = self.operations.clone();
                async move { ops.access(&candidate).await }
            },
            self.is_custom_ops,
            cancel,
        )
        .await?;
        let candidate = match lookup {
            FileLookup::Ok(candidate) => candidate,
            FileLookup::Failed { candidate, error } => {
                return Err(format!(
                    "Could not read {}: {error}",
                    candidate.absolute_path.display()
                )
                .into());
            }
        };
        let path = &candidate.absolute_path;
        let shown = &candidate.spelling;
        let mime_type = self.operations.detect_image_mime_type(path).await?;

        if let Some(mime_type) = mime_type {
            let bytes = self.operations.read_file(path).await?;
            let (auto_resize, resize) =
                (self.options.auto_resize_images, self.options.resize.clone());
            let processed = {
                let mime_type = mime_type.clone();
                tokio::task::spawn_blocking(move || {
                    process_image(&bytes, &mime_type, auto_resize, &resize)
                })
                .await?
            };
            let (content, details) = match processed {
                Ok(image) => {
                    let mut note = format!("Read image file {shown} [{}]", image.mime_type);
                    for line in &image.hints {
                        note.push('\n');
                        note.push_str(line);
                    }
                    let details = self
                        .context
                        .model()
                        .filter(|model| !model.supports_images())
                        .map(|model| json!({ "imageUnsupportedByModel": model.id }));
                    (
                        vec![
                            Content::text(note),
                            Content::image(image.data, image.mime_type),
                        ],
                        details,
                    )
                }
                Err(message) => {
                    let note = format!("Read image file {shown} [{mime_type}]\n{message}");
                    (vec![Content::text(note)], None)
                }
            };
            return Ok(AgentToolResult {
                content,
                details,
                ..AgentToolResult::default()
            });
        }

        let start = params
            .offset
            .filter(|offset| *offset > 0.0)
            .map_or(0, |offset| (offset - 1.0).max(0.0) as usize);
        let start_display = start + 1;
        let limit = params.limit.map(|limit| limit.max(0.0) as usize);

        let selected = if is_streamable_range(params.offset, params.limit)
            && let Some(stream) = self.operations.open_read_stream(path).await?
        {
            select_lines_from_stream(stream, start, limit, cancel).await?
        } else {
            let bytes = self.operations.read_file(path).await?;
            select_lines_from_buffer(&bytes, start, limit)
        };

        let SelectedLines {
            total_file_lines,
            truncation,
            first_line_bytes,
        } = selected;
        if start >= total_file_lines {
            return Err(format!(
                "Offset {} is beyond end of file ({total_file_lines} lines total)",
                params.offset.unwrap_or_default(),
            )
            .into());
        }
        let user_limited_lines =
            limit.map(|limit| start.saturating_add(limit).min(total_file_lines) - start);
        let mut details = None;
        let output = if truncation.first_line_exceeds_limit {
            let size = format_size(first_line_bytes);
            details = Some(json!({ "truncation": truncation }));
            format!(
                "[Line {start_display} is {size}, exceeds {} limit. Use bash: sed -n '{start_display}p' {shown} | head -c {DEFAULT_MAX_BYTES}]",
                format_size(DEFAULT_MAX_BYTES),
            )
        } else if truncation.truncated {
            let end_display = start_display + truncation.output_lines - 1;
            let next = end_display + 1;
            let note = if truncation.truncated_by == Some(TruncatedBy::Lines) {
                format!(
                    "\n\n[Showing lines {start_display}-{end_display} of {total_file_lines}. Use offset={next} to continue.]"
                )
            } else {
                format!(
                    "\n\n[Showing lines {start_display}-{end_display} of {total_file_lines} ({} limit). Use offset={next} to continue.]",
                    format_size(DEFAULT_MAX_BYTES)
                )
            };
            let output = format!("{}{note}", truncation.content);
            details = Some(json!({ "truncation": truncation }));
            output
        } else if let Some(limited) =
            user_limited_lines.filter(|limited| start + limited < total_file_lines)
        {
            let remaining = total_file_lines - (start + limited);
            format!(
                "{}\n\n[{remaining} more lines in file. Use offset={} to continue.]",
                truncation.content,
                start + limited + 1
            )
        } else {
            truncation.content
        };
        Ok(AgentToolResult {
            content: vec![Content::text(output)],
            details,
            ..AgentToolResult::default()
        })
    }
}

#[async_trait]
impl AgentTool for ReadTool {
    fn declaration(&self) -> &Tool {
        &self.declaration
    }

    fn label(&self) -> &str {
        "read"
    }

    async fn execute(&self, invocation: ToolInvocation) -> Result<AgentToolResult, ToolError> {
        let params: ReadParams = serde_json::from_value(invocation.args)
            .map_err(|error| format!("Invalid arguments: {error}"))?;
        if invocation.cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        let cancel = invocation.cancel.clone();
        tokio::select! {
            _ = invocation.cancel.cancelled() => Err("Operation aborted".into()),
            result = self.read(params, &cancel) => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    /// Yields `data` one chunk of `step` bytes at a time, to test UTF-8 and newline splits.
    struct ChunkedReader {
        data: Vec<u8>,
        pos: usize,
        step: usize,
    }

    impl AsyncRead for ChunkedReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if self.pos >= self.data.len() {
                return Poll::Ready(Ok(()));
            }
            let end = (self.pos + self.step)
                .min(self.data.len())
                .min(self.pos + buf.remaining());
            buf.put_slice(&self.data[self.pos..end]);
            self.pos = end;
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn streaming_selection_matches_buffer_selection_across_edge_cases() {
        let long_line = "x".repeat(DEFAULT_MAX_BYTES + 200);
        let many_lines = (1..=2050)
            .map(|i| format!("line-{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let boundary_empty = format!("{}\n\n", "a".repeat(DEFAULT_MAX_BYTES));
        struct Case {
            label: &'static str,
            bytes: Vec<u8>,
            start: usize,
            limit: Option<usize>,
            step: usize,
        }
        let case = |label, bytes, start, limit, step| Case {
            label,
            bytes,
            start,
            limit,
            step,
        };
        let cases = vec![
            case("empty", b"".to_vec(), 0, None, 1),
            case("trailing newline", b"a\nb\n".to_vec(), 0, None, 1),
            case(
                "trailing newline limited",
                b"a\nb\n".to_vec(),
                0,
                Some(2),
                1,
            ),
            case(
                "crlf and bom",
                "\u{FEFF}a\r\nb\r\n".as_bytes().to_vec(),
                0,
                None,
                1,
            ),
            case(
                "utf8 split",
                "héllo€\nworld😀\n".as_bytes().to_vec(),
                0,
                None,
                1,
            ),
            case("invalid utf8", b"ok\xffbad\nend".to_vec(), 0, None, 1),
            case("2050 lines", many_lines.into_bytes(), 0, None, 1024),
            case("offset+limit", b"1\n2\n3\n4\n5".to_vec(), 2, Some(2), 1),
            case("first line over cap", long_line.into_bytes(), 0, None, 4096),
            case(
                "50kb + blank line",
                boundary_empty.into_bytes(),
                0,
                None,
                4096,
            ),
        ];

        for Case {
            label,
            bytes,
            start,
            limit,
            step,
        } in cases
        {
            let expected = select_lines_from_buffer(&bytes, start, limit);
            let reader: Box<dyn AsyncRead + Unpin + Send> = Box::new(ChunkedReader {
                data: bytes,
                pos: 0,
                step,
            });
            let actual = select_lines_from_stream(reader, start, limit, &CancellationToken::new())
                .await
                .unwrap();
            assert_eq!(
                actual.total_file_lines, expected.total_file_lines,
                "{label}"
            );
            assert_eq!(
                actual.first_line_bytes, expected.first_line_bytes,
                "{label}"
            );
            assert_eq!(actual.truncation, expected.truncation, "{label}");
        }
    }
}
