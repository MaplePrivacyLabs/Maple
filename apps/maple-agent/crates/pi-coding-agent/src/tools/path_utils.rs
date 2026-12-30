//! Paths the model writes, resolved against the session's folder.
//!
//! Models paste paths from many places, so `~` is the home folder, `file://` URLs are
//! paths, and on Windows a Git Bash path such as `/c/Users` is a drive path. Leading `@`
//! and Unicode spaces stay as written so `write` preserves them; tools that look up an
//! existing file try the path as written first, then macOS screenshot and plain-space
//! variants.

use std::collections::HashSet;
use std::future::Future;
use std::io;
use std::path::{Component, Path, PathBuf};

use pi_agent_core::ToolError;
use tokio_util::sync::CancellationToken;
use unicode_normalization::UnicodeNormalization;

const NARROW_NO_BREAK_SPACE: char = '\u{202F}';

fn is_unicode_space(c: char) -> bool {
    matches!(
        c,
        '\u{00A0}' | '\u{2000}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}'
    )
}

fn replace_unicode_spaces(path: &str) -> String {
    path.chars()
        .map(|c| if is_unicode_space(c) { ' ' } else { c })
        .collect()
}

/// `path` with `~` expanded and `file://` URLs converted, returning an error for
/// invalid `file://` URLs as Node's `fileURLToPath` does.
pub(crate) fn try_expand_path(path: &str) -> Result<PathBuf, String> {
    let mut normalized = path.to_string();
    if cfg!(windows) {
        normalized = windows_shell_path(&normalized);
    }
    if let Some(home) = std::env::home_dir() {
        if normalized == "~" {
            return Ok(home);
        }
        if let Some(rest) = normalized
            .strip_prefix("~/")
            .or_else(|| normalized.strip_prefix("~\\").filter(|_| cfg!(windows)))
        {
            return Ok(home.join(rest));
        }
    }
    if normalized.starts_with("file://") {
        return parse_file_url(&normalized, cfg!(windows));
    }
    Ok(PathBuf::from(normalized))
}

/// `path` with `~` expanded, otherwise as written.
pub fn expand_path(path: &str) -> PathBuf {
    try_expand_path(path).unwrap_or_else(|_| PathBuf::from(path))
}

/// `path` resolved against `cwd`, as written, rejecting invalid `file://` URLs.
pub(crate) fn try_resolve_to_cwd(path: &str, cwd: &Path) -> Result<PathBuf, String> {
    let expanded = try_expand_path(path)?;
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    };
    Ok(normalize_lexically(&joined))
}

/// `path` resolved against `cwd`, as written, with `.` and `..` folded away.
pub fn resolve_to_cwd(path: &str, cwd: &Path) -> PathBuf {
    let expanded = expand_path(path);
    let joined = if expanded.is_absolute() {
        expanded
    } else {
        cwd.join(expanded)
    };
    normalize_lexically(&joined)
}

/// One spelling of a path a tool was given, and where it places.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PathCandidate {
    /// The spelling, relative or absolute as given (the path as written, or one varied from it).
    pub spelling: String,
    pub absolute_path: PathBuf,
}

/// Where a path given to a tool that needs an existing entry may name one, in the order
/// tried: the path as written, then its variants, then the path with its Unicode spaces
/// as plain ones and that path's variants. Only the given spelling is varied, never `cwd`
/// or the home folder; a `file://` URL's decoded path is varied per segment and written
/// back as a URL. Deduplicated by place; the first is always the path as written.
///
/// Rejects invalid `file://` URLs as upstream's `fileURLToPath` does.
pub(crate) fn try_read_candidates(
    file_path: &str,
    cwd: &Path,
) -> Result<Vec<PathCandidate>, String> {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();
    for spelling in spellings(file_path) {
        let absolute_path = try_resolve_to_cwd(&spelling, cwd)?;
        if seen.insert(absolute_path.clone()) {
            candidates.push(PathCandidate {
                spelling,
                absolute_path,
            });
        }
    }
    Ok(candidates)
}

fn spellings(file_path: &str) -> Vec<String> {
    if file_path.starts_with("file://") {
        let mut out = vec![file_path.to_string()];
        out.extend(url_forms(file_path));
        out
    } else {
        forms(file_path)
    }
}

