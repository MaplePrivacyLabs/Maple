//! Streaming command output with bounded memory.
//!
//! Chunks are decoded as UTF-8 as they arrive (a character split across chunks is put
//! back together), only a decoded tail is kept for display, and once the output passes
//! the limits all of it goes to an output file the model can read.

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

use super::truncate::{
    DEFAULT_MAX_BYTES, DEFAULT_MAX_LINES, TruncatedBy, TruncationResult, truncate_tail,
};

/// A view of the output so far: its kept tail, how it was cut, and where the full
/// output is when there is a file (or why it could not be saved).
#[derive(Clone, Debug)]
pub struct OutputSnapshot {
    pub content: String,
    pub truncation: TruncationResult,
    pub full_output_path: Option<PathBuf>,
    pub full_output_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum OutputFileState {
    None,
    Open(PathBuf),
    Saved(PathBuf),
    Failed(String),
}

pub struct OutputAccumulator {
    max_lines: usize,
    max_bytes: usize,
    max_rolling_bytes: usize,
    file_prefix: String,
    output_dir: Option<PathBuf>,
    /// Bytes of an incomplete character at the end of the last chunk.
    pending: Vec<u8>,
    raw_chunks: Vec<Vec<u8>>,
    tail_text: String,
    tail_starts_at_line_boundary: bool,
    total_raw_bytes: usize,
    total_decoded_bytes: usize,
    completed_lines: usize,
    total_lines: usize,
    current_line_bytes: usize,
    has_open_line: bool,
    finished: bool,
    closed: bool,
    file_state: OutputFileState,
    file: Option<BufWriter<File>>,
}

impl OutputAccumulator {
    /// Output files are named `<file_prefix>-<random hex>.log`.
    pub fn new(file_prefix: &str) -> Self {
        Self::with_limits(file_prefix, DEFAULT_MAX_LINES, DEFAULT_MAX_BYTES)
    }

    /// Keep overflow in the host's directory. `None` preserves standalone Pi's
    /// temporary-file behavior; an invalid explicit directory never falls back.
    pub fn new_with_output_dir(file_prefix: &str, output_dir: Option<PathBuf>) -> Self {
        Self::with_limits_in(
            file_prefix,
            DEFAULT_MAX_LINES,
            DEFAULT_MAX_BYTES,
            output_dir,
        )
    }

    pub fn with_limits(file_prefix: &str, max_lines: usize, max_bytes: usize) -> Self {
        Self::with_limits_in(file_prefix, max_lines, max_bytes, None)
    }

    pub fn with_limits_in(
        file_prefix: &str,
        max_lines: usize,
        max_bytes: usize,
        output_dir: Option<PathBuf>,
    ) -> Self {
        Self {
            max_lines,
            max_bytes,
            max_rolling_bytes: (max_bytes * 2).max(1),
            file_prefix: file_prefix.to_string(),
            output_dir,
            pending: Vec::new(),
            raw_chunks: Vec::new(),
            tail_text: String::new(),
            tail_starts_at_line_boundary: true,
            total_raw_bytes: 0,
            total_decoded_bytes: 0,
            completed_lines: 0,
            total_lines: 0,
            current_line_bytes: 0,
            has_open_line: false,
            finished: false,
            closed: false,
            file_state: OutputFileState::None,
            file: None,
        }
    }

    pub fn append(&mut self, data: &[u8]) {
        if self.finished {
            return;
        }
        self.total_raw_bytes += data.len();
        self.pending.extend_from_slice(data);
        let text = decode_available(&mut self.pending, false);
        self.append_decoded(&text);
        if !matches!(self.file_state, OutputFileState::None) || self.should_use_file() {
            self.ensure_file();
            self.write_to_file(data);
        } else if !data.is_empty() {
            self.raw_chunks.push(data.to_vec());
        }
    }

    /// No more output: decode what is left and keep everything in a file if needed.
    pub fn finish(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        let text = decode_available(&mut self.pending, true);
        self.append_decoded(&text);
        if self.should_use_file() {
            self.ensure_file();
        }
    }

    pub fn snapshot(&mut self, persist_if_truncated: bool) -> OutputSnapshot {
        let tail = truncate_tail(self.retained_text(), self.max_lines, self.max_bytes);
        let truncated =
            self.total_lines > self.max_lines || self.total_decoded_bytes > self.max_bytes;
        let truncated_by = if truncated {
            tail.truncated_by
                .or(Some(if self.total_decoded_bytes > self.max_bytes {
                    TruncatedBy::Bytes
                } else {
                    TruncatedBy::Lines
                }))
        } else {
            None
        };
        let truncation = TruncationResult {
            truncated,
            truncated_by,
            total_lines: self.total_lines,
            total_bytes: self.total_decoded_bytes,
            max_lines: self.max_lines,
            max_bytes: self.max_bytes,
            ..tail
        };
        if persist_if_truncated && truncation.truncated {
            self.ensure_file();
        }
        let (full_output_path, full_output_error) = match &self.file_state {
            OutputFileState::Open(path) | OutputFileState::Saved(path) => {
                (Some(path.clone()), None)
            }
            OutputFileState::Failed(error) => (None, Some(error.clone())),
            OutputFileState::None => (None, None),
        };
        OutputSnapshot {
            content: truncation.content.clone(),
            truncation,
            full_output_path,
            full_output_error,
        }
    }

