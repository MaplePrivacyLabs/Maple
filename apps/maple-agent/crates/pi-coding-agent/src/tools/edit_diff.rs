//! Matching edits against a file, and the diffs that describe them.
//!
//! An edit's `oldText` is looked for exactly first. When it is not there, the file and
//! the text are compared loosely (trailing spaces, typographic quotes, dashes and
//! spaces, and Unicode compatibility forms ignored); the lines such a match touches are
//! rewritten and every other line keeps its original bytes.

use similar::{ChangeTag, TextDiff};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub old_text: String,
    pub new_text: String,
}

/// Replacement of `match_length` bytes at `match_index` with `new_text` (in LF-normalized
/// content).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextReplacement {
    pub match_index: usize,
    pub match_length: usize,
    pub new_text: String,
}

/// Result of applying edits against LF-normalized content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedEdits {
    pub base_content: String,
    pub new_content: String,
    /// Sorted, disjoint replacements of `base_content` that turn it into `new_content`.
    pub replacements: Vec<TextReplacement>,
}

/// Display diff and unified patch of an edit, as returned in the edit tool's details.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditDiff {
    pub diff: String,
    pub patch: String,
    pub first_changed_line: Option<usize>,
}

pub fn normalize_to_lf(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Apply replacements matched in `normalize_to_lf(original)` to `original` itself.
/// Text outside the replaced ranges keeps its bytes, including its line endings. Line
/// breaks in the new text get the line ending of the line where the replaced range
/// starts. The result, normalized to LF, equals the replacements applied to the
/// normalized content.
pub fn apply_replacements_to_original(original: &str, replacements: &[TextReplacement]) -> String {
    let mut crlf_before = 0usize;
    let mut next_crlf = original.find("\r\n");
    let mut to_original = |offset: usize| -> usize {
        while let Some(pos) = next_crlf {
            if pos - crlf_before < offset {
                crlf_before += 1;
                next_crlf = original[pos + 2..].find("\r\n").map(|rel| pos + 2 + rel);
            } else {
                break;
            }
        }
        offset + crlf_before
    };

    let mut out = String::with_capacity(original.len());
    let mut ends_with_cr = false;
    let mut push = |part: &str| {
        if part.is_empty() {
            return;
        }
        // A CR before a seam and an LF after it would merge into one CRLF line break.
        // Adding an LF turns the CR into a CRLF of its own so the written file has the
        // line breaks the diff shows.
        if ends_with_cr && part.starts_with('\n') {
            out.push('\n');
        }
        out.push_str(part);
        ends_with_cr = part.ends_with('\r');
    };

    let mut position = 0usize;
    for replacement in replacements {
        let start = to_original(replacement.match_index);
        push(&original[position..start]);
        let ending = line_ending_at(original, start);
        if ending == "\n" {
            push(&replacement.new_text);
        } else {
            let replaced = replacement.new_text.replace('\n', ending);
            push(&replaced);
        }
        position = to_original(replacement.match_index + replacement.match_length);
    }
    push(&original[position..]);
    out
}

/// Line ending of the line containing `offset`: its own LF or CRLF, or that of the line
/// before for an unterminated last line. A lone CR only counts in files without any LF.
fn line_ending_at(content: &str, offset: usize) -> &'static str {
    let line_feed = content[offset..]
        .find('\n')
        .map(|rel| offset + rel)
        .or_else(|| content[..offset].rfind('\n'));
    match line_feed {
        None => {
            if content.contains('\r') {
                "\r"
            } else {
                "\n"
            }
        }
        Some(lf) if lf > 0 && content.as_bytes()[lf - 1] == b'\r' => "\r\n",
        Some(_) => "\n",
    }
}

/// Split off a UTF-8 byte order mark, which a model never includes in `oldText`.
pub fn split_bom(content: &str) -> (&str, &str) {
    match content.strip_prefix('\u{FEFF}') {
        Some(text) => ("\u{FEFF}", text),
        None => ("", content),
    }
}