/// The changed spellings of file URL `href`: the forms of its decoded path, segment by
/// segment, each segment written back percent-encoded (preserving `:` for Windows drives).
/// None for a malformed URL, which placing reports as before.
fn url_forms(href: &str) -> Vec<String> {
    let Some(after_scheme) = href.strip_prefix("file://") else {
        return Vec::new();
    };
    let (before_suffix, suffix) = match after_scheme.find(['?', '#']) {
        Some(index) => after_scheme.split_at(index),
        None => (after_scheme, ""),
    };
    let Some(slash) = before_suffix.find('/') else {
        return Vec::new();
    };
    let (authority, pathname) = before_suffix.split_at(slash);
    let mut names = Vec::new();
    for segment in pathname.split('/') {
        let Some(decoded) = percent_decode(segment) else {
            return Vec::new();
        };
        names.push(forms(&decoded));
    }
    let Some(first) = names.first() else {
        return Vec::new();
    };
    let form_count = first.len();
    let mut seen = HashSet::new();
    let mut changed = Vec::new();
    for form in 1..form_count {
        if names.iter().all(|name| name[form] == name[0]) {
            continue;
        }
        let encoded_path = names
            .iter()
            .map(|name| encode_uri_component_keep_colon(&name[form]))
            .collect::<Vec<_>>()
            .join("/");
        let candidate = format!("file://{authority}{encoded_path}{suffix}");
        if seen.insert(candidate.clone()) {
            changed.push(candidate);
        }
    }
    changed
}

/// `path`'s variants, then those of `path` with its Unicode spaces as plain ones: as many
/// for every path, in that order (repeats included), so a file URL's segments are varied
/// alike, form by form. Callers drop the repeats.
fn forms(path: &str) -> Vec<String> {
    let plain = replace_unicode_spaces(path);
    let mut out = Vec::with_capacity(10);
    out.extend(variants(path));
    out.extend(variants(&plain));
    out
}

/// `file_path` and the spellings macOS gives names a model types otherwise: a narrow
/// no-break space before AM/PM in screenshot names, decomposed (NFD) accents, and a curly
/// apostrophe.
fn variants(file_path: &str) -> [String; 5] {
    let decomposed: String = file_path.nfd().collect();
    let curly = file_path.replace('\'', "\u{2019}");
    let decomposed_curly = decomposed.replace('\'', "\u{2019}");
    [
        file_path.to_string(),
        am_pm_variant(file_path),
        decomposed,
        curly,
        decomposed_curly,
    ]
}

/// What [`find_existing`] found: `Unchecked` for a path with one spelling (nothing asked
/// yet), `Found` with the probe's answer, `Missing` when no spelling names an entry, or
/// `Failed` when a probe failed for another reason than absence.
pub(crate) enum PathLookup<T> {
    Unchecked {
        candidate: PathCandidate,
    },
    Found {
        candidate: PathCandidate,
        answer: T,
    },
    Missing {
        candidate: PathCandidate,
        absence: Option<io::Error>,
    },
    Failed {
        candidate: PathCandidate,
        error: io::Error,
    },
}

/// A failure saying a path names nothing: `ENOENT` (`ErrorKind::NotFound`). `ENOTDIR` is
/// not: a file where a folder was expected is an entry, and the lookup stops there.
pub(crate) fn is_absence(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound
}

/// A probe of the local filesystem: whether an entry is there by `lstat`, so a folder or
/// a dangling symlink named as written wins over a fallback spelling.
pub(crate) async fn local_entry(path: PathBuf) -> io::Result<Option<()>> {
    tokio::fs::symlink_metadata(&path).await.map(|_| Some(()))
}

/// The first of `candidates` that `probe` says names an entry, asked one at a time in
/// order. Fails with `"Operation aborted"` once `cancel` fires, before and after every
/// probe.
pub(crate) async fn find_existing<T, F, Fut>(
    candidates: Vec<PathCandidate>,
    mut probe: F,
    cancel: &CancellationToken,
) -> Result<PathLookup<T>, ToolError>
where
    F: FnMut(PathBuf) -> Fut,
    Fut: Future<Output = io::Result<Option<T>>>,
{
    if cancel.is_cancelled() {
        return Err("Operation aborted".into());
    }
    let mut iter = candidates.into_iter();
    let written = iter
        .next()
        .expect("read_candidates always returns at least one candidate");
    let rest: Vec<PathCandidate> = iter.collect();
    if rest.is_empty() {
        return Ok(PathLookup::Unchecked { candidate: written });
    }

    let mut absence: Option<io::Error> = None;
    for candidate in std::iter::once(written.clone()).chain(rest) {
        if cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        let outcome = probe(candidate.absolute_path.clone()).await;
        if cancel.is_cancelled() {
            return Err("Operation aborted".into());
        }
        match outcome {
            Ok(Some(answer)) => {
                return Ok(PathLookup::Found { candidate, answer });
            }
            Ok(None) => {}
            Err(error) => {
                if !is_absence(&error) {
                    return Ok(PathLookup::Failed { candidate, error });
                }
                if absence.is_none() {
                    absence = Some(error);
                }
            }
        }
    }
    Ok(PathLookup::Missing {
        candidate: written,
        absence,
    })
}

