//! `grep`: search file contents for a pattern, natively, where Pi runs ripgrep.
//!
//! The search follows ripgrep's rules as Pi runs it: patterns are Rust regular
//! expressions (ripgrep's syntax), hidden files are searched, ignore files are
//! respected, a file's search stops at a NUL byte, as it does for binary files, and
//! `glob` picks files the way ripgrep's `--glob` does. Matches come in path order, and
//! context lines are streamed in the same pass without rereading matched files.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use ignore::overrides::OverrideBuilder;
use pi_agent_core::{AgentTool, AgentToolResult, ToolError, ToolInvocation};
use pi_ai::{Content, Tool};
use regex::bytes::{Regex, RegexBuilder};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::path_utils::{
    PathLookup, find_existing, is_absence, local_entry, lookup_failure, try_read_candidates,
};
use super::truncate::{
    DEFAULT_MAX_BYTES, GREP_MAX_LINE_LENGTH, format_size, truncate_head, truncate_line,
};
use super::walk::{relative_slash_path, run_blocking, walker};

pub const GREP_SNIPPET: &str = "Search file contents for patterns (respects .gitignore)";
const DEFAULT_LIMIT: usize = 100;
/// The most of a matching or context line kept, far more than is shown.
const MAX_KEPT_LINE_BYTES: usize = 64 * 1024;

/// How `grep` checks its path. Replace it to check paths somewhere else; as in Pi, the
/// search itself runs on this machine.
#[async_trait]
pub trait GrepOperations: Send + Sync {
    /// Whether `path` is a folder. Fails with `ErrorKind::NotFound` when it does not
    /// exist so the tool tries fallback spellings.
    async fn is_directory(&self, path: &Path) -> std::io::Result<bool>;
    /// Ignored. Context lines come directly from the search pass.
    #[deprecated(note = "Ignored. Context lines come directly from the search pass.")]
    async fn read_file(&self, _path: &Path) -> std::io::Result<String> {
        Ok(String::new())
    }
}

/// Files on this machine.
pub struct LocalGrepOperations;

#[async_trait]
impl GrepOperations for LocalGrepOperations {
    async fn is_directory(&self, path: &Path) -> std::io::Result<bool> {
        Ok(tokio::fs::metadata(path).await?.is_dir())
    }
}

#[derive(Clone, Default)]
pub struct GrepToolOptions {
    /// How the path is checked; this machine when `None`.
    pub operations: Option<Arc<dyn GrepOperations>>,
}

pub struct GrepTool {
    declaration: Tool,
    cwd: PathBuf,
    operations: Arc<dyn GrepOperations>,
    is_custom_ops: bool,
    context: ToolContext,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GrepParams {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    glob: Option<String>,
    #[serde(default)]
    ignore_case: Option<bool>,
    #[serde(default)]
    literal: Option<bool>,
    #[serde(default)]
    context: Option<f64>,
    #[serde(default)]
    limit: Option<f64>,
}

/// Accumulated output of one streaming search, bounded in memory past `DEFAULT_MAX_BYTES`.
struct SearchOutput {
    output_lines: Vec<String>,
    /// Total formatted bytes including one newline per emitted line.
    output_bytes: usize,
    output_line_count: usize,
    match_count: usize,
    match_limit_reached: bool,
    lines_truncated: bool,
}

impl SearchOutput {
    fn new() -> Self {
        Self {
            output_lines: Vec::new(),
            output_bytes: 0,
            output_line_count: 0,
            match_count: 0,
            match_limit_reached: false,
            lines_truncated: false,
        }
    }