    /// Flush and close the output file. A file that could not be written or flushed is
    /// removed, recorded as failed for later snapshots, and reported here.
    pub fn close_file(&mut self) -> io::Result<()> {
        self.closed = true;
        if let Some(mut file) = self.file.take() {
            let flush_result = file.flush();
            drop(file);
            if let Err(error) = flush_result {
                self.fail_open_file(error);
            } else if let OutputFileState::Open(path) =
                std::mem::replace(&mut self.file_state, OutputFileState::None)
            {
                self.file_state = OutputFileState::Saved(path);
            }
        }
        match &self.file_state {
            OutputFileState::Failed(error) => Err(io::Error::other(error.clone())),
            _ => Ok(()),
        }
    }

    /// Bytes of the line being written, for a note about a cut last line.
    pub fn last_line_bytes(&self) -> usize {
        self.current_line_bytes
    }

    fn append_decoded(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.total_decoded_bytes += text.len();
        self.tail_text.push_str(text);
        if self.tail_text.len() > self.max_rolling_bytes * 2 {
            self.trim_tail();
        }
        let newlines = text.matches('\n').count();
        if newlines == 0 {
            self.current_line_bytes += text.len();
            self.has_open_line = true;
        } else {
            self.completed_lines += newlines;
            let rest = &text[text.rfind('\n').map_or(0, |at| at + 1)..];
            self.current_line_bytes = rest.len();
            self.has_open_line = !rest.is_empty();
        }
        self.total_lines = self.completed_lines + usize::from(self.has_open_line);
    }

    fn trim_tail(&mut self) {
        if self.tail_text.len() <= self.max_rolling_bytes {
            return;
        }
        let mut start = self.tail_text.len() - self.max_rolling_bytes;
        while !self.tail_text.is_char_boundary(start) {
            start += 1;
        }
        if start > 0 {
            self.tail_starts_at_line_boundary = self.tail_text.as_bytes()[start - 1] == b'\n';
        }
        self.tail_text.drain(..start);
    }

    /// The retained tail for display. Clipping drops the partial first line of the tail;
    /// when the tail is only the end of one over-long line (plus blank lines), nothing
    /// non-blank is left, so it keeps the end of that line instead.
    fn retained_text(&self) -> &str {
        let clipped = self.snapshot_text();
        if clipped.trim().is_empty() {
            &self.tail_text
        } else {
            clipped
        }
    }

    fn snapshot_text(&self) -> &str {
        if self.tail_starts_at_line_boundary {
            return &self.tail_text;
        }
        match self.tail_text.find('\n') {
            Some(at) => &self.tail_text[at + 1..],
            None => &self.tail_text,
        }
    }

    fn should_use_file(&self) -> bool {
        self.total_raw_bytes > self.max_bytes
            || self.total_decoded_bytes > self.max_bytes
            || self.total_lines > self.max_lines
    }

    fn ensure_file(&mut self) {
        if !matches!(self.file_state, OutputFileState::None) || self.closed {
            return;
        }
        let created = match self.output_dir.as_deref() {
            Some(dir) => validate_output_directory(dir)
                .and_then(|()| create_output_file_in(dir, &self.file_prefix, ".log")),
            None => create_output_file(&self.file_prefix, ".log"),
        };
        match created {
            Ok((path, file)) => {
                self.file_state = OutputFileState::Open(path);
                self.file = Some(BufWriter::new(file));
                for chunk in std::mem::take(&mut self.raw_chunks) {
                    self.write_to_file(&chunk);
                }
            }
            Err(error) => {
                self.raw_chunks.clear();
                self.file_state = OutputFileState::Failed(error.to_string());
            }
        }
    }

    fn fail_open_file(&mut self, error: io::Error) {
        self.file = None;
        if let OutputFileState::Open(path) = std::mem::replace(
            &mut self.file_state,
            OutputFileState::Failed(error.to_string()),
        ) {
            let _ = std::fs::remove_file(&path);
        }
    }