/// The file a tool that opens one works on, or what failed and on which spelling.
pub(crate) enum FileLookup {
    Ok(PathCandidate),
    Failed {
        candidate: PathCandidate,
        error: io::Error,
    },
}

/// The file `read` and `edit` work on: the first of `candidates` that names an entry,
/// asked of the local filesystem by `lstat` (`is_custom == false`) or of custom
/// operations through `access` (`is_custom == true`), then checked with `access` unless
/// that was the probe.
pub(crate) async fn find_file<F, Fut>(
    candidates: Vec<PathCandidate>,
    mut access: F,
    is_custom: bool,
    cancel: &CancellationToken,
) -> Result<FileLookup, ToolError>
where
    F: FnMut(PathBuf) -> Fut,
    Fut: Future<Output = io::Result<()>>,
{
    let lookup = if is_custom {
        find_existing(
            candidates,
            |path| {
                let fut = access(path);
                async move { fut.await.map(|()| Some(())) }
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
    match lookup {
        PathLookup::Failed { candidate, error } => Ok(FileLookup::Failed { candidate, error }),
        PathLookup::Missing { candidate, absence } => Ok(FileLookup::Failed {
            candidate,
            error: absence.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotFound, "not found")),
        }),
        PathLookup::Found { candidate, .. } if is_custom => Ok(FileLookup::Ok(candidate)),
        PathLookup::Unchecked { candidate } | PathLookup::Found { candidate, .. } => {
            match access(candidate.absolute_path.clone()).await {
                Ok(()) => Ok(FileLookup::Ok(candidate)),
                Err(error) => Ok(FileLookup::Failed { candidate, error }),
            }
        }
    }
}

/// The error a tool reports when asking about `candidate` failed for another reason than
/// its absence.
pub(crate) fn lookup_failure(candidate: &PathCandidate, error: &io::Error) -> String {
    format!(
        "Could not check {}: {error}",
        candidate.absolute_path.display()
    )
}

/// The first place of `path` in `cwd` that names a local entry (via `lstat`, stopping on
/// any non-`ENOENT` error so the caller's check reports it), else the path as written.
pub async fn resolve_read_path(path: &str, cwd: &Path) -> PathBuf {
    let Ok(candidates) = try_read_candidates(path, cwd) else {
        return resolve_to_cwd(path, cwd);
    };
    for candidate in &candidates {
        match tokio::fs::symlink_metadata(&candidate.absolute_path).await {
            Ok(_) => return candidate.absolute_path.clone(),
            Err(error) if !is_absence(&error) => return candidate.absolute_path.clone(),
            Err(_) => {}
        }
    }
    candidates[0].absolute_path.clone()
}

/// Key for comparing filesystem paths: resolved lexically, and case-folded on Windows.
/// Does not touch the filesystem; use [`resource_path_key`] when symlinks must compare
/// equal. Use only for comparison, never for display or filesystem access.
pub(crate) fn path_comparison_key(path: &Path) -> String {
    path_comparison_key_for_platform(path, cfg!(windows))
}

fn strip_windows_extended_prefix(raw: &str) -> String {
    if let Some(unc) = raw
        .strip_prefix(r"\\?\UNC\")
        .or_else(|| raw.strip_prefix(r"\\?\unc\"))
    {
        format!(r"\\{unc}")
    } else if let Some(rest) = raw.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        raw.to_string()
    }
}

fn windows_root_prefix(cwd_slashes: &str) -> Option<String> {
    let bytes = cwd_slashes.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        return Some(cwd_slashes[..2].to_string());
    }
    if let Some(after_unc) = cwd_slashes.strip_prefix("\\\\") {
        let mut parts = after_unc.split('\\').filter(|s| !s.is_empty());
        if let (Some(server), Some(share)) = (parts.next(), parts.next()) {
            return Some(format!("\\\\{server}\\{share}"));
        }
    }
    None
}

/// Platform-parameterized version of [`path_comparison_key`] for cross-platform tests.
pub(crate) fn path_comparison_key_for_platform(path: &Path, is_windows: bool) -> String {
    if is_windows && cfg!(windows) {
        let stripped = strip_windows_extended_prefix(&path.to_string_lossy());
        if let Ok(resolved) = std::path::absolute(&stripped) {
            let resolved_stripped = strip_windows_extended_prefix(&resolved.to_string_lossy());
            return normalize_windows_key(&resolved_stripped.replace('/', "\\"));
        }
    }
    let cwd = std::env::current_dir().ok();
    path_comparison_key_for_platform_with_cwd(path, cwd.as_deref(), is_windows)
}

fn path_comparison_key_for_platform_with_cwd(
    path: &Path,
    cwd: Option<&Path>,
    is_windows: bool,
) -> String {
    if is_windows {
        let stripped = strip_windows_extended_prefix(&path.to_string_lossy());
        let slashes = stripped.replace('/', "\\");
        let bytes = slashes.as_bytes();
        let is_drive_abs = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && bytes[2] == b'\\';
        let is_drive_rel =
            !is_drive_abs && bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':';
        let is_unc = slashes.starts_with("\\\\");
        let is_rooted = !is_unc && slashes.starts_with('\\');

        let cwd_slashes =
            cwd.map(|dir| strip_windows_extended_prefix(&dir.to_string_lossy()).replace('/', "\\"));

        let full = if is_drive_abs || is_unc {
            slashes
        } else if is_rooted {
            match cwd_slashes.as_deref().and_then(windows_root_prefix) {
                Some(root) => format!("{root}{slashes}"),
                None => slashes,
            }
        } else if is_drive_rel {
            let drive = bytes[0];
            let rel = &slashes[2..];
            if let Some(cwd_str) = cwd_slashes.as_deref()
                && cwd_str.len() >= 3
                && cwd_str.as_bytes()[0].eq_ignore_ascii_case(&drive)
                && &cwd_str.as_bytes()[1..3] == b":\\"
            {
                if rel.is_empty() {
                    cwd_str.to_string()
                } else if cwd_str.ends_with('\\') {
                    format!("{cwd_str}{rel}")
                } else {
                    format!("{cwd_str}\\{rel}")
                }
            } else {
                slashes
            }
        } else {
            match cwd_slashes.as_deref() {
                Some(cwd_str) if !cwd_str.is_empty() => {
                    if cwd_str.ends_with('\\') {
                        format!("{cwd_str}{slashes}")
                    } else {
                        format!("{cwd_str}\\{slashes}")
                    }
                }
                _ => slashes,
            }
        };
        return normalize_windows_key(&full);
    }

    let raw = path.to_string_lossy();
    let full = if raw.starts_with('/') {
        raw.into_owned()
    } else {
        match cwd.map(|dir| dir.to_string_lossy()) {
            Some(cwd_str) if !cwd_str.is_empty() => {
                if cwd_str.ends_with('/') {
                    format!("{cwd_str}{raw}")
                } else {
                    format!("{cwd_str}/{raw}")
                }
            }
            _ => raw.into_owned(),
        }
    };
    normalize_posix_key(&full)
}

fn normalize_posix_key(path: &str) -> String {
    let has_root = path.starts_with('/');
    let mut stack: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if stack.is_empty() {
                    if !has_root {
                        stack.push("..");
                    }
                } else if stack.last() == Some(&"..") {
                    stack.push("..");
                } else {
                    stack.pop();
                }
            }
            other => stack.push(other),
        }
    }
    if has_root {
        format!("/{}", stack.join("/"))
    } else {
        stack.join("/")
    }
}