    fn push_line(&mut self, name: &str, line_number: usize, line_text: &str, is_match: bool) {
        // Strip only the line terminator's CR (from CRLF); a lone CR inside a line is content.
        let sanitized = line_text.strip_suffix('\r').unwrap_or(line_text);
        let (truncated_text, was_truncated) = truncate_line(sanitized, GREP_MAX_LINE_LENGTH);
        if was_truncated {
            self.lines_truncated = true;
        }
        let formatted = if is_match {
            format!("{name}:{line_number}: {truncated_text}")
        } else {
            format!("{name}-{line_number}- {truncated_text}")
        };
        if self.output_bytes.saturating_sub(1) <= DEFAULT_MAX_BYTES {
            self.output_lines.push(formatted.clone());
        }
        self.output_bytes += formatted.len() + 1;
        self.output_line_count += 1;
    }
}

struct SearchState {
    output: SearchOutput,
    limit_hit: bool,
    done: bool,
}

/// One search: a file, or a folder's files, up to `limit` matches with streaming context.
struct Search {
    root: PathBuf,
    is_directory: bool,
    regex: Regex,
    glob: Option<String>,
    context: usize,
    limit: usize,
}

fn decode_kept_line(line: &[u8]) -> String {
    let kept = &line[..line.len().min(MAX_KEPT_LINE_BYTES)];
    String::from_utf8_lossy(kept).into_owned()
}

/// Strip leading `./` (or `!./`) segments so relative globs match like ripgrep.
fn normalize_glob(glob: &str) -> String {
    let (negated, mut rest) = match glob.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, glob),
    };
    while let Some(stripped) = rest.strip_prefix("./") {
        rest = stripped;
    }
    if negated {
        format!("!{rest}")
    } else {
        rest.to_string()
    }
}

impl Search {
    fn run(&self, stop: &AtomicBool) -> Result<SearchOutput, String> {
        let mut state = SearchState {
            output: SearchOutput::new(),
            limit_hit: false,
            done: false,
        };
        if !self.is_directory {
            // A pipe or device is not read, so the search cannot hang on one.
            if std::fs::metadata(&self.root).is_ok_and(|metadata| metadata.is_file()) {
                self.search_file(&self.root, &mut state, stop);
            }
            return Ok(state.output);
        }
        let mut builder = walker(&self.root, ".rgignore", None);
        if let Some(glob) = &self.glob {
            let normalized = normalize_glob(glob);
            if !normalized.is_empty() && normalized != "!" {
                let mut overrides = OverrideBuilder::new(&self.root);
                overrides
                    .add(&normalized)
                    .map_err(|error| error.to_string())?;
                builder.overrides(overrides.build().map_err(|error| error.to_string())?);
            }
        }
        for entry in builder.build() {
            if state.done || stop.load(Ordering::Relaxed) {
                break;
            }
            // Entries that cannot be read are passed over.
            let Ok(entry) = entry else { continue };
            if entry.file_type().is_some_and(|kind| kind.is_file()) {
                self.search_file(entry.path(), &mut state, stop);
            }
        }
        Ok(state.output)
    }

    /// Streams matches and surrounding context lines from `path`. As in ripgrep, a NUL
    /// byte marks a binary file and ends its search.
    fn search_file(&self, path: &Path, state: &mut SearchState, stop: &AtomicBool) {
        let Ok(file) = File::open(path) else { return };
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut line = Vec::new();
        let mut line_number = 0usize;
        let name = format_path(path, &self.root, self.is_directory);

        let mut before: VecDeque<(usize, String)> = VecDeque::new();
        let mut last_emitted_line = 0usize;
        let mut trailing_end: Option<usize> = None;
        // Trailing context window for the match that hit `self.limit`, only in this file.
        let mut limit_trailing_end: Option<usize> = None;

        while !state.done {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            line_number += 1;
            if line.last() == Some(&b'\n') {
                line.pop();
            }
            if line.contains(&0) {
                return;
            }
            let is_match = self.regex.is_match(&line);

            if !state.limit_hit {
                if is_match {
                    for (ctx_line, ctx_text) in before.drain(..) {
                        if ctx_line > last_emitted_line {
                            state.output.push_line(&name, ctx_line, &ctx_text, false);
                            last_emitted_line = ctx_line;
                        }
                    }
                    let text = decode_kept_line(&line);
                    state.output.push_line(&name, line_number, &text, true);
                    last_emitted_line = line_number;
                    state.output.match_count += 1;
                    if self.context > 0 {
                        trailing_end = Some(line_number.saturating_add(self.context));
                    }
                    if state.output.match_count >= self.limit {
                        state.limit_hit = true;
                        limit_trailing_end = Some(line_number.saturating_add(self.context));
                        before.clear();
                    }
                } else if trailing_end.is_some_and(|end| line_number <= end) {
                    let text = decode_kept_line(&line);
                    state.output.push_line(&name, line_number, &text, false);
                    last_emitted_line = line_number;
                } else if self.context > 0 {
                    if before.len() == self.context {
                        before.pop_front();
                    }
                    before.push_back((line_number, decode_kept_line(&line)));
                }
            } else {
                let in_window = limit_trailing_end.is_some_and(|end| line_number <= end);
                if in_window && line_number > last_emitted_line {
                    // A match inside the last match's trailing context is shown as context.
                    let text = decode_kept_line(&line);
                    state.output.push_line(&name, line_number, &text, false);
                    last_emitted_line = line_number;
                }
                if is_match {
                    state.output.match_limit_reached = true;
                }
                if state.output.match_limit_reached
                    && !(in_window && limit_trailing_end.is_some_and(|end| line_number < end))
                {
                    state.done = true;
                    return;
                }
            }

            if line_number.is_multiple_of(4096) && stop.load(Ordering::Relaxed) {
                return;
            }
        }
    }
}

