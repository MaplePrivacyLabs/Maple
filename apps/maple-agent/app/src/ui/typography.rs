//! Chat reading typography: family, size, and line-height that apply to
//! the transcript and composer. Chrome stays Manrope 14; this module is
//! the user-facing reading face. It also holds the helpers that fit a
//! line of text to its box.

use std::sync::atomic::{AtomicU8, Ordering};

use gpui::{Div, prelude::*, px, relative};

use crate::assets;

/// Chat faces the user can pick in Settings → Chat appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatFontFamily {
    /// SF Pro / Segoe UI / the platform UI face. Default.
    System,
    /// Brand kit body face.
    Manrope,
    /// Geist Sans, paired with the bundled Geist Mono.
    Geist,
    /// Georgia. Stock macOS has it; New York and named SF Pro Text do not.
    Serif,
}

pub const CHAT_FONT_SIZE_MIN: u8 = 13;
pub const CHAT_FONT_SIZE_MAX: u8 = 24;
pub const DEFAULT_CHAT_FONT_SIZE: u8 = 14;
/// Matching the Research web app's chat line-height.
const CHAT_LINE_HEIGHT: f32 = 1.65;

const FAMILY_SYSTEM: u8 = 0;
const FAMILY_MANROPE: u8 = 1;
const FAMILY_GEIST: u8 = 2;
const FAMILY_SERIF: u8 = 3;

static FAMILY: AtomicU8 = AtomicU8::new(FAMILY_SYSTEM);
static SIZE: AtomicU8 = AtomicU8::new(DEFAULT_CHAT_FONT_SIZE);

/// Serializes live typography writes in tests. Chat tests that call
/// `apply_defaults` must take this too: that path stores these atomics.
#[cfg(test)]
pub(crate) static APPLY_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

impl ChatFontFamily {
    pub const ALL: [Self; 4] = [Self::System, Self::Manrope, Self::Geist, Self::Serif];

    /// Unknown values, including the retired `"sf-pro"` picker id, fall
    /// back to System. `.SystemUIFont` already is SF Pro on macOS.
    pub fn parse(value: &str) -> Self {
        match value {
            "manrope" => Self::Manrope,
            "geist" => Self::Geist,
            "serif" => Self::Serif,
            _ => Self::System,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Manrope => "manrope",
            Self::Geist => "geist",
            Self::Serif => "serif",
        }
    }

    fn family_name(self) -> &'static str {
        match self {
            Self::System => assets::FONT_SYSTEM,
            Self::Manrope => assets::FONT_BODY,
            Self::Geist => assets::FONT_GEIST,
            Self::Serif => assets::FONT_SERIF,
        }
    }
}

pub fn clamp_chat_font_size(size: u8) -> u8 {
    size.clamp(CHAT_FONT_SIZE_MIN, CHAT_FONT_SIZE_MAX)
}

/// Install the live reading face. Chat render reads this every frame, so
/// a settings change does not need to rebuild cached markdown.
pub fn apply(family: ChatFontFamily, size: u8) {
    FAMILY.store(
        match family {
            ChatFontFamily::System => FAMILY_SYSTEM,
            ChatFontFamily::Manrope => FAMILY_MANROPE,
            ChatFontFamily::Geist => FAMILY_GEIST,
            ChatFontFamily::Serif => FAMILY_SERIF,
        },
        Ordering::Relaxed,
    );
    SIZE.store(clamp_chat_font_size(size), Ordering::Relaxed);
}

pub fn chat_font_family() -> ChatFontFamily {
    match FAMILY.load(Ordering::Relaxed) {
        FAMILY_MANROPE => ChatFontFamily::Manrope,
        FAMILY_GEIST => ChatFontFamily::Geist,
        FAMILY_SERIF => ChatFontFamily::Serif,
        _ => ChatFontFamily::System,
    }
}

pub fn chat_font_size() -> u8 {
    clamp_chat_font_size(SIZE.load(Ordering::Relaxed))
}

/// Fenced code block size: 13 px beside the default 14 px body, scaled
/// with the live chat size so code keeps pace with larger prose.
pub fn code_block_font_size() -> gpui::Pixels {
    let body = f32::from(chat_font_size());
    px((body * 13. / 14.).round())
}

/// Markdown heading size relative to the live chat body size, matching
/// the Research web app's em scale.
pub fn heading_size(level: pulldown_cmark::HeadingLevel) -> gpui::Pixels {
    let body = f32::from(chat_font_size());
    let em = match level {
        pulldown_cmark::HeadingLevel::H1 => 2.0,
        pulldown_cmark::HeadingLevel::H2 => 1.5,
        pulldown_cmark::HeadingLevel::H3 => 1.25,
        pulldown_cmark::HeadingLevel::H4 => 1.0,
        pulldown_cmark::HeadingLevel::H5 | pulldown_cmark::HeadingLevel::H6 => 0.875,
    };
    px((body * em).round())
}

