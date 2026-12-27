//! Parse a whole reply before cutting its layout into native-sized pieces.
//! A fence, emphasis, link or list may cross an arbitrary piece boundary.
//! Keep the original source in every piece for exact copy and speech.
use super::TranscriptRow;
use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

#[derive(Clone, Debug, Default, PartialEq, Eq, uniffi::Enum)]
pub enum BlockStyle {
    #[default]
    Paragraph,
    Heading {
        level: u8,
    },
    Code {
        language: String,
        start: u64,
    },
    Rule,
    Table {
        header: bool,
        columns: u16,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, uniffi::Record)]
pub struct RichBlock {
    pub style: BlockStyle,
    pub indent: u8,
    pub marker: Option<String>,
    pub quote: bool,
    pub spans: Vec<RichSpan>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, uniffi::Record)]
pub struct RichSpan {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub mono: bool,
    pub strike: bool,
    pub link: Option<String>,
    pub column: u16,
}

fn web(destination: &str) -> Option<String> {
    let (scheme, rest) = destination.split_once("://")?;
    (destination.len() <= 2048
        && !rest.is_empty()
        && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !destination
            .chars()
            .any(|c| c.is_control() || c.is_whitespace()))
    .then(|| destination.into())
}

/// Never put a file URL into a platform text control. Recognize only
/// canonical chat IDs. The app still checks membership on every tap.
fn phone_link(target: &str) -> Option<String> {
    let id = target.strip_prefix("file:///maple/")?;
    let uuid = uuid::Uuid::try_parse_ascii(id.as_bytes()).ok()?;
    (!uuid.is_nil() && uuid.to_string() == id).then(|| format!("maple-file://chat/{id}"))
}

#[derive(Default)]
struct Builder {
    phone: bool,
    style: BlockStyle,
    lists: Vec<Option<u64>>,
    marker: Option<String>,
    code_start: bool,
    quotes: usize,
    emphasis: usize,
    strong: usize,
    strike: usize,
    link: Option<String>,
    columns: u16,
    column: u16,
    boundary: bool,
    piece: usize,
    weight: usize,
}

impl Builder {
    fn block(&mut self, style: BlockStyle) {
        self.style = style;
        self.boundary = true;
        self.column = 0;
    }

    // A maliciously dense or deeply nested document must not amplify the
    // reply into an unbounded view tree. Fall back to the original text.
    fn emit(
        &mut self,
        rows: &mut [TranscriptRow],
        mut at: usize,
        mut value: &str,
        mono: bool,
    ) -> Option<()> {
        // Anchor the copy control to the first visible piece, even if the
        // opening fence falls at the end of the previous piece.
        if std::mem::take(&mut self.code_start)
            && let BlockStyle::Code { start, .. } = &mut self.style
        {
            *start = at as u64;
        }
        loop {
            while rows
                .get(self.piece + 1)
                .is_some_and(|r| r.offset as usize <= at)
            {
                self.piece += 1;
                self.boundary = true;
            }
            let row = &mut rows[self.piece];
            let room = (row.offset as usize + row.text.len()).saturating_sub(at);
            let n = if row.more {
                value.floor_char_boundary(room.min(value.len()))
            } else {
                value.len()
            };
            let (text, rest) = value.split_at(n);
            let blocks = row.blocks.get_or_insert_default();
            if self.boundary || blocks.is_empty() {
                if blocks.len() >= 80 {
                    return None;
                }
                blocks.push(RichBlock {
                    style: self.style.clone(),
                    indent: self.lists.len().min(6) as u8,
                    marker: self.marker.take(),
                    quote: self.quotes > 0,
                    spans: Vec::new(),
                });
                self.boundary = false;
            }
            let spans = &mut blocks.last_mut()?.spans;
            let mut span = RichSpan {
                text: String::new(),
                bold: self.strong > 0,
                italic: self.emphasis > 0,
                mono,
                strike: self.strike > 0,
                link: self.link.clone(),
                column: self.column,
            };
            if let Some(last) = spans.last_mut()
                && last.column == span.column
                && last.link == span.link
                && (last.bold, last.italic, last.mono, last.strike)
                    == (span.bold, span.italic, span.mono, span.strike)
            {
                last.text.push_str(text);
            } else {
                self.weight = self
                    .weight
                    .checked_sub(32 + span.link.as_ref().map_or(0, String::len))?;
                span.text.push_str(text);
                spans.push(span);
            }
            if rest.is_empty() {
                break;
            }
            at = row.offset as usize + row.text.len();
            value = rest;
        }
        Some(())
    }

