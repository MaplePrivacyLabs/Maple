/// Longest chunk sent to text-to-speech, in words. Mirrors the Maple web
/// app; the model handles short passages best.
const SPEECH_CHUNK_MAX_WORDS: usize = 300;

/// Split markdown into plain-text chunks for text-to-speech: fenced code
/// and rules are dropped, inline markup is stripped, and paragraphs are
/// grouped up to [`SPEECH_CHUNK_MAX_WORDS`].
pub fn speech_chunks(text: &str) -> Vec<String> {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_fence = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }
        let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
        let is_rule = compact.len() >= 3
            && (compact.chars().all(|c| c == '-')
                || compact.chars().all(|c| c == '*')
                || compact.chars().all(|c| c == '_'));
        let spoken = if is_rule {
            String::new()
        } else {
            strip_inline_markdown(trimmed)
        };
        if spoken.is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            continue;
        }
        if !current.is_empty() {
            current.push(' ');
        }
        current.push_str(&spoken);
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }

    let mut chunks: Vec<String> = Vec::new();
    let mut chunk = String::new();
    let mut chunk_words = 0;
    for paragraph in paragraphs {
        let words = paragraph.split_whitespace().count();
        if chunk_words > 0 && chunk_words + words > SPEECH_CHUNK_MAX_WORDS {
            chunks.push(std::mem::take(&mut chunk));
            chunk_words = 0;
        }
        if words > SPEECH_CHUNK_MAX_WORDS {
            // One very long paragraph: split by sentence-ish boundaries.
            let mut piece = String::new();
            let mut piece_words = 0;
            for word in paragraph.split_whitespace() {
                if !piece.is_empty() {
                    piece.push(' ');
                }
                piece.push_str(word);
                piece_words += 1;
                let ends_sentence = word.ends_with(['.', '!', '?', ';', ':']);
                if piece_words >= SPEECH_CHUNK_MAX_WORDS
                    || (piece_words >= SPEECH_CHUNK_MAX_WORDS / 2 && ends_sentence)
                {
                    chunks.push(std::mem::take(&mut piece));
                    piece_words = 0;
                }
            }
            if !piece.is_empty() {
                chunk = piece;
                chunk_words = piece_words;
            }
            continue;
        }
        if !chunk.is_empty() {
            chunk.push(' ');
        }
        chunk.push_str(&paragraph);
        chunk_words += words;
    }
    if !chunk.is_empty() {
        chunks.push(chunk);
    }
    split_first_chunk(chunks)
}

/// Words in the opening chunk before the first sentence end that closes
/// it. Synthesis takes seconds per chunk, so a short opener starts
/// playback sooner while the rest is still on the way.
const SPEECH_FIRST_CHUNK_WORDS: usize = 40;

fn split_first_chunk(mut chunks: Vec<String>) -> Vec<String> {
    let Some(first) = chunks.first() else {
        return chunks;
    };
    let words: Vec<&str> = first.split_whitespace().collect();
    if words.len() <= SPEECH_FIRST_CHUNK_WORDS * 2 {
        return chunks;
    }
    let Some(split_at) = words
        .iter()
        .enumerate()
        .skip(SPEECH_FIRST_CHUNK_WORDS)
        .take(SPEECH_FIRST_CHUNK_WORDS)
        .find(|(_, word)| word.ends_with(['.', '!', '?', ';', ':']))
        .map(|(ix, _)| ix + 1)
    else {
        return chunks;
    };
    let opener = words[..split_at].join(" ");
    let rest = words[split_at..].join(" ");
    chunks[0] = rest;
    chunks.insert(0, opener);
    chunks
}

