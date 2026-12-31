//! Keep a long message in independently laid out, stable pieces. The task
//! still owns exactly one message. File links are parsed on the whole source.
//! Splitting at the first limit (instead of balancing the parts) lets an
//! append reuse every completed piece, even with a slow or suspended client.
use unicode_segmentation::UnicodeSegmentation;

const LINES: usize = 32;
const BYTES: usize = 2_048;

pub(super) fn first(text: &str) -> &str {
    // Prefer a hard line break. Count lines as well as bytes so thousands
    // of short lines never form one enormous native text view.
    let prefix = &text[..text.floor_char_boundary(BYTES)];
    let mut last_break = None;
    for (n, (i, _)) in prefix.match_indices('\n').enumerate() {
        if n + 1 == LINES {
            return &text[..=i];
        }
        last_break = Some(i);
    }
    if prefix.len() == text.len() {
        return text;
    }
    if let Some(i) = last_break {
        return &text[..=i];
    }
    // A long paragraph, minified file, or one very long URL. A grapheme
    // can span the byte boundary, so inspect the full source on this path.
    let mut word = None;
    let mut end = 0;
    for (start, cluster) in text.grapheme_indices(true) {
        let next = start + cluster.len();
        if next > BYTES && end > 0 {
            break;
        }
        end = next;
        if cluster.chars().all(char::is_whitespace) {
            word = Some(end);
        }
    }
    &text[..word.unwrap_or(end)]
}