    fn prose(&mut self, rows: &mut [TranscriptRow], mut at: usize, mut text: &str) -> Option<()> {
        if self.link.is_some() || matches!(self.style, BlockStyle::Code { .. }) {
            return self.emit(rows, at, text, false);
        }
        // Do not linkify code. Never open a file, custom scheme or web
        // destination automatically, even for image syntax.
        while let Some(pos) = text.find("http") {
            let (before, rest) = text.split_at(pos);
            let probe = &rest[..rest.floor_char_boundary(rest.len().min(2049))];
            let end = probe
                .find(|c: char| c.is_whitespace() || "<>\"".contains(c))
                .unwrap_or(probe.len());
            let candidate = rest[..end].trim_end_matches(['.', ',', ';', ':', ')', ']', '!', '?']);
            let Some(url) = web(candidate) else {
                self.emit(rows, at, &text[..pos + 4], false)?;
                at += pos + 4;
                text = &rest[4..];
                continue;
            };
            if !before.is_empty() {
                self.emit(rows, at, before, false)?;
            }
            self.link = Some(url);
            self.emit(rows, at + pos, candidate, false)?;
            self.link = None;
            at += pos + candidate.len();
            text = &rest[candidate.len()..];
        }
        if !text.is_empty() {
            self.emit(rows, at, text, false)?;
        }
        Some(())
    }

    fn parse(&mut self, source: &str, rows: &mut [TranscriptRow]) -> Option<()> {
        self.weight = source.len().saturating_mul(4).clamp(4096, 2_097_152);
        let options =
            Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
        for (event, range) in Parser::new_ext(source, options).into_offset_iter() {
            let at = range.start;
            match event {
                Event::Start(tag) => match tag {
                    Tag::Heading { level, .. } => {
                        self.block(BlockStyle::Heading { level: level as u8 })
                    }
                    Tag::Paragraph | Tag::HtmlBlock => self.block(BlockStyle::Paragraph),
                    Tag::BlockQuote(_) => self.quotes += 1,
                    Tag::CodeBlock(info) => {
                        let language = match info {
                            CodeBlockKind::Fenced(v) => v
                                .split_whitespace()
                                .next()
                                .unwrap_or("")
                                .chars()
                                .take(40)
                                .collect(),
                            _ => String::new(),
                        };
                        self.code_start = true;
                        self.block(BlockStyle::Code {
                            language,
                            start: at as u64,
                        });
                    }
                    Tag::List(n) => self.lists.push(n),
                    Tag::Item => {
                        self.block(BlockStyle::Paragraph);
                        self.marker = Some(match self.lists.last_mut() {
                            Some(Some(n)) => {
                                let label = format!("{n}.");
                                *n = n.saturating_add(1);
                                label
                            }
                            _ => "•".into(),
                        });
                    }
                    Tag::Strong => self.strong += 1,
                    Tag::Emphasis => self.emphasis += 1,
                    Tag::Strikethrough => self.strike += 1,
                    Tag::Link { dest_url, .. } => {
                        self.link = web(&dest_url).or_else(|| {
                            if self.phone {
                                phone_link(&dest_url)
                            } else {
                                None
                            }
                        });
                    }
                    Tag::Table(align) => {
                        if align.len() > 32 {
                            return None;
                        }
                        self.columns = align.len() as u16;
                    }
                    Tag::TableHead | Tag::TableRow => self.block(BlockStyle::Table {
                        header: matches!(tag, Tag::TableHead),
                        columns: self.columns,
                    }),
                    _ => {}
                },
                Event::End(tag) => match tag {
                    TagEnd::Strong => self.strong -= 1,
                    TagEnd::Emphasis => self.emphasis -= 1,
                    TagEnd::Strikethrough => self.strike -= 1,
                    TagEnd::BlockQuote(_) => self.quotes -= 1,
                    TagEnd::Link => self.link = None,
                    TagEnd::List(_) => {
                        self.lists.pop();
                    }
                    TagEnd::Item => self.marker = None,
                    TagEnd::TableCell => self.column += 1,
                    TagEnd::CodeBlock | TagEnd::Heading(_) | TagEnd::Table | TagEnd::Paragraph => {
                        self.block(BlockStyle::Paragraph)
                    }
                    _ => {}
                },
                Event::Rule => {
                    self.block(BlockStyle::Rule);
                    self.emit(rows, at, "", false)?;
                    self.block(BlockStyle::Paragraph);
                }
                Event::TaskListMarker(checked) => {
                    self.marker = Some(if checked { "☑" } else { "☐" }.into())
                }
                Event::Code(s) => self.emit(rows, at, &s, true)?,
                Event::Text(s) => self.prose(rows, at, &s)?,
                Event::Html(s) | Event::InlineHtml(s) => self.emit(rows, at, &s, false)?,
                Event::SoftBreak | Event::HardBreak => self.emit(rows, at, "\n", false)?,
                _ => {}
            }
        }
        Some(())
    }
}

pub(super) fn project(source: &str, rows: &mut [TranscriptRow], phone: bool) {
    // Avoid doubling plain messages, including long unformatted streams.
    if source.is_empty()
        || source.len() > 2_097_152
        || !(source.contains([
            '#', '[', '~', '*', '_', '>', '<', '\x60', '|', '-', '+', '\\',
        ]) || source.contains(". ")
            || source.contains("http"))
    {
        return;
    }
    if (Builder {
        phone,
        ..Default::default()
    })
    .parse(source, rows)
    .is_none()
    {
        for row in rows {
            row.blocks = None;
        }
    } else if rows.iter().any(|row| row.blocks.is_some()) {
        // A piece containing only a fence end or blank lines has no visible content.
        for row in rows {
            row.blocks.get_or_insert_default();
        }
    }
}