/// How wide `text` runs on one line as GPUI's line wrapper measures it:
/// each character's own width, summed, before kerning. Text wraps in any
/// box narrower than this, even where the kerned line would fit.
pub(crate) fn single_line_width(
    window: &gpui::Window,
    text: &str,
    family: &'static str,
    font_size: gpui::Pixels,
) -> gpui::Pixels {
    single_line_width_weighted(window, text, family, gpui::FontWeight::NORMAL, font_size)
}

/// Same as [`single_line_width`] for an explicit font weight (for example
/// `FontWeight::MEDIUM` strip chips and the Queue pill), so localized labels
/// like German `Einreihen` are sized accurately in a single frame.
pub(crate) fn single_line_width_weighted(
    window: &gpui::Window,
    text: &str,
    family: &'static str,
    weight: gpui::FontWeight,
    font_size: gpui::Pixels,
) -> gpui::Pixels {
    let text_system = window.text_system();
    let mut font = gpui::font(family);
    font.weight = weight;
    let font_id = text_system.resolve_font(&font);
    text.chars()
        .map(|character| text_system.layout_width(font_id, font_size, character))
        .fold(px(0.), |width, character| width + character)
}

/// Holds a line's last two words together with a no-break space, so text
/// that wraps never leaves its last word alone on a line. Line breaking
/// follows Unicode's rules, which never break at a no-break space.
pub(crate) fn keep_last_words_together(text: &str) -> gpui::SharedString {
    let text = text.trim_end();
    if let Some(space) = text.rfind(' ') {
        let head = text[..space].trim_end();
        if !head.is_empty() {
            return format!("{head}\u{a0}{}", &text[space + 1..]).into();
        }
    }
    text.to_string().into()
}

/// Emphasis in chat markdown: SemiBold, not Bold. Manrope 700 at body
/// size fills in counters; the brand kit reserves 700 for micro captions.
pub fn emphasis_weight() -> gpui::FontWeight {
    gpui::FontWeight::SEMIBOLD
}

/// Apply only the face, leaving size, weight, and style to the caller
/// or the cascade. `Styled::font()` would pin those to Normal.
pub fn with_family<T: Styled>(el: T, family: ChatFontFamily) -> T {
    el.font_family(family.family_name())
}

/// Apply the live chat face, size, and 1.65 line-height to a container.
/// Children inherit, so wrap transcript messages and the composer input.
pub fn chat_reading(el: Div) -> Div {
    with_family(el, chat_font_family())
        .text_size(px(f32::from(chat_font_size())))
        .line_height(relative(CHAT_LINE_HEIGHT))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            apply(ChatFontFamily::System, DEFAULT_CHAT_FONT_SIZE);
        }
    }

    #[test]
    fn unknown_family_is_system() {
        assert_eq!(ChatFontFamily::parse("system"), ChatFontFamily::System);
        assert_eq!(ChatFontFamily::parse(""), ChatFontFamily::System);
        assert_eq!(ChatFontFamily::parse("comic-sans"), ChatFontFamily::System);
        assert_eq!(ChatFontFamily::parse("sf-pro"), ChatFontFamily::System);
        assert_eq!(ChatFontFamily::parse("manrope"), ChatFontFamily::Manrope);
        assert_eq!(ChatFontFamily::parse("geist"), ChatFontFamily::Geist);
        assert_eq!(ChatFontFamily::parse("serif"), ChatFontFamily::Serif);
    }

    #[test]
    fn size_clamps_to_the_web_range() {
        assert_eq!(clamp_chat_font_size(12), 13);
        assert_eq!(clamp_chat_font_size(15), 15);
        assert_eq!(clamp_chat_font_size(19), 19);
        assert_eq!(clamp_chat_font_size(24), 24);
        assert_eq!(clamp_chat_font_size(25), 24);
    }

    #[test]
    fn apply_is_visible_to_readers() {
        let _guard = APPLY_LOCK.lock();
        let _restore = Restore;
        apply(ChatFontFamily::Geist, 17);
        assert_eq!(chat_font_family(), ChatFontFamily::Geist);
        assert_eq!(chat_font_size(), 17);
    }

    #[test]
    fn heading_scale_follows_body_size() {
        let _guard = APPLY_LOCK.lock();
        let _restore = Restore;
        apply(ChatFontFamily::System, 15);
        assert_eq!(heading_size(pulldown_cmark::HeadingLevel::H1), px(30.));
        assert_eq!(heading_size(pulldown_cmark::HeadingLevel::H2), px(23.));
        assert_eq!(heading_size(pulldown_cmark::HeadingLevel::H3), px(19.));
    }

    #[test]
    fn code_block_scale_follows_body_size() {
        let _guard = APPLY_LOCK.lock();
        let _restore = Restore;
        for (body, code) in [(13, 12.), (14, 13.), (18, 17.), (24, 22.)] {
            apply(ChatFontFamily::System, body);
            assert_eq!(code_block_font_size(), px(code), "body {body}");
        }
    }
}