fn normalize_windows_key(path: &str) -> String {
    let bytes = path.as_bytes();
    let (prefix, rest, has_root) =
        if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && &bytes[1..3] == b":\\" {
            let drive = (bytes[0] as char).to_ascii_lowercase();
            (format!("{drive}:\\"), &path[3..], true)
        } else if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = (bytes[0] as char).to_ascii_lowercase();
            (format!("{drive}:"), &path[2..], false)
        } else if let Some(after_unc) = path.strip_prefix("\\\\") {
            let mut parts = after_unc.split('\\').filter(|s| !s.is_empty());
            match (parts.next(), parts.next()) {
                (Some(server), Some(share)) => {
                    let prefix = format!("\\\\{}\\{}", server.to_lowercase(), share.to_lowercase());
                    let consumed: Vec<&str> = parts.collect();
                    let mut stack: Vec<String> = Vec::new();
                    for seg in consumed {
                        match seg {
                            "." => {}
                            ".." => {
                                stack.pop();
                            }
                            other => stack.push(other.to_lowercase()),
                        }
                    }
                    return if stack.is_empty() {
                        format!("{prefix}\\")
                    } else {
                        format!("{prefix}\\{}", stack.join("\\"))
                    };
                }
                _ => ("\\\\".to_string(), after_unc, true),
            }
        } else if let Some(after_slash) = path.strip_prefix('\\') {
            ("\\".to_string(), after_slash, true)
        } else {
            (String::new(), path, false)
        };

    let mut stack: Vec<String> = Vec::new();
    for segment in rest.split('\\') {
        match segment {
            "" | "." => {}
            ".." => {
                if stack.is_empty() {
                    if !has_root {
                        stack.push("..".to_string());
                    }
                } else if stack.last().map(String::as_str) == Some("..") {
                    stack.push("..".to_string());
                } else {
                    stack.pop();
                }
            }
            other => stack.push(other.to_lowercase()),
        }
    }
    if stack.is_empty() {
        prefix
    } else {
        format!("{prefix}{}", stack.join("\\"))
    }
}

