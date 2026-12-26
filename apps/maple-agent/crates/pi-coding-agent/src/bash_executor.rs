//! Shell commands the user runs (`!command`), after Pi's bash executor. The output is
//! cleaned for reading as it streams (no colour codes, control characters or carriage
//! returns), the result keeps its last 2000 lines or 50KB, and long output is also saved
//! whole to a file.

use std::borrow::Cow;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use regex::Regex;
use tokio_util::sync::CancellationToken;

use crate::tools::output::decode_available;
use crate::tools::{BashOperations, ExecError, ExecOptions, OnData, OutputAccumulator};

/// Gets a command's output, cleaned, as it comes.
pub type OnChunk = Arc<dyn Fn(&str) + Send + Sync>;

/// What a user shell command did.
#[derive(Clone, Debug, PartialEq)]
pub struct BashResult {
    /// Its output, cleaned, and cut to its last 2000 lines or 50KB.
    pub output: String,
    /// `None` when it was cancelled.
    pub exit_code: Option<i32>,
    pub cancelled: bool,
    pub truncated: bool,
    /// The whole output, kept when it was long.
    pub full_output_path: Option<PathBuf>,
    /// Why the full output could not be saved, when truncated and saving failed.
    pub full_output_error: Option<String>,
}

/// Terminal escape sequences: OSC strings, and CSI and related sequences.
static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"\x1B\][\s\S]*?(?:\x07|\x1B\\|\x{9C})",
        r"|(?:(?:\x1B\[|\x{9B})[<=>]|[\x1B\x{9B}][\[\]()#;?]*)(?:[0-9]{1,4}(?:[;:][0-9]{0,4})*)?[0-9A-PR-TZcf-nq-uy=><~]",
    ))
    .expect("pattern compiles")
});

/// An escape sequence the text ends in the middle of: an OSC string without its
/// terminator (a last ESC may start ESC \), or a CSI sequence without its final byte.
static UNFINISHED_ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?:\x1B\](?:[^\x07\x{9C}\x1B]|\x1B+[^\\\x07\x{9C}\x1B])*\x1B*",
        r"|(?:(?:\x1B\[|\x{9B})[<=>]|[\x1B\x{9B}][\[\]()#;?]*)(?:[0-9]{1,4}(?:[;:][0-9]{0,4})*)?)$",
    ))
    .expect("pattern compiles")
});

/// The longest unfinished sequence held back for the next chunk, in characters.
const MAX_PENDING_ANSI: usize = 256;

/// Split `text` before an escape sequence it ends in the middle of, which the next chunk
/// completes. Only its last [`MAX_PENDING_ANSI`] characters are searched, so a longer
/// sequence is cleaned as it is.
fn split_unfinished_ansi(text: &str) -> (&str, &str) {
    if !text.contains(['\x1B', '\u{9B}']) {
        return (text, "");
    }
    let window = text
        .char_indices()
        .rev()
        .nth(MAX_PENDING_ANSI - 1)
        .map_or(0, |(index, _)| index);
    match UNFINISHED_ANSI.find(&text[window..]) {
        Some(found) => text.split_at(window + found.start()),
        None => (text, ""),
    }
}

/// Control characters other than tab and newline, carriage returns, and interlinear
/// annotation marks.
static CONTROL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[\x00-\x08\x0B-\x1F\x{FFF9}-\x{FFFB}]").expect("pattern compiles")
});

/// `text` without colour codes, control characters (tabs and newlines stay) or carriage
/// returns.
pub fn sanitize_output(text: &str) -> String {
    let text = if text.contains(['\x1B', '\u{9B}']) {
        ANSI.replace_all(text, "")
    } else {
        Cow::Borrowed(text)
    };
    CONTROL.replace_all(&text, "").into_owned()
}

struct Collected {
    /// Output arriving after the command settles is ignored.
    accepting_output: bool,
    /// Bytes of a character split between chunks.
    pending: Vec<u8>,
    /// An escape sequence split between chunks.
    pending_ansi: String,
    output: OutputAccumulator,
}

impl Collected {
    /// The cleaned text of `data` and what came before it. Unless `finish`, a character
    /// or escape sequence `data` ends in the middle of waits for the next chunk.
    fn take_text(&mut self, data: &[u8], finish: bool) -> String {
        self.pending.extend_from_slice(data);
        let mut text = std::mem::take(&mut self.pending_ansi);
        text.push_str(&decode_available(&mut self.pending, finish));
        let (complete, pending) = if finish {
            (text.as_str(), "")
        } else {
            split_unfinished_ansi(&text)
        };
        self.pending_ansi = pending.to_string();
        let text = sanitize_output(complete);
        self.output.append(text.as_bytes());
        text
    }
}

fn lock(collected: &Mutex<Collected>) -> std::sync::MutexGuard<'_, Collected> {
    collected.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `command` in `cwd` through `operations` until it ends or `cancel` fires.
/// `on_chunk` gets the cleaned output as it comes; full-output files are named after
/// `file_prefix`. A command that could not run at all is an error.
pub async fn execute_bash_with_operations(
    command: &str,
    cwd: &Path,
    operations: &dyn BashOperations,
    file_prefix: &str,
    on_chunk: Option<OnChunk>,
    cancel: CancellationToken,
) -> Result<BashResult, String> {
    execute_bash_with_operations_in(
        command,
        cwd,
        operations,
        file_prefix,
        None,
        on_chunk,
        cancel,
    )
    .await
}