    fn write_to_file(&mut self, data: &[u8]) {
        if self.closed {
            return;
        }
        if let Some(file) = &mut self.file
            && let Err(error) = file.write_all(data)
        {
            self.fail_open_file(error);
        }
    }
}

/// Decode the complete characters in `pending`, leaving an incomplete one at its end
/// for the next chunk. Invalid bytes, and an incomplete character at the end of the
/// output, become U+FFFD.
pub(crate) fn decode_available(pending: &mut Vec<u8>, finish: bool) -> String {
    let mut text = String::new();
    let mut rest: &[u8] = pending;
    loop {
        match std::str::from_utf8(rest) {
            Ok(valid) => {
                text.push_str(valid);
                rest = &[];
                break;
            }
            Err(error) => {
                let (valid, after) = rest.split_at(error.valid_up_to());
                text.push_str(&String::from_utf8_lossy(valid));
                match error.error_len() {
                    Some(len) => {
                        text.push(char::REPLACEMENT_CHARACTER);
                        rest = &after[len..];
                    }
                    None if finish => {
                        text.push(char::REPLACEMENT_CHARACTER);
                        rest = &[];
                        break;
                    }
                    None => {
                        rest = after;
                        break;
                    }
                }
            }
        }
    }
    *pending = rest.to_vec();
    text
}

/// A new output file, `<dir>/<prefix>-<random hex><extension>` in the temporary
/// folder, readable only by the user since output can carry private data. It is
/// always a new file, never one someone placed at the path.
pub(crate) fn create_output_file(prefix: &str, extension: &str) -> io::Result<(PathBuf, File)> {
    create_output_file_in(&std::env::temp_dir(), prefix, extension)
}

/// Save `data` to a new private output file, as Pi's `writeOutputFile` does for the full
/// text of a cut result or a binary resource, and return its path. `extension` includes
/// the dot.
pub fn write_output_file(prefix: &str, extension: &str, data: &[u8]) -> io::Result<PathBuf> {
    let (path, file) = create_output_file(prefix, extension)?;
    write_created_output(path, file, data)
}

/// Save overflow in a host-owned private directory. It must already exist; a
/// missing, linked or shared directory fails instead of spilling somewhere else.
pub fn write_output_file_in(
    dir: &Path,
    prefix: &str,
    extension: &str,
    data: &[u8],
) -> io::Result<PathBuf> {
    validate_output_directory(dir)?;
    let (path, file) = create_output_file_in(dir, prefix, extension)?;
    write_created_output(path, file, data)
}

fn write_created_output(path: PathBuf, mut file: File, data: &[u8]) -> io::Result<PathBuf> {
    if let Err(error) = file.write_all(data).and_then(|()| file.flush()) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(error);
    }
    Ok(path)
}

fn validate_output_directory(dir: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(dir)?;
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Output directory is not private",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Output directory is not private",
            ));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Output directory is a reparse point",
            ));
        }
        // The host creates this directory with its owner-only inheritable DACL.
        // New files inherit that DACL without introducing a platform dependency.
    }
    Ok(())
}