/// JavaScript's `trimEnd`, which the loose comparison is defined by.
fn trim_end_js(line: &str) -> &str {
    line.trim_end_matches(|c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{B}' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200A}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202F}'
                    | '\u{205F}'
                    | '\u{3000}'
                    | '\u{FEFF}'
        )
    })
}

/// The loose form of `text`: NFKC, no trailing whitespace on any line, and ASCII
/// quotes, hyphens and spaces for their typographic variants.
pub fn normalize_for_fuzzy_match(text: &str) -> String {
    let nfkc: String = text.nfkc().collect();
    nfkc.split('\n')
        .map(trim_end_js)
        .collect::<Vec<_>>()
        .join("\n")
        .chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' => '\'',
            '\u{201C}'..='\u{201F}' => '"',
            '\u{2010}'..='\u{2015}' | '\u{2212}' => '-',
            '\u{A0}' | '\u{2002}'..='\u{200A}' | '\u{202F}' | '\u{205F}' | '\u{3000}' => ' ',
            c => c,
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FuzzyMatch {
    pub index: usize,
    pub length: usize,
    pub used_fuzzy_match: bool,
}

/// Find `old_text` in `content`: exactly, or else in the loose forms of both, where
/// the offsets are in the loose form of `content`.
pub fn fuzzy_find_text(content: &str, old_text: &str) -> Option<FuzzyMatch> {
    if let Some(index) = content.find(old_text) {
        return Some(FuzzyMatch {
            index,
            length: old_text.len(),
            used_fuzzy_match: false,
        });
    }
    let fuzzy_content = normalize_for_fuzzy_match(content);
    let fuzzy_old = normalize_for_fuzzy_match(old_text);
    fuzzy_content.find(&fuzzy_old).map(|index| FuzzyMatch {
        index,
        length: fuzzy_old.len(),
        used_fuzzy_match: true,
    })
}

fn count_occurrences(content: &str, old_text: &str) -> usize {
    normalize_for_fuzzy_match(content)
        .matches(normalize_for_fuzzy_match(old_text).as_str())
        .count()
}

#[derive(Clone, Debug)]
struct MatchedEdit {
    edit_index: usize,
    match_index: usize,
    match_length: usize,
    new_text: String,
}

impl From<MatchedEdit> for TextReplacement {
    fn from(edit: MatchedEdit) -> Self {
        Self {
            match_index: edit.match_index,
            match_length: edit.match_length,
            new_text: edit.new_text,
        }
    }
}

/// Apply replacements sorted by position, last first so earlier offsets stay valid.
/// `offset` is where `content` starts in the text the positions refer to.
fn apply_replacements(content: &str, replacements: &[TextReplacement], offset: usize) -> String {
    let mut result = content.to_string();
    for replacement in replacements.iter().rev() {
        let start = replacement.match_index - offset;
        result.replace_range(
            start..start + replacement.match_length,
            &replacement.new_text,
        );
    }
    result
}

fn line_spans(content: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut offset = 0;
    for line in content.split_inclusive('\n') {
        spans.push((offset, offset + line.len()));
        offset += line.len();
    }
    spans
}

/// Turn replacements matched against `base` (the loose form of `original`) into widened
/// whole-line replacements against `original`, so untouched lines keep their original
/// bytes.
fn widen_replacements_to_lines(
    original: &str,
    base: &str,
    replacements: &[TextReplacement],
) -> Result<Vec<TextReplacement>, String> {
    let original_lines = line_spans(original);
    let base_lines = line_spans(base);
    if original_lines.len() != base_lines.len() {
        return Err(
            "Cannot preserve unchanged lines because the base content has a different line count."
                .to_string(),
        );
    }

    let mut sorted = replacements.to_vec();
    sorted.sort_by_key(|replacement| replacement.match_index);
    let mut groups: Vec<(usize, usize, Vec<TextReplacement>)> = Vec::new();
    for replacement in sorted {
        let start_line = base_lines
            .iter()
            .position(|(start, end)| {
                replacement.match_index >= *start && replacement.match_index < *end
            })
            .ok_or("Replacement range is outside the base content.")?;
        let replacement_end = replacement.match_index + replacement.match_length;
        let mut end_line = start_line;
        while end_line < base_lines.len() && base_lines[end_line].1 < replacement_end {
            end_line += 1;
        }
        if end_line >= base_lines.len() {
            return Err("Replacement range is outside the base content.".to_string());
        }
        let end_line = end_line + 1;
        match groups.last_mut() {
            Some(group) if start_line < group.1 => {
                group.1 = group.1.max(end_line);
                group.2.push(replacement);
            }
            _ => groups.push((start_line, end_line, vec![replacement])),
        }
    }

    Ok(groups
        .into_iter()
        .map(|(start_line, end_line, group_replacements)| {
            let group_start = base_lines[start_line].0;
            let group_end = base_lines[end_line - 1].1;
            let original_start = original_lines[start_line].0;
            let original_end = original_lines[end_line - 1].1;
            TextReplacement {
                match_index: original_start,
                match_length: original_end - original_start,
                new_text: apply_replacements(
                    &base[group_start..group_end],
                    &group_replacements,
                    group_start,
                ),
            }
        })
        .collect())
}

/// Apply edits, all matched against `normalized_content` (LF line endings), and
/// return the content before, after, and the sorted replacements against `base_content`.
/// Every edit must match once, and no two may overlap; nothing is applied otherwise.
pub fn apply_edits_to_normalized_content(
    normalized_content: &str,
    edits: &[Edit],
    path: &str,
) -> Result<AppliedEdits, String> {
    let total = edits.len();
    let edits: Vec<Edit> = edits
        .iter()
        .map(|edit| Edit {
            old_text: normalize_to_lf(&edit.old_text),
            new_text: normalize_to_lf(&edit.new_text),
        })
        .collect();
    for (index, edit) in edits.iter().enumerate() {
        if edit.old_text.is_empty() {
            return Err(if total == 1 {
                format!("oldText must not be empty in {path}.")
            } else {
                format!("edits[{index}].oldText must not be empty in {path}.")
            });
        }
    }

    let used_fuzzy_match = edits.iter().any(|edit| {
        fuzzy_find_text(normalized_content, &edit.old_text)
            .is_some_and(|found| found.used_fuzzy_match)
    });
    let base = if used_fuzzy_match {
        normalize_for_fuzzy_match(normalized_content)
    } else {
        normalized_content.to_string()
    };

    let mut matched = Vec::new();
    for (index, edit) in edits.iter().enumerate() {
        let found = fuzzy_find_text(&base, &edit.old_text).ok_or_else(|| {
            if total == 1 {
                format!(
                    "Could not find the exact text in {path}. The old text must match exactly including all whitespace and newlines."
                )
            } else {
                format!(
                    "Could not find edits[{index}] in {path}. The oldText must match exactly including all whitespace and newlines."
                )
            }
        })?;
        let occurrences = count_occurrences(&base, &edit.old_text);
        if occurrences > 1 {
            return Err(if total == 1 {
                format!(
                    "Found {occurrences} occurrences of the text in {path}. The text must be unique. Please provide more context to make it unique."
                )
            } else {
                format!(
                    "Found {occurrences} occurrences of edits[{index}] in {path}. Each oldText must be unique. Please provide more context to make it unique."
                )
            });
        }
        matched.push(MatchedEdit {
            edit_index: index,
            match_index: found.index,
            match_length: found.length,
            new_text: edit.new_text.clone(),
        });
    }

    matched.sort_by_key(|replacement| replacement.match_index);
    for pair in matched.windows(2) {
        if pair[0].match_index + pair[0].match_length > pair[1].match_index {
            return Err(format!(
                "edits[{}] and edits[{}] overlap in {path}. Merge them into one edit or target disjoint regions.",
                pair[0].edit_index, pair[1].edit_index
            ));
        }
    }

    let matched_replacements: Vec<TextReplacement> =
        matched.into_iter().map(TextReplacement::from).collect();
    let replacements = if used_fuzzy_match {
        widen_replacements_to_lines(normalized_content, &base, &matched_replacements)?
    } else {
        matched_replacements
    };
    let new_content = apply_replacements(normalized_content, &replacements, 0);
    if new_content == normalized_content {
        return Err(if total == 1 {
            format!(
                "No changes made to {path}. The replacement produced identical content. This might indicate an issue with special characters or the text not existing as expected."
            )
        } else {
            format!("No changes made to {path}. The replacements produced identical content.")
        });
    }
    Ok(AppliedEdits {
        base_content: normalized_content.to_string(),
        new_content,
        replacements,
    })
}

/// A standard unified patch.
pub fn generate_unified_patch(path: &str, old: &str, new: &str, context_lines: usize) -> String {
    TextDiff::from_lines(old, new)
        .unified_diff()
        .context_radius(context_lines)
        .header(path, path)
        .to_string()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PartKind {
    Same,
    Added,
    Removed,
}

fn count_line_feeds(text: &str, start: usize, end: usize) -> usize {
    text.as_bytes()[start..end]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
}

fn count_lines(text: &str) -> usize {
    count_line_feeds(text, 0, text.len()) + 1
}

/// Format a line diff for display, numbering from 1-based `old_start_line` and
/// `new_start_line`.
fn format_display_diff(
    old: &str,
    new: &str,
    old_start_line: usize,
    new_start_line: usize,
    width: usize,
    context_lines: usize,
) -> (Vec<String>, Option<usize>) {
    let diff = TextDiff::from_lines(old, new);
    let mut parts: Vec<(PartKind, Vec<&str>)> = Vec::new();
    for change in diff.iter_all_changes() {
        let kind = match change.tag() {
            ChangeTag::Equal => PartKind::Same,
            ChangeTag::Insert => PartKind::Added,
            ChangeTag::Delete => PartKind::Removed,
        };
        let line = change.value();
        let line = line.strip_suffix('\n').unwrap_or(line);
        match parts.last_mut() {
            Some((last, lines)) if *last == kind => lines.push(line),
            _ => parts.push((kind, vec![line])),
        }
    }

    let mut output: Vec<String> = Vec::new();
    let (mut old_line, mut new_line) = (old_start_line, new_start_line);
    let mut last_was_change = false;
    let mut first_changed_line = None;
    let skipped_marker = format!(" {:>width$} ...", "");

    for (index, (kind, lines)) in parts.iter().enumerate() {
        if *kind != PartKind::Same {
            first_changed_line.get_or_insert(new_line);
            for line in lines {
                if *kind == PartKind::Added {
                    output.push(format!("+{new_line:>width$} {line}"));
                    new_line += 1;
                } else {
                    output.push(format!("-{old_line:>width$} {line}"));
                    old_line += 1;
                }
            }
            last_was_change = true;
            continue;
        }

        let next_is_change = parts
            .get(index + 1)
            .is_some_and(|(next, _)| *next != PartKind::Same);
        let show = |shown: &[&str], output: &mut Vec<String>, old: &mut usize, new: &mut usize| {
            for line in shown {
                output.push(format!(" {:>width$} {line}", *old));
                *old += 1;
                *new += 1;
            }
        };
        match (last_was_change, next_is_change) {
            (true, true) if lines.len() <= context_lines * 2 => {
                show(lines, &mut output, &mut old_line, &mut new_line);
            }
            (true, true) => {
                show(
                    &lines[..context_lines],
                    &mut output,
                    &mut old_line,
                    &mut new_line,
                );
                let skipped = lines.len() - 2 * context_lines;
                output.push(skipped_marker.clone());
                old_line += skipped;
                new_line += skipped;
                show(
                    &lines[lines.len() - context_lines..],
                    &mut output,
                    &mut old_line,
                    &mut new_line,
                );
            }
            (true, false) => {
                let shown = lines.len().min(context_lines);
                show(&lines[..shown], &mut output, &mut old_line, &mut new_line);
                let skipped = lines.len() - shown;
                if skipped > 0 {
                    output.push(skipped_marker.clone());
                    old_line += skipped;
                    new_line += skipped;
                }
            }
            (false, true) => {
                let skipped = lines.len().saturating_sub(context_lines);
                if skipped > 0 {
                    output.push(skipped_marker.clone());
                    old_line += skipped;
                    new_line += skipped;
                }
                show(&lines[skipped..], &mut output, &mut old_line, &mut new_line);
            }
            (false, false) => {
                old_line += lines.len();
                new_line += lines.len();
            }
        }
        last_was_change = false;
    }
    (output, first_changed_line)
}

/// A diff for display, with line numbers and a few lines of context around each
/// change, and the first changed line in the new file.
pub fn generate_diff_string(old: &str, new: &str, context_lines: usize) -> (String, Option<usize>) {
    let width = count_lines(old).max(count_lines(new)).to_string().len();
    let (output, first_changed_line) = format_display_diff(old, new, 1, 1, width, context_lines);
    (output.join("\n"), first_changed_line)
}

/// Unchanged lines diffed on each side of a replacement.
const DIFF_WINDOW_MARGIN_LINES: usize = 32;

struct DiffWindow {
    old_start: usize,
    old_end: usize,
    old_line: usize,
    new_start: usize,
    new_end: usize,
    new_line: usize,
}

fn line_start_before(text: &str, offset: usize) -> usize {
    if offset == 0 {
        0
    } else {
        text.as_bytes()[..offset]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |at| at + 1)
    }
}

fn diff_windows(base: &str, replacements: &[TextReplacement]) -> Vec<DiffWindow> {
    let mut windows: Vec<DiffWindow> = Vec::new();
    let mut offset_delta: isize = 0;
    let mut line_delta: isize = 0;
    let mut cursor_offset = 0usize;
    let mut cursor_line = 0usize;

    for replacement in replacements {
        let match_end = replacement.match_index + replacement.match_length;
        let mut start = line_start_before(base, replacement.match_index);
        for _ in 0..DIFF_WINDOW_MARGIN_LINES {
            if start == 0 {
                break;
            }
            start = line_start_before(base, start - 1);
        }
        let mut end = match_end;
        for i in 0..=DIFF_WINDOW_MARGIN_LINES {
            if end >= base.len() {
                break;
            }
            let search_from = if i == 0 {
                match_end.saturating_sub(1).max(replacement.match_index)
            } else {
                end
            };
            end = match base.as_bytes()[search_from..]
                .iter()
                .position(|&b| b == b'\n')
            {
                Some(rel) => search_from + rel + 1,
                None => base.len(),
            };
        }

        let replacement_offset_delta =
            replacement.new_text.len() as isize - replacement.match_length as isize;
        let replacement_line_delta =
            count_line_feeds(&replacement.new_text, 0, replacement.new_text.len()) as isize
                - count_line_feeds(base, replacement.match_index, match_end) as isize;

        if let Some(previous) = windows.last_mut()
            && start <= previous.old_end
        {
            previous.old_end = previous.old_end.max(end);
            previous.new_end =
                (previous.old_end as isize + offset_delta + replacement_offset_delta) as usize;
        } else {
            cursor_line += count_line_feeds(base, cursor_offset, start);
            cursor_offset = start;
            windows.push(DiffWindow {
                old_start: start,
                old_end: end,
                old_line: cursor_line,
                new_start: (start as isize + offset_delta) as usize,
                new_end: (end as isize + offset_delta + replacement_offset_delta) as usize,
                new_line: (cursor_line as isize + line_delta) as usize,
            });
        }
        offset_delta += replacement_offset_delta;
        line_delta += replacement_line_delta;
    }

    windows
}

fn format_hunk_range(start_zero_based: usize, len: usize) -> String {
    if len == 0 {
        format!("{start_zero_based},0")
    } else if len == 1 {
        format!("{}", start_zero_based + 1)
    } else {
        format!("{},{len}", start_zero_based + 1)
    }
}

/// Diff an edit only around its replacements, so time and memory follow the size of the
/// change instead of the file.
pub fn generate_edit_diff(
    path: &str,
    base: &str,
    new: &str,
    replacements: &[TextReplacement],
    context_lines: usize,
) -> EditDiff {
    let width = count_lines(base).max(count_lines(new)).to_string().len();
    let skip_marker = format!(" {:>width$} ...", "");
    let mut output: Vec<String> = Vec::new();
    let mut patch_hunks = String::new();
    let mut first_changed_line: Option<usize> = None;

    for window in diff_windows(base, replacements) {
        let old_slice = &base[window.old_start..window.old_end];
        let new_slice = &new[window.new_start..window.new_end];

        let (mut shown_output, window_first) = format_display_diff(
            old_slice,
            new_slice,
            window.old_line + 1,
            window.new_line + 1,
            width,
            context_lines,
        );
        if first_changed_line.is_none() {
            first_changed_line = window_first;
        }
        if output.last().map(String::as_str) == Some(skip_marker.as_str())
            && shown_output.first().map(String::as_str) == Some(skip_marker.as_str())
        {
            shown_output.remove(0);
        }
        output.extend(shown_output);

        let diff = TextDiff::from_lines(old_slice, new_slice);
        for group in diff.grouped_ops(context_lines) {
            let (Some(first), Some(last)) = (group.first(), group.last()) else {
                continue;
            };
            let old_range = first.old_range().start..last.old_range().end;
            let new_range = first.new_range().start..last.new_range().end;
            let old_header = format_hunk_range(window.old_line + old_range.start, old_range.len());
            let new_header = format_hunk_range(window.new_line + new_range.start, new_range.len());
            patch_hunks.push_str(&format!("@@ -{old_header} +{new_header} @@\n"));
            for op in &group {
                for change in diff.iter_changes(op) {
                    let sign = match change.tag() {
                        ChangeTag::Delete => '-',
                        ChangeTag::Insert => '+',
                        ChangeTag::Equal => ' ',
                    };
                    patch_hunks.push(sign);
                    patch_hunks.push_str(change.value());
                    if change.missing_newline() {
                        patch_hunks.push_str("\n\\ No newline at end of file\n");
                    }
                }
            }
        }
    }

    let patch = if patch_hunks.is_empty() {
        String::new()
    } else {
        format!("--- {path}\n+++ {path}\n{patch_hunks}")
    };
    EditDiff {
        diff: output.join("\n"),
        patch,
        first_changed_line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(old: &str, new: &str) -> Edit {
        Edit {
            old_text: old.to_string(),
            new_text: new.to_string(),
        }
    }

    #[test]
    fn line_endings_normalize_to_lf() {
        assert_eq!(normalize_to_lf("a\r\nb\rc"), "a\nb\nc");
    }

    #[test]
    fn the_loose_form_ignores_typography_and_trailing_space() {
        assert_eq!(
            normalize_for_fuzzy_match(
                "\u{2018}a\u{2019} \u{201C}b\u{201D} 1\u{2013}2 x\u{A0}y   \nＡＢＣ"
            ),
            "'a' \"b\" 1-2 x y\nABC"
        );
    }

    #[test]
    fn edits_apply_together_or_not_at_all() {
        let applied = apply_edits_to_normalized_content(
            "foo\nbar\nbaz\n",
            &[edit("foo\n", "foo bar\n"), edit("bar\n", "BAR\n")],
            "f",
        )
        .unwrap();
        assert_eq!(applied.new_content, "foo bar\nBAR\nbaz\n");

        let error = apply_edits_to_normalized_content(
            "one\ntwo\nthree\n",
            &[edit("one\ntwo\n", "x"), edit("two\nthree\n", "y")],
            "f",
        )
        .unwrap_err();
        assert!(error.contains("overlap"), "{error}");
        let error = apply_edits_to_normalized_content("foo foo foo", &[edit("foo", "bar")], "f")
            .unwrap_err();
        assert!(error.starts_with("Found 3 occurrences"), "{error}");
    }

    #[test]
    fn a_loose_match_keeps_the_bytes_of_untouched_lines() {
        let original = "keep before  \nfirst target  \nfirst after\nkeep middle   \n";
        let applied = apply_edits_to_normalized_content(
            original,
            &[edit("first target\nfirst after", "FIRST\nFIRST2")],
            "f",
        )
        .unwrap();
        assert_eq!(
            applied.new_content,
            "keep before  \nFIRST\nFIRST2\nkeep middle   \n"
        );
    }

    #[test]
    fn mixed_line_endings_and_cr_lf_seams_are_preserved() {
        // Mixed LF + CRLF: untouched lines keep their original endings.
        let original = "first\nsecond\r\nthird\r\nfourth\n";
        let normalized = normalize_to_lf(original);
        let applied = apply_edits_to_normalized_content(
            &normalized,
            &[edit("second\n", "SECOND\nNEW\n")],
            "f",
        )
        .unwrap();
        let written = apply_replacements_to_original(original, &applied.replacements);
        assert_eq!(written, "first\nSECOND\r\nNEW\r\nthird\r\nfourth\n");
        assert_eq!(normalize_to_lf(&written), applied.new_content);

        // Pure-CR classic Mac file inserts CR.
        let mac = "one\rtwo\rthree";
        let mac_norm = normalize_to_lf(mac);
        let mac_applied =
            apply_edits_to_normalized_content(&mac_norm, &[edit("two", "TWO\nEXTRA")], "f")
                .unwrap();
        let mac_written = apply_replacements_to_original(mac, &mac_applied.replacements);
        assert_eq!(mac_written, "one\rTWO\rEXTRA\rthree");
        assert_eq!(normalize_to_lf(&mac_written), mac_applied.new_content);

        // CR+LF seam: deleting text between a kept lone CR and a kept LF must not merge them.
        let seam = "a\rDELETE\nb\n";
        let seam_norm = normalize_to_lf(seam);
        let seam_applied =
            apply_edits_to_normalized_content(&seam_norm, &[edit("DELETE", "")], "f").unwrap();
        let seam_written = apply_replacements_to_original(seam, &seam_applied.replacements);
        assert_eq!(normalize_to_lf(&seam_written), seam_applied.new_content);

        // Insertion starting with LF right after a kept lone CR.
        let seam2 = "a\rkeep\nb\n";
        let seam2_norm = normalize_to_lf(seam2);
        let seam2_applied =
            apply_edits_to_normalized_content(&seam2_norm, &[edit("keep", "\nkeep")], "f").unwrap();
        let seam2_written = apply_replacements_to_original(seam2, &seam2_applied.replacements);
        assert_eq!(normalize_to_lf(&seam2_written), seam2_applied.new_content);
    }

    #[test]
    fn windowed_edit_diff_matches_whole_file_diff_and_patch() {
        let old: String = (1..=200).map(|i| format!("line {i:03}\n")).collect();
        let applied = apply_edits_to_normalized_content(
            &old,
            &[
                edit("line 010\n", "LINE 010\nEXTRA 010\n"),
                edit("line 100\n", "LINE 100\n"),
                edit("line 190\n", ""),
            ],
            "big.txt",
        )
        .unwrap();
        let windowed = generate_edit_diff(
            "big.txt",
            &applied.base_content,
            &applied.new_content,
            &applied.replacements,
            4,
        );
        let (whole_diff, whole_first) =
            generate_diff_string(&applied.base_content, &applied.new_content, 4);
        let whole_patch =
            generate_unified_patch("big.txt", &applied.base_content, &applied.new_content, 4);
        assert_eq!(windowed.first_changed_line, whole_first);
        assert_eq!(windowed.diff, whole_diff);
        assert_eq!(windowed.patch, whole_patch);
    }

    #[test]
    fn the_display_diff_numbers_lines_and_collapses_gaps() {
        let old: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        let new = old
            .replace("line 5\n", "LINE 5\n")
            .replace("line 25\n", "LINE 25\n");
        let (diff, first) = generate_diff_string(&old, &new, 2);
        assert_eq!(first, Some(5));
        assert!(diff.contains("- 5 line 5"), "{diff}");
        assert!(diff.contains("+ 5 LINE 5"), "{diff}");
        assert!(diff.contains("   ..."), "{diff}");
        assert!(!diff.contains("line 15"), "{diff}");
    }

    #[test]
    fn the_patch_is_a_unified_diff() {
        let patch = generate_unified_patch("a.txt", "Hello, world!", "Hello, testing!", 4);
        assert!(patch.starts_with("--- a.txt\n+++ a.txt\n@@"), "{patch}");
        assert!(patch.contains("-Hello, world!"));
        assert!(patch.contains("+Hello, testing!"));
    }
}