/// Drop heading marks, list markers, emphasis, inline code ticks, and
/// link targets from one markdown line.
fn strip_inline_markdown(line: &str) -> String {
    let mut rest = line.trim_start_matches('#').trim_start();
    rest = rest.trim_start_matches('>').trim_start();
    if let Some(stripped) = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))
    {
        rest = stripped;
    } else if let Some(dot) = rest.find(". ")
        && dot <= 3
        && rest[..dot].chars().all(|c| c.is_ascii_digit())
    {
        rest = &rest[dot + 2..];
    }
    if let Some(stripped) = rest
        .strip_prefix("[ ] ")
        .or_else(|| rest.strip_prefix("[x] "))
    {
        rest = stripped;
    }

    // Links: keep the label, drop the target. Images: drop entirely.
    let mut out = String::with_capacity(rest.len());
    let mut chars = rest.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '!' if chars.peek() == Some(&'[') => {
                let tail: String = chars.clone().skip(1).collect();
                if let Some((_, skip)) = link_span(&tail) {
                    // The `[` and the span behind it.
                    for _ in 0..=skip {
                        chars.next();
                    }
                }
            }
            '[' => {
                let tail: String = chars.clone().collect();
                match link_span(&tail) {
                    Some((label, skip)) => {
                        out.push_str(label);
                        for _ in 0..skip {
                            chars.next();
                        }
                    }
                    None => out.push(c),
                }
            }
            '*' | '_' | '`' | '~' => {}
            _ => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A link `label](target)` at the start of `tail` (the text after `[`):
/// the label and the number of characters through the closing `)`. The
/// count is in characters, since the caller advances a char iterator.
/// `None` when the first `]` is not followed by `(`, so an unrelated
/// bracket pair earlier in the line is left alone.
fn link_span(tail: &str) -> Option<(&str, usize)> {
    let close = tail.find(']')?;
    let rest = &tail[close..];
    if !rest.starts_with("](") {
        return None;
    }
    let end = rest.find(')')?;
    Some((&tail[..close], tail[..close + end + 1].chars().count()))
}

#[cfg(test)]
mod speech_tests {
    use super::*;

    #[test]
    fn chunks_drop_code_and_markup() {
        let text = "# Title\n\nSee [the docs](https://x.y) for **bold** `code`.\n\n```rs\nfn x() {}\n```\n\n---\n\n- item one\n1. item two\n![alt](img.png)";
        assert_eq!(
            speech_chunks(text),
            vec!["Title See the docs for bold code. item one item two".to_string()]
        );
    }

    #[test]
    fn links_strip_by_character_not_byte() {
        assert_eq!(strip_inline_markdown("[café](x) rest"), "café rest");
        assert_eq!(strip_inline_markdown("![ünï](p.png) after"), "after");
        assert_eq!(
            strip_inline_markdown("see [naïve](https://x.y/ü)!"),
            "see naïve!"
        );
    }

    #[test]
    fn unrelated_brackets_are_not_links() {
        assert_eq!(strip_inline_markdown("a [b] c [d](e) f"), "a [b] c d f");
        assert_eq!(
            strip_inline_markdown("see [x] then (y)"),
            "see [x] then (y)"
        );
        assert_eq!(strip_inline_markdown("![alt] no link"), "[alt] no link");
    }

    #[test]
    fn chunks_group_paragraphs_up_to_the_word_cap() {
        let paragraph = "word ".repeat(200).trim().to_string();
        let text = format!("{paragraph}\n\n{paragraph}\n\n{paragraph}");
        let chunks = speech_chunks(&text);
        // No sentence end in the opener, so it is not split off.
        assert_eq!(chunks.len(), 3);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.split_whitespace().count() == 200)
        );
    }

    #[test]
    fn a_short_opener_is_split_off_at_a_sentence() {
        let sentence = "one two three four five six seven eight nine ten. ";
        let chunks = speech_chunks(&sentence.repeat(12));
        assert_eq!(chunks[0].split_whitespace().count(), 50);
        assert!(chunks[0].ends_with("ten."));
        assert_eq!(chunks[1].split_whitespace().count(), 70);
    }

    #[test]
    fn a_long_paragraph_splits_at_sentences() {
        let sentence = "one two three four five six seven eight nine ten. ";
        let text = sentence.repeat(50);
        let chunks = speech_chunks(&text);
        assert!(chunks.len() >= 2);
        assert!(
            chunks
                .iter()
                .all(|chunk| chunk.split_whitespace().count() <= SPEECH_CHUNK_MAX_WORDS)
        );
        assert!(chunks.iter().all(|chunk| chunk.ends_with('.')));
    }

    #[test]
    fn blank_text_has_no_chunks() {
        assert!(speech_chunks("```\ncode only\n```").is_empty());
        assert!(speech_chunks("   \n\n").is_empty());
    }
}