/// How a match's file is named: from the searched folder, or by its name when one
/// file was searched.
fn format_path(path: &Path, root: &Path, is_directory: bool) -> String {
    if is_directory
        && let Some(relative) = relative_slash_path(path, root).filter(|path| !path.is_empty())
    {
        return relative;
    }
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

enum GrepProbe {
    Entry,
    IsDir(bool),
}

impl GrepTool {
    pub fn new(cwd: impl Into<PathBuf>, options: GrepToolOptions, context: ToolContext) -> Self {
        let is_custom_ops = options.operations.is_some();
        Self {
            declaration: Tool::new(
                "grep",
                format!(
                    "Search file contents for a pattern. Returns matching lines with file paths and line numbers. Respects .gitignore. Output is truncated to {DEFAULT_LIMIT} matches or {}KB (whichever is hit first). Long lines are truncated to {GREP_MAX_LINE_LENGTH} chars.",
                    DEFAULT_MAX_BYTES / 1024
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "pattern": {
                            "type": "string",
                            "description": "Search pattern (regex or literal string)"
                        },
                        "path": {
                            "type": "string",
                            "description": "Directory or file to search (default: current directory)"
                        },
                        "glob": {
                            "type": "string",
                            "description": "Filter files by glob pattern relative to path, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"
                        },
                        "ignoreCase": {
                            "type": "boolean",
                            "description": "Case-insensitive search (default: false)"
                        },
                        "literal": {
                            "type": "boolean",
                            "description": "Treat pattern as literal string instead of regex (default: false)"
                        },
                        "context": {
                            "type": "number",
                            "description": "Number of lines to show before and after each match (default: 0)"
                        },
                        "limit": {
                            "type": "number",
                            "description": "Maximum number of matches to return (default: 100)"
                        }
                    },
                    "required": ["pattern"]
                }),
            ),
            cwd: cwd.into(),
            operations: options
                .operations
                .unwrap_or_else(|| Arc::new(LocalGrepOperations)),
            is_custom_ops,
            context,
        }
    }

    async fn grep(
        &self,
        params: GrepParams,
        cancel: &CancellationToken,
    ) -> Result<AgentToolResult, ToolError> {
        let cwd = self.context.cwd().unwrap_or_else(|| self.cwd.clone());
        let path = params.path.as_deref().filter(|path| !path.is_empty());
        let candidates = try_read_candidates(path.unwrap_or("."), &cwd)?;
        let lookup = if self.is_custom_ops {
            find_existing(
                candidates,
                |candidate| {
                    let ops = self.operations.clone();
                    async move {
                        ops.is_directory(&candidate)
                            .await
                            .map(|is_dir| Some(GrepProbe::IsDir(is_dir)))
                    }
                },
                cancel,
            )
            .await?
        } else {
            find_existing(
                candidates,
                |candidate| async move {
                    local_entry(candidate)
                        .await
                        .map(|opt| opt.map(|()| GrepProbe::Entry))
                },
                cancel,
            )
            .await?
        };
        if cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        let (candidate, probed_is_dir) = match lookup {
            PathLookup::Missing { candidate, .. } => {
                return Err(
                    format!("Path not found: {}", candidate.absolute_path.display()).into(),
                );
            }
            PathLookup::Failed { candidate, error } => {
                return Err(lookup_failure(&candidate, &error).into());
            }
            PathLookup::Found {
                candidate,
                answer: GrepProbe::IsDir(is_dir),
            } => (candidate, Some(is_dir)),
            PathLookup::Unchecked { candidate }
            | PathLookup::Found {
                candidate,
                answer: GrepProbe::Entry,
            } => (candidate, None),
        };
        let root = candidate.absolute_path.clone();
        let is_directory = match probed_is_dir {
            Some(is_dir) => is_dir,
            None => match self.operations.is_directory(&root).await {
                Ok(is_dir) => is_dir,
                Err(error) if is_absence(&error) => {
                    return Err(format!("Path not found: {}", root.display()).into());
                }
                Err(error) => return Err(lookup_failure(&candidate, &error).into()),
            },
        };
        if cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }

        let context = params
            .context
            .filter(|lines| lines.is_finite() && *lines > 0.0)
            .map_or(0, |lines| lines.floor().min(usize::MAX as f64) as usize);
        let limit = params
            .limit
            .filter(|limit| limit.is_finite())
            .map_or(DEFAULT_LIMIT, |limit| limit.floor().max(1.0) as usize);
        let pattern = if params.literal == Some(true) {
            regex::escape(&params.pattern)
        } else {
            params.pattern
        };
        let regex = RegexBuilder::new(&pattern)
            .case_insensitive(params.ignore_case == Some(true))
            .build()
            .map_err(|error| error.to_string())?;
        let search = Search {
            root,
            is_directory,
            regex,
            glob: params.glob.filter(|glob| !glob.is_empty()),
            context,
            limit,
        };
        let search_out = run_blocking(move |stop| search.run(stop)).await??;
        if search_out.match_count == 0 {
            return Ok(AgentToolResult::text("No matches found"));
        }

        // The match limit already caps the rows, so only bytes are limited here.
        let mut truncation = truncate_head(
            &search_out.output_lines.join("\n"),
            usize::MAX,
            DEFAULT_MAX_BYTES,
        );
        truncation.total_lines = search_out.output_line_count;
        truncation.total_bytes = search_out.output_bytes.saturating_sub(1);

        let mut output = truncation.content.clone();
        let mut details = Map::new();
        let mut notices = Vec::new();
        if search_out.match_limit_reached {
            notices.push(format!(
                "{limit} matches limit reached. Use limit={} for more, or refine pattern",
                limit.saturating_mul(2)
            ));
            details.insert("matchLimitReached".to_string(), json!(limit));
        }
        if truncation.truncated {
            notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
            details.insert("truncation".to_string(), json!(truncation));
        }
        if search_out.lines_truncated {
            notices.push(format!(
                "Some lines truncated to {GREP_MAX_LINE_LENGTH} chars. Use read tool to see full lines"
            ));
            details.insert("linesTruncated".to_string(), json!(true));
        }
        if !notices.is_empty() {
            output.push_str(&format!("\n\n[{}]", notices.join(". ")));
        }
        Ok(AgentToolResult {
            content: vec![Content::text(output)],
            details: (!details.is_empty()).then_some(Value::Object(details)),
            ..AgentToolResult::default()
        })
    }
}

#[async_trait]
impl AgentTool for GrepTool {
    fn declaration(&self) -> &Tool {
        &self.declaration
    }

    fn label(&self) -> &str {
        "grep"
    }

    async fn execute(&self, invocation: ToolInvocation) -> Result<AgentToolResult, ToolError> {
        let params: GrepParams = serde_json::from_value(invocation.args)
            .map_err(|error| format!("Invalid arguments: {error}"))?;
        if invocation.cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        let cancel = invocation.cancel.clone();
        tokio::select! {
            _ = invocation.cancel.cancelled() => Err("Operation aborted".into()),
            result = self.grep(params, &cancel) => result,
        }
    }
}