/// True when both paths name the same location (see [`path_comparison_key`]).
pub(crate) fn paths_equal(a: &Path, b: &Path) -> bool {
    path_comparison_key(a) == path_comparison_key(b)
}

/// True when `child` is `parent` or inside it (see [`path_comparison_key`]).
pub(crate) fn is_path_within(parent: &Path, child: &Path) -> bool {
    is_path_within_for_platform(parent, child, cfg!(windows))
}

fn is_path_within_for_platform(parent: &Path, child: &Path, is_windows: bool) -> bool {
    let parent_key = path_comparison_key_for_platform(parent, is_windows);
    let child_key = path_comparison_key_for_platform(child, is_windows);
    if child_key == parent_key {
        return true;
    }
    let sep = if is_windows { '\\' } else { '/' };
    if parent_key.ends_with(sep) {
        child_key.starts_with(&parent_key)
    } else {
        child_key
            .strip_prefix(&parent_key)
            .is_some_and(|rest| rest.starts_with(sep))
    }
}

/// Key for deduplicating loaded resources and extensions: canonical (real) path when it
/// resolves, otherwise lexical, case-folded on Windows.
pub(crate) fn resource_path_key(path: &Path) -> String {
    let canonical = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    path_comparison_key(&canonical)
}

/// macOS writes "Screenshot 2024-01-01 at 10.00.00 AM.png" with a narrow no-break
/// space before AM or PM.
fn am_pm_variant(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut rest = path;
    while let Some(at) = rest.find(' ') {
        let after = &rest[at + 1..];
        let marker = after.get(..3).map(str::to_ascii_uppercase);
        out.push_str(&rest[..at]);
        if matches!(marker.as_deref(), Some("AM." | "PM.")) {
            out.push(NARROW_NO_BREAK_SPACE);
        } else {
            out.push(' ');
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Fold `.` and `..` without touching the disk, as Node's `path.resolve` does.
fn normalize_lexically(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push(component);
                }
            }
            other => out.push(other),
        }
    }
    out
}

/// `/c/Users`, `/mnt/c/Users` and `/cygdrive/c/Users` as `C:\Users`.
fn windows_shell_path(path: &str) -> String {
    if !path.starts_with('/') || path.starts_with("//") || path.contains('\\') {
        return path.to_string();
    }
    let rest = path
        .strip_prefix("/mnt/")
        .or_else(|| path.strip_prefix("/cygdrive/"))
        .unwrap_or(&path[1..]);
    let mut parts = rest.splitn(2, '/');
    let drive = parts.next().unwrap_or_default();
    let mut letters = drive.chars();
    match (letters.next(), letters.next()) {
        (Some(letter), None) if letter.is_ascii_alphabetic() => {
            let suffix = parts.next().unwrap_or_default().replace('/', "\\");
            format!("{}:\\{suffix}", letter.to_ascii_uppercase())
        }
        _ => path.to_string(),
    }
}

/// Convert a `file://` URL to a filesystem path, matching Node's `fileURLToPath`:
/// `?query` and `#fragment` are ignored, encoded path separators (`%2F`, plus `%5C` on
/// Windows) are rejected, POSIX rejects non-local hosts, and Windows requires a drive
/// root for local URLs or converts non-local hosts to UNC paths.
fn parse_file_url(url: &str, is_windows: bool) -> Result<PathBuf, String> {
    let rest = url
        .strip_prefix("file://")
        .ok_or_else(|| format!("Invalid file URL: {url}"))?;
    let before_query = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, pathname) = match before_query.find('/') {
        Some(slash) => before_query.split_at(slash),
        None if !before_query.is_empty() => (before_query, "/"),
        None => return Err(format!("Invalid file URL: {url}")),
    };
    if has_encoded_path_separator(pathname, is_windows) {
        return Err(if is_windows {
            "File URL path must not include encoded \\ or / characters".to_string()
        } else {
            "File URL path must not include encoded / characters".to_string()
        });
    }
    let decoded = percent_decode(pathname)
        .ok_or_else(|| format!("Invalid file URL: malformed percent-encoding in {url}"))?;
    if is_windows {
        if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
            return Ok(PathBuf::from(format!(
                "\\\\{}{}",
                authority,
                decoded.replace('/', "\\")
            )));
        }
        let bytes = decoded.as_bytes();
        if !(bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
            && (bytes.len() == 3 || bytes[3] == b'/'))
        {
            return Err("File URL path must be absolute".to_string());
        }
        let path = if bytes.len() == 3 {
            format!("{}:\\", bytes[1] as char)
        } else {
            decoded[1..].replace('/', "\\")
        };
        return Ok(PathBuf::from(path));
    }
    if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
        return Err("File URL host must be \"localhost\" or empty".to_string());
    }
    Ok(PathBuf::from(decoded))
}