/// Run a user command with the same bounded output behavior, placing overflow in
/// an explicit host-owned directory when supplied. A failed path has no fallback.
pub async fn execute_bash_with_operations_in(
    command: &str,
    cwd: &Path,
    operations: &dyn BashOperations,
    file_prefix: &str,
    output_dir: Option<&Path>,
    on_chunk: Option<OnChunk>,
    cancel: CancellationToken,
) -> Result<BashResult, String> {
    let collected = Arc::new(Mutex::new(Collected {
        accepting_output: true,
        pending: Vec::new(),
        pending_ansi: String::new(),
        output: OutputAccumulator::new_with_output_dir(
            file_prefix,
            output_dir.map(Path::to_path_buf),
        ),
    }));
    let on_data: OnData = {
        let collected = collected.clone();
        let on_chunk = on_chunk.clone();
        Arc::new(move |data: &[u8]| {
            let text = {
                let mut guard = lock(&collected);
                if !guard.accepting_output {
                    return;
                }
                guard.take_text(data, false)
            };
            if let Some(on_chunk) = &on_chunk
                && !text.is_empty()
            {
                on_chunk(&text);
            }
        })
    };
    let result = operations
        .exec(
            command,
            cwd,
            ExecOptions {
                on_data,
                cancel: cancel.clone(),
                timeout: None,
                env: None,
            },
        )
        .await;
    // The result is decided when the command settles: closing the file below takes time,
    // and an abort or late output during it must not change the result.
    lock(&collected).accepting_output = false;
    let cancelled = cancel.is_cancelled() || matches!(result, Err(ExecError::Aborted));

    let exit_code = match result {
        Ok(code) => code,
        Err(ExecError::Aborted) => None,
        Err(_) if cancelled => None,
        Err(ExecError::TimedOut(seconds)) => {
            let _ = lock(&collected).output.close_file();
            return Err(format!("Command timed out after {seconds} seconds"));
        }
        Err(ExecError::TimedOutAfterExit {
            timeout,
            exit_code,
            after_seconds,
        }) => {
            let _ = lock(&collected).output.close_file();
            return Err(format!(
                "Command timed out after {timeout} seconds. The shell exited with code {exit_code} after {after_seconds} seconds, but background processes it started kept writing output until the timeout."
            ));
        }
        Err(ExecError::Failed(message)) => {
            let _ = lock(&collected).output.close_file();
            return Err(message);
        }
    };

    // What was held back for a next chunk goes out now.
    let rest = lock(&collected).take_text(&[], true);
    if let Some(on_chunk) = &on_chunk
        && !rest.is_empty()
    {
        on_chunk(&rest);
    }
    let mut collected = lock(&collected);
    collected.output.finish();
    // A failed file is dropped: the result keeps the in-memory tail without a path.
    let _ = collected.output.close_file();
    let snapshot = collected.output.snapshot(false);
    let truncated = snapshot.truncation.truncated;
    Ok(BashResult {
        output: snapshot.content,
        exit_code: if cancelled { None } else { exit_code },
        cancelled,
        truncated,
        full_output_path: snapshot.full_output_path,
        full_output_error: if truncated {
            snapshot.full_output_error
        } else {
            None
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_is_cleaned_for_reading() {
        assert_eq!(sanitize_output("plain\ttext\n"), "plain\ttext\n");
        assert_eq!(
            sanitize_output("\x1B[1;31mred\x1B[0m and \x1B]8;;https://x\x07link\x1B]8;;\x07"),
            "red and link"
        );
        assert_eq!(sanitize_output("a\r\nb\x07\x00c\u{FFF9}"), "a\nbc");
    }

    #[test]
    fn an_unfinished_sequence_at_the_end_waits_for_the_next_chunk() {
        assert_eq!(split_unfinished_ansi("red\x1B[1;3"), ("red", "\x1B[1;3"));
        assert_eq!(split_unfinished_ansi("a\x1B["), ("a", "\x1B["));
        assert_eq!(
            split_unfinished_ansi("a\x1B]8;;https://x"),
            ("a", "\x1B]8;;https://x")
        );
        // A last ESC may start the ESC \ that ends the string.
        assert_eq!(
            split_unfinished_ansi("a\x1B]0;t\x1B"),
            ("a", "\x1B]0;t\x1B")
        );
        for complete in ["plain", "a\x1B[31mb", "a\x1B]0;t\x07b", "a\x1B]0;t\x1B\\b"] {
            assert_eq!(split_unfinished_ansi(complete), (complete, ""));
        }
        // A longer one is not held back.
        let long = format!("\x1B]{}", "x".repeat(MAX_PENDING_ANSI));
        assert_eq!(split_unfinished_ansi(&long), (long.as_str(), ""));
    }

    #[test]
    fn private_parameter_csi_sequences_are_stripped_while_keypad_modes_stay_bounded() {
        assert_eq!(sanitize_output("\x1B[<35;59;1Mhello"), "hello");
        assert_eq!(sanitize_output("\x1B=123\x1B>456"), "123456");
        assert_eq!(sanitize_output("\u{9B}<0;10;20mhi"), "hi");
        assert_eq!(split_unfinished_ansi("x\x1B[<35;59"), ("x", "\x1B[<35;59"));
    }
}
