//! `find`: files whose names match a glob, natively, where Pi runs fd.
//!
//! The search follows fd's rules as Pi runs it: hidden files are found, ignore files
//! are respected, a pattern without `/` matches names at any depth, a relative pattern
//! with `/` is anchored at the search folder, and a pattern without capitals ignores
//! case. Folders end with `/`. Results come in path order.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use globset::{GlobBuilder, GlobMatcher, GlobSetBuilder};
use pi_agent_core::{AgentTool, AgentToolResult, ToolError, ToolInvocation};
use pi_ai::{Content, Tool};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio_util::sync::CancellationToken;

use super::ToolContext;
use super::path_utils::{
    PathLookup, find_existing, local_entry, lookup_failure, try_read_candidates,
};
use super::truncate::{DEFAULT_MAX_BYTES, format_size, truncate_head};
use super::walk::{relative_slash_path, run_blocking, walker};

pub const FIND_SNIPPET: &str = "Find files by glob pattern (respects .gitignore)";
const DEFAULT_LIMIT: usize = 1000;
/// Left out of every search, as Pi asks of custom operations.
const IGNORED: [&str; 2] = ["**/node_modules/**", "**/.git/**"];

/// What a search leaves out and how much it returns.
#[derive(Clone, Debug)]
pub struct FindGlobOptions {
    /// Globs of paths, from the search folder, to leave out.
    pub ignore: Vec<String>,
    /// The most paths to return.
    pub limit: usize,
}

/// Where `find` searches. Replace it to search somewhere else, for example over SSH.
#[async_trait]
pub trait FindOperations: Send + Sync {
    async fn exists(&self, path: &Path) -> bool;
    /// Paths under `search_path` that match `pattern`, from it or absolute, at most
    /// `options.limit`. Folders end with `/`.
    async fn glob(
        &self,
        pattern: &str,
        search_path: &Path,
        options: &FindGlobOptions,
    ) -> io::Result<Vec<String>>;
}

/// Files on this machine.
pub struct LocalFindOperations;

#[async_trait]
impl FindOperations for LocalFindOperations {
    async fn exists(&self, path: &Path) -> bool {
        tokio::fs::try_exists(path).await.unwrap_or(false)
    }

    async fn glob(
        &self,
        pattern: &str,
        search_path: &Path,
        options: &FindGlobOptions,
    ) -> io::Result<Vec<String>> {
        let pattern = pattern.to_string();
        let root = search_path.to_path_buf();
        let options = options.clone();
        run_blocking(move |stop| find_files(&pattern, &root, &options, stop)).await?
    }
}

fn invalid_glob(error: globset::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, error.to_string())
}

fn find_files(
    pattern: &str,
    root: &Path,
    options: &FindGlobOptions,
    stop: &AtomicBool,
) -> io::Result<Vec<String>> {
    if !root.is_dir() {
        return Err(io::Error::other(format!(
            "Not a directory: {}",
            root.display()
        )));
    }
    let matcher = PatternMatcher::new(pattern)?;
    let mut skip = GlobSetBuilder::new();
    for glob in &options.ignore {
        skip.add(
            GlobBuilder::new(glob)
                .literal_separator(true)
                .build()
                .map_err(invalid_glob)?,
        );
    }
    let skip = skip.build().map_err(invalid_glob)?;
    let mut found = Vec::new();
    for entry in walker(root, ".fdignore", Some(skip)).build() {
        if found.len() >= options.limit || stop.load(Ordering::Relaxed) {
            break;
        }
        // Entries that cannot be read are passed over.
        let Ok(entry) = entry else { continue };
        if entry.depth() == 0 {
            continue;
        }
        let Some(relative) = relative_slash_path(entry.path(), root) else {
            continue;
        };
        if matcher.is_match(entry.path(), &relative) {
            if entry.file_type().is_some_and(|kind| kind.is_dir()) {
                found.push(format!("{relative}/"));
            } else {
                found.push(relative);
            }
        }
    }
    Ok(found)
}

/// What a pattern is matched against.
enum Target {
    Name,
    PathFromRoot,
    AbsolutePath,
}

/// fd's matching of a glob.
struct PatternMatcher {
    glob: GlobMatcher,
    target: Target,
}

impl PatternMatcher {
    fn new(pattern: &str) -> io::Result<Self> {
        Self::new_for_platform(pattern, cfg!(windows))
    }