fn has_encoded_path_separator(pathname: &str, is_windows: bool) -> bool {
    let bytes = pathname.as_bytes();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i] == b'%' {
            let hi = bytes[i + 1].to_ascii_lowercase();
            let lo = bytes[i + 2].to_ascii_lowercase();
            if (hi == b'2' && lo == b'f') || (is_windows && hi == b'5' && lo == b'c') {
                return true;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    false
}

fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let hex = text.get(index + 1..index + 3)?;
            if !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Matches JS `encodeURIComponent(segment).replace(/%3A/gi, ":")`.
fn encode_uri_component_keep_colon(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.as_bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')'
            | b':' => out.push(*byte as char),
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{byte:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn relative_paths_join_the_folder_and_fold_dots() {
        let cwd = Path::new("/work/project");
        assert_eq!(
            resolve_to_cwd("src/../lib/./a.rs", cwd),
            PathBuf::from("/work/project/lib/a.rs")
        );
        assert_eq!(
            resolve_to_cwd("/etc/hosts", cwd),
            PathBuf::from("/etc/hosts")
        );
        // Leading `@` and Unicode spaces stay as written.
        assert_eq!(
            resolve_to_cwd("@notes.md", cwd),
            PathBuf::from("/work/project/@notes.md")
        );
        assert_eq!(
            resolve_to_cwd("my\u{00A0}file.txt", cwd),
            PathBuf::from("/work/project/my\u{00A0}file.txt")
        );
    }

    #[cfg(unix)]
    #[test]
    fn home_and_file_urls_expand() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(expand_path("~"), home);
        assert_eq!(expand_path("~/notes"), home.join("notes"));
        assert_eq!(
            expand_path("file:///tmp/a%20b.txt"),
            PathBuf::from("/tmp/a b.txt")
        );
    }

    #[test]
    fn git_bash_paths_read_as_drive_paths() {
        assert_eq!(windows_shell_path("/c/Users/me"), "C:\\Users\\me");
        assert_eq!(windows_shell_path("/mnt/d/data"), "D:\\data");
        assert_eq!(windows_shell_path("/cygdrive/e"), "E:\\");
        assert_eq!(windows_shell_path("/usr/bin"), "/usr/bin");
    }

    #[test]
    fn read_candidates_keep_written_first_and_never_vary_cwd() {
        let cwd = Path::new("/work/with\u{00A0}space/caf\u{00E9}");
        let candidates = try_read_candidates("Screenshot 10.00.00 AM.png", cwd).unwrap();
        assert_eq!(candidates[0].spelling, "Screenshot 10.00.00 AM.png");
        assert_eq!(
            candidates[0].absolute_path,
            cwd.join("Screenshot 10.00.00 AM.png")
        );
        assert_eq!(candidates[1].spelling, "Screenshot 10.00.00\u{202F}AM.png");
        // cwd itself is untouched in every candidate.
        for candidate in &candidates {
            assert!(candidate.absolute_path.starts_with(cwd));
        }

        // Plain path with nothing to vary has only one candidate.
        assert_eq!(try_read_candidates("plain.txt", cwd).unwrap().len(), 1);

        // Unicode spaces stay first, plain-space variant follows.
        let unicode = try_read_candidates("a\u{3000}b.txt", cwd).unwrap();
        assert_eq!(unicode[0].spelling, "a\u{3000}b.txt");
        assert_eq!(unicode[1].spelling, "a b.txt");
    }

    #[cfg(unix)]
    #[test]
    fn file_url_forms_round_trip_per_segment() {
        let cwd = Path::new("/work");
        let href = "file:///tmp/100%25%20%231%3Fx%20AM.png";
        let candidates = try_read_candidates(href, cwd).unwrap();
        assert_eq!(candidates[0].spelling, href);
        assert_eq!(
            candidates[0].absolute_path,
            PathBuf::from("/tmp/100% #1?x AM.png")
        );
        assert_eq!(
            candidates[1].spelling,
            "file:///tmp/100%25%20%231%3Fx%E2%80%AFAM.png"
        );
        assert_eq!(
            candidates[1].absolute_path,
            PathBuf::from("/tmp/100% #1?x\u{202F}AM.png")
        );

        // Queries and fragments are ignored when converting to filesystem paths.
        let with_frag = try_read_candidates("file:///tmp/report%20AM.png?v=1#sec", cwd).unwrap();
        assert_eq!(
            with_frag[0].absolute_path,
            PathBuf::from("/tmp/report AM.png")
        );
        assert_eq!(
            with_frag[1].absolute_path,
            PathBuf::from("/tmp/report\u{202F}AM.png")
        );

        // Drive colons stay unencoded in url_forms.
        let win_forms = url_forms("file:///C:/Users/100%25%20AM.png");
        assert_eq!(win_forms, ["file:///C:/Users/100%25%E2%80%AFAM.png"]);

        // Malformed URL produces no extra forms and fails strict resolution.
        assert!(url_forms("file:///tmp/%ZZ").is_empty());
        assert!(try_read_candidates("file:///tmp/%ZZ", cwd).is_err());

        // Encoded separators and non-local POSIX authorities are rejected.
        assert!(try_read_candidates("file:///tmp/a%2Fb.txt", cwd).is_err());
        assert!(try_read_candidates("file://otherhost/tmp/a.txt", cwd).is_err());
        assert_eq!(
            try_resolve_to_cwd("file://localhost/tmp/a.txt#frag", cwd).unwrap(),
            PathBuf::from("/tmp/a.txt")
        );
    }

    #[test]
    fn parse_file_url_matches_node_platform_rules() {
        // POSIX
        assert_eq!(
            parse_file_url("file:///tmp/report.txt#section", false).unwrap(),
            PathBuf::from("/tmp/report.txt")
        );
        assert_eq!(
            parse_file_url("file:///tmp/report.txt?q=1#s", false).unwrap(),
            PathBuf::from("/tmp/report.txt")
        );
        assert_eq!(
            parse_file_url("file://localhost/tmp/a%5Cb.txt", false).unwrap(),
            PathBuf::from("/tmp/a\\b.txt")
        );
        assert!(parse_file_url("file:///tmp/a%2Fb.txt", false).is_err());
        assert!(parse_file_url("file://otherhost/tmp/a.txt", false).is_err());

        // Windows
        assert_eq!(
            parse_file_url("file:///C:/Users/a.txt?q=1#s", true).unwrap(),
            PathBuf::from(r"C:\Users\a.txt")
        );
        assert_eq!(
            parse_file_url("file:///C:", true).unwrap(),
            PathBuf::from(r"C:\")
        );
        assert_eq!(
            parse_file_url("file://server/share/a.txt#frag", true).unwrap(),
            PathBuf::from(r"\\server\share\a.txt")
        );
        assert!(parse_file_url("file:///tmp/report.txt", true).is_err());
        assert!(parse_file_url("file:///C:/Users/a%2Fb.txt", true).is_err());
        assert!(parse_file_url("file:///C:/Users/a%5Cb.txt", true).is_err());
        assert!(parse_file_url("file:///C:relative.txt", true).is_err());
    }

    #[tokio::test]
    async fn screenshots_are_found_under_the_names_macos_gives_them() {
        let dir = tempfile::tempdir().unwrap();
        let real = "Screenshot 2024-01-01 at 10.00.00\u{202F}AM.png";
        std::fs::write(dir.path().join(real), b"png").unwrap();
        let typed = "Screenshot 2024-01-01 at 10.00.00 AM.png";
        assert_eq!(
            resolve_read_path(typed, dir.path()).await,
            dir.path().join(real)
        );

        // Decomposed, with a curly apostrophe. Some file systems match either form of
        // the accent, so only the apostrophe is checked.
        let curly = "Capture d\u{2019}e\u{0301}cran.png";
        std::fs::write(dir.path().join(curly), b"png").unwrap();
        let found = resolve_read_path("Capture d'\u{e9}cran.png", dir.path()).await;
        assert!(std::fs::metadata(&found).is_ok(), "{}", found.display());
        assert!(found.to_string_lossy().contains('\u{2019}'));
    }

    #[tokio::test]
    async fn find_existing_advances_only_on_enoent_and_respects_abort() {
        let cwd = Path::new("/work");
        let candidates = try_read_candidates("Screenshot 10.00.00 AM.png", cwd).unwrap();
        assert!(candidates.len() >= 2);

        // ENOTDIR / PermissionDenied stops immediately with Failed.
        let calls = AtomicUsize::new(0);
        let lookup = find_existing(
            candidates.clone(),
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                async {
                    Err::<Option<()>, _>(io::Error::new(io::ErrorKind::PermissionDenied, "nope"))
                }
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(matches!(lookup, PathLookup::Failed { .. }));

        // Abort between probes stops lookup.
        let cancel = CancellationToken::new();
        let calls = AtomicUsize::new(0);
        let cancel_probe = cancel.clone();
        let result = find_existing(
            candidates.clone(),
            |_| {
                calls.fetch_add(1, Ordering::SeqCst);
                cancel_probe.cancel();
                async { Err::<Option<()>, _>(io::Error::new(io::ErrorKind::NotFound, "missing")) }
            },
            &cancel,
        )
        .await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(result.err().unwrap().to_string(), "Operation aborted");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn dangling_symlink_named_as_written_wins_over_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = "Screenshot 10.00.00\u{202F}AM.png";
        let written = "Screenshot 10.00.00 AM.png";
        std::fs::write(dir.path().join(fallback), b"real").unwrap();
        std::os::unix::fs::symlink(dir.path().join("missing-target"), dir.path().join(written))
            .unwrap();
        assert_eq!(
            resolve_read_path(written, dir.path()).await,
            dir.path().join(written)
        );
    }

    #[test]
    fn platform_path_comparison_keys_handle_windows_and_posix() {
        assert_eq!(
            path_comparison_key_for_platform(Path::new(r"C:\Users\Alice\..\Bob\"), true),
            r"c:\users\bob"
        );
        assert_eq!(
            path_comparison_key_for_platform(Path::new(r"\\?\C:\Users\Bob"), true),
            r"c:\users\bob"
        );
        assert_eq!(
            path_comparison_key_for_platform(Path::new("c:/users/bob"), true),
            r"c:\users\bob"
        );
        assert!(is_path_within_for_platform(
            Path::new(r"C:\Users\Bob"),
            Path::new(r"c:\users\bob\file.txt"),
            true
        ));
        assert!(!is_path_within_for_platform(
            Path::new(r"C:\Users\Bob"),
            Path::new(r"c:\users\bobby\file.txt"),
            true
        ));
        assert_eq!(
            path_comparison_key_for_platform(Path::new("/Work/Dir/"), false),
            "/Work/Dir"
        );
        assert_eq!(
            path_comparison_key_for_platform(Path::new("/Work/A/../Dir/"), false),
            "/Work/Dir"
        );
        assert_eq!(path_comparison_key_for_platform(Path::new("/"), false), "/");
        assert_ne!(
            path_comparison_key_for_platform(Path::new("/Work/Dir"), false),
            path_comparison_key_for_platform(Path::new("/work/dir"), false)
        );
        assert!(is_path_within_for_platform(
            Path::new("/work"),
            Path::new("/work/a/b"),
            false
        ));
        assert!(!is_path_within_for_platform(
            Path::new("/work"),
            Path::new("/workspace/a"),
            false
        ));

        // Windows drive-relative vs drive-rooted vs current-drive-rooted paths.
        let win_c = Some(Path::new(r"C:\Users\Alice"));
        let win_d = Some(Path::new(r"D:\Work"));
        let win_unc = Some(Path::new(r"\\Server\Share\Dir"));
        assert_eq!(
            path_comparison_key_for_platform_with_cwd(Path::new("C:notes.txt"), win_c, true),
            r"c:\users\alice\notes.txt"
        );
        assert_ne!(
            path_comparison_key_for_platform_with_cwd(Path::new("C:notes.txt"), win_c, true),
            path_comparison_key_for_platform_with_cwd(Path::new(r"C:\notes.txt"), win_c, true)
        );
        assert_ne!(
            path_comparison_key_for_platform_with_cwd(Path::new("C:notes.txt"), win_d, true),
            path_comparison_key_for_platform_with_cwd(Path::new(r"C:\notes.txt"), win_d, true)
        );
        assert_eq!(
            path_comparison_key_for_platform_with_cwd(Path::new("C:"), win_c, true),
            r"c:\users\alice"
        );
        assert_eq!(
            path_comparison_key_for_platform_with_cwd(Path::new(r"\work"), win_d, true),
            r"d:\work"
        );
        assert_eq!(
            path_comparison_key_for_platform_with_cwd(Path::new(r"\work"), win_unc, true),
            r"\\server\share\work"
        );
        assert_eq!(
            path_comparison_key_for_platform_with_cwd(
                Path::new(r"\\?\UNC\Server\Share\A\..\B"),
                win_d,
                true
            ),
            r"\\server\share\b"
        );
        assert_eq!(
            path_comparison_key_for_platform_with_cwd(Path::new(r"C:\a\..\..\b"), win_c, true),
            r"c:\b"
        );
    }

    #[test]
    fn percent_decode_requires_ascii_hex_digits() {
        assert_eq!(percent_decode("/a%20b%2Fc").as_deref(), Some("/a b/c"));
        assert_eq!(percent_decode("/a%+Ab"), None);
        assert_eq!(percent_decode("/a%-1b"), None);
        assert_eq!(percent_decode("/a%GGb"), None);
        assert_eq!(percent_decode("/a%2"), None);
    }
}