fn create_output_file_in(dir: &Path, prefix: &str, extension: &str) -> io::Result<(PathBuf, File)> {
    if prefix.is_empty()
        || prefix.contains(['/', '\\', ':', '\0'])
        || extension.contains(['/', '\\', ':', '\0'])
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid output file name",
        ));
    }
    loop {
        let path = dir.join(format!(
            "{prefix}-{:016x}{extension}",
            crate::ids::random_u64()
        ));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_character_split_across_chunks_is_decoded_whole() {
        let euro = "€\n".as_bytes();
        let mut output = OutputAccumulator::new("test-output");
        output.append(&euro[..1]);
        output.append(&euro[1..]);
        output.finish();
        assert_eq!(output.snapshot(false).content, "€\n");
    }

    #[test]
    fn invalid_bytes_become_replacement_characters() {
        let mut output = OutputAccumulator::new("test-output");
        output.append(b"a\xffb\xe2\x82");
        output.finish();
        assert_eq!(output.snapshot(false).content, "a\u{fffd}b\u{fffd}");
    }

    #[test]
    fn long_output_keeps_its_tail_and_saves_everything() {
        let mut output = OutputAccumulator::new("test-output");
        for line in 1..=4000 {
            output.append(format!("line-{line:04}\n").as_bytes());
        }
        output.finish();
        let snapshot = output.snapshot(true);
        output.close_file().unwrap();
        assert_eq!(snapshot.truncation.total_lines, 4000);
        assert_eq!(snapshot.truncation.output_lines, 2000);
        assert!(snapshot.content.starts_with("line-2001"));
        assert!(snapshot.content.ends_with("line-4000"));
        let path = snapshot.full_output_path.unwrap();
        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.starts_with("line-0001\n"));
        assert!(saved.ends_with("line-4000\n"));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn short_output_needs_no_file() {
        let mut output = OutputAccumulator::new("test-output");
        output.append(b"hello\n");
        output.finish();
        let snapshot = output.snapshot(true);
        assert!(!snapshot.truncation.truncated);
        assert!(snapshot.full_output_path.is_none());
    }

    #[test]
    fn written_output_files_hold_the_data() {
        let path = write_output_file("test-write", ".txt", b"full text").unwrap();
        assert!(path.to_string_lossy().ends_with(".txt"));
        assert_eq!(std::fs::read(&path).unwrap(), b"full text");
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn output_files_are_new_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let (first, _) = create_output_file_in(dir.path(), "out", ".log").unwrap();
        let (second, _) = create_output_file_in(dir.path(), "out", ".log").unwrap();
        assert_ne!(first, second);
        assert!(
            first
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("out-")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&first).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }

    #[test]
    fn explicit_output_directory_keeps_streaming_and_written_output_together() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut output =
            OutputAccumulator::with_limits_in("stream", 2, 8, Some(dir.path().to_path_buf()));
        output.append(b"first\nsecond\nthird\n");
        output.finish();
        let snapshot = output.snapshot(true);
        output.close_file().unwrap();
        let path = snapshot.full_output_path.unwrap();
        assert_eq!(path.parent(), Some(dir.path()));
        assert_eq!(std::fs::read(path).unwrap(), b"first\nsecond\nthird\n");
        let path = write_output_file_in(dir.path(), "resource", ".bin", b"binary").unwrap();
        assert_eq!(path.parent(), Some(dir.path()));
        assert_eq!(std::fs::read(path).unwrap(), b"binary");
    }

    #[test]
    fn a_failed_explicit_output_directory_never_falls_back_to_temp() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let missing = dir.path().join("missing");
        let mut output = OutputAccumulator::with_limits_in("stream", 2, 8, Some(missing.clone()));
        output.append(b"first\nsecond\nthird\n");
        output.finish();
        let snapshot = output.snapshot(true);
        assert!(snapshot.truncation.truncated);
        assert!(snapshot.full_output_path.is_none());
        assert!(snapshot.full_output_error.is_some());
        assert!(output.close_file().is_err());
        let after_close = output.snapshot(false);
        assert!(after_close.full_output_path.is_none());
        assert!(after_close.full_output_error.is_some());
        assert!(!missing.exists());
        assert!(write_output_file_in(&missing, "resource", ".bin", b"binary").is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        assert!(write_output_file_in(dir.path(), "../escape", ".log", b"no").is_err());
    }

    #[test]
    fn over_long_single_line_tail_keeps_its_end_with_or_without_blank_lines() {
        for suffix in ["", "\n", "\n\n"] {
            let mut output = OutputAccumulator::with_limits("long-line", 2000, 1024);
            let body = "x".repeat(5000) + "MARKER" + suffix;
            output.append(body.as_bytes());
            output.finish();
            let _ = output.close_file();
            let snapshot = output.snapshot(false);
            assert!(snapshot.truncation.truncated);
            assert!(snapshot.truncation.last_line_partial);
            assert!(
                snapshot.content.contains("MARKER"),
                "suffix={suffix:?}, content={:?}",
                snapshot.content
            );
            if let Some(path) = snapshot.full_output_path {
                let _ = std::fs::remove_file(path);
            }
        }
    }

    #[test]
    fn writes_after_close_are_ignored_and_failed_file_removes_partial() {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let mut output =
            OutputAccumulator::with_limits_in("stream", 2, 8, Some(dir.path().to_path_buf()));
        output.append(b"first\nsecond\nthird\n");
        let path = match &output.file_state {
            OutputFileState::Open(path) => path.clone(),
            other => panic!("expected open file, got {other:?}"),
        };
        assert!(path.exists());
        output.fail_open_file(io::Error::other("disk full"));
        assert!(!path.exists(), "partial file should be removed");
        assert!(output.close_file().is_err());
        let snapshot = output.snapshot(false);
        assert!(snapshot.full_output_path.is_none());
        assert_eq!(snapshot.full_output_error.as_deref(), Some("disk full"));
        // Writes after close are ignored.
        output.write_to_file(b"late");
        assert_eq!(
            output.snapshot(false).full_output_error.as_deref(),
            Some("disk full")
        );
    }

    #[cfg(unix)]
    #[test]
    fn explicit_output_rejects_linked_and_shared_directories() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        symlink(dir.path(), &link).unwrap();
        assert!(write_output_file_in(&link, "out", ".log", b"no").is_err());
        let shared = dir.path().join("shared");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(write_output_file_in(&shared, "out", ".log", b"no").is_err());
        assert_eq!(std::fs::read_dir(shared).unwrap().count(), 0);
    }
}