    fn new_for_platform(pattern: &str, is_windows: bool) -> io::Result<Self> {
        // On Windows `\` is a path separator; on POSIX it stays a glob escape character.
        let owned = if is_windows {
            pattern.replace('\\', "/")
        } else {
            pattern.to_string()
        };
        // Strip repeated leading `./` segments.
        let mut pattern = owned.as_str();
        while let Some(rest) = pattern.strip_prefix("./") {
            pattern = rest;
        }
        let is_windows_drive = is_windows
            && pattern.len() >= 3
            && pattern.as_bytes()[0].is_ascii_alphabetic()
            && &pattern.as_bytes()[1..3] == b":/";
        // Trailing `/**` becomes `/**/*` so `src/**` (and `/root/src/**`) does not match
        // the directory itself.
        let rewrite_subtree = |pattern: &str| match pattern.strip_suffix("/**") {
            Some(prefix) => format!("{prefix}/**/*"),
            None => pattern.to_string(),
        };
        let (glob, target) = if !pattern.contains('/') {
            (pattern.to_string(), Target::Name)
        } else if pattern.starts_with('/') || is_windows_drive || Path::new(pattern).is_absolute() {
            (rewrite_subtree(pattern), Target::AbsolutePath)
        } else {
            // Relative path patterns are anchored at the search directory (like grep's
            // glob).
            (rewrite_subtree(pattern), Target::PathFromRoot)
        };
        let glob = GlobBuilder::new(&glob)
            .literal_separator(true)
            // fd's smart case: a pattern without capitals ignores case.
            .case_insensitive(!pattern.chars().any(char::is_uppercase))
            .build()
            .map_err(invalid_glob)?;
        Ok(Self {
            glob: glob.compile_matcher(),
            target,
        })
    }

    fn is_match(&self, path: &Path, from_root: &str) -> bool {
        match self.target {
            Target::Name => path
                .file_name()
                .is_some_and(|name| self.glob.is_match(name)),
            Target::PathFromRoot => self.glob.is_match(from_root),
            Target::AbsolutePath => self.glob.is_match(path),
        }
    }
}

/// A result as a path from the search folder, with `/` between its parts. A folder
/// keeps its trailing `/`.
fn relativize(result: &str, search_path: &Path) -> String {
    let folder = result.ends_with('/') || (cfg!(windows) && result.ends_with('\\'));
    let path = Path::new(result);
    let relative = if path.is_absolute() {
        relative_slash_path(path, search_path).unwrap_or_else(|| result.to_string())
    } else if cfg!(windows) {
        result.replace('\\', "/")
    } else {
        result.to_string()
    };
    if folder && !relative.ends_with('/') {
        format!("{relative}/")
    } else {
        relative
    }
}

#[derive(Clone, Default)]
pub struct FindToolOptions {
    /// Where to search; this machine when `None`.
    pub operations: Option<Arc<dyn FindOperations>>,
}

pub struct FindTool {
    declaration: Tool,
    cwd: PathBuf,
    operations: Arc<dyn FindOperations>,
    is_custom_ops: bool,
    context: ToolContext,
}

#[derive(Deserialize)]
struct FindParams {
    pattern: String,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    limit: Option<f64>,
}

impl FindTool {
    pub fn new(cwd: impl Into<PathBuf>, options: FindToolOptions, context: ToolContext) -> Self {
        let is_custom_ops = options.operations.is_some();
        Self {
            declaration: Tool::new(
                "find",
                format!(
                    "Search for files by glob pattern. Returns matching file paths relative to the search directory. Respects .gitignore. Output is truncated to {DEFAULT_LIMIT} results or {}KB (whichever is hit first).",
                    DEFAULT_MAX_BYTES / 1024
                ),
                json!({
                    "type": "object",
                    "properties": {
                        "pattern": {
                            "type": "string",
                            "description": "Glob pattern relative to the search directory, e.g. 'src/**/*.ts'. Without '/', e.g. '*.ts', it matches file names at any depth"
                        },
                        "path": {
                            "type": "string",
                            "description": "Directory to search in (default: current directory)"
                        },
                        "limit": {
                            "type": "number",
                            "description": "Maximum number of results (default: 1000)"
                        }
                    },
                    "required": ["pattern"]
                }),
            ),
            cwd: cwd.into(),
            operations: options
                .operations
                .unwrap_or_else(|| Arc::new(LocalFindOperations)),
            is_custom_ops,
            context,
        }
    }

    async fn find(
        &self,
        params: FindParams,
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
                    async move { Ok(ops.exists(&candidate).await.then_some(())) }
                },
                cancel,
            )
            .await?
        } else {
            find_existing(candidates, local_entry, cancel).await?
        };
        if cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        let (root, checked_exists) = match lookup {
            PathLookup::Failed { candidate, error } => {
                return Err(lookup_failure(&candidate, &error).into());
            }
            PathLookup::Missing { candidate, .. } => {
                return Err(
                    format!("Path not found: {}", candidate.absolute_path.display()).into(),
                );
            }
            PathLookup::Found { candidate, .. } => (candidate.absolute_path, self.is_custom_ops),
            PathLookup::Unchecked { candidate } => (candidate.absolute_path, false),
        };
        let limit = params
            .limit
            .filter(|limit| limit.is_finite())
            .map_or(DEFAULT_LIMIT, |limit| limit.floor().max(1.0) as usize);
        if !checked_exists && !self.operations.exists(&root).await {
            return Err(format!("Path not found: {}", root.display()).into());
        }
        if cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        // Request one result past the limit to tell "exactly N" apart from "more than N".
        let options = FindGlobOptions {
            ignore: IGNORED.iter().map(|glob| glob.to_string()).collect(),
            limit: limit.saturating_add(1),
        };
        let results = self
            .operations
            .glob(&params.pattern, &root, &options)
            .await?;
        if results.is_empty() {
            return Ok(AgentToolResult::text("No files found matching pattern"));
        }

        let result_limit_reached = results.len() > limit;
        let mut stored_results = Vec::new();
        let mut output_bytes = 0usize;
        let mut result_count = 0usize;
        for result in results.iter().take(limit) {
            let rel = relativize(result, &root);
            if output_bytes.saturating_sub(1) <= DEFAULT_MAX_BYTES {
                stored_results.push(rel.clone());
            }
            output_bytes += rel.len() + 1;
            result_count += 1;
        }

        // The result limit already caps the lines, so only bytes are limited here.
        let mut truncation =
            truncate_head(&stored_results.join("\n"), usize::MAX, DEFAULT_MAX_BYTES);
        truncation.total_lines = result_count;
        truncation.total_bytes = output_bytes.saturating_sub(1);

        let mut output = truncation.content.clone();
        let mut details = Map::new();
        let mut notices = Vec::new();
        if result_limit_reached {
            notices.push(format!(
                "{limit} results limit reached. Use limit={} for more, or refine pattern",
                limit.saturating_mul(2)
            ));
            details.insert("resultLimitReached".to_string(), json!(limit));
        }
        if truncation.truncated {
            notices.push(format!("{} limit reached", format_size(DEFAULT_MAX_BYTES)));
            details.insert("truncation".to_string(), json!(truncation));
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
impl AgentTool for FindTool {
    fn declaration(&self) -> &Tool {
        &self.declaration
    }

    fn label(&self) -> &str {
        "find"
    }

    async fn execute(&self, invocation: ToolInvocation) -> Result<AgentToolResult, ToolError> {
        let params: FindParams = serde_json::from_value(invocation.args)
            .map_err(|error| format!("Invalid arguments: {error}"))?;
        if invocation.cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        let cancel = invocation.cancel.clone();
        tokio::select! {
            _ = invocation.cancel.cancelled() => Err("Operation aborted".into()),
            result = self.find(params, &cancel) => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_backslashes_and_repeated_dot_slash_normalize_correctly() {
        let win = PatternMatcher::new_for_platform(r"src\**\*.rs", true).unwrap();
        assert!(win.is_match(Path::new("/root/src/a/lib.rs"), "src/a/lib.rs"));
        assert!(!win.is_match(Path::new("/root/pkg/src/a/lib.rs"), "pkg/src/a/lib.rs"));

        let stripped = PatternMatcher::new_for_platform("././src/*.rs", false).unwrap();
        assert!(stripped.is_match(Path::new("/root/src/main.rs"), "src/main.rs"));
        assert!(!stripped.is_match(Path::new("/root/pkg/src/main.rs"), "pkg/src/main.rs"));

        // Trailing /** matches contents, not the directory itself (relative and absolute).
        let subtree = PatternMatcher::new_for_platform("src/**", false).unwrap();
        assert!(!subtree.is_match(Path::new("/root/src"), "src"));
        assert!(subtree.is_match(Path::new("/root/src/main.rs"), "src/main.rs"));

        let abs_subtree = PatternMatcher::new_for_platform("/root/src/**", false).unwrap();
        assert!(!abs_subtree.is_match(Path::new("/root/src"), "src"));
        assert!(abs_subtree.is_match(Path::new("/root/src/main.rs"), "src/main.rs"));
    }
}
