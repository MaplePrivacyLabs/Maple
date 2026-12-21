//! Chart colors resolved from the active Maple Work theme (`ui::theme::chart`),
//! preserving adjacent color-vision ΔE separation across light and dark themes.

use super::model::{Origin, SeriesKey, TokenKind};
use crate::ui::theme;

pub(super) fn series(key: SeriesKey) -> u32 {
    let palette = theme::chart();
    match key {
        // A slot past the palette draws as the rest rather than panicking.
        SeriesKey::Model(slot) => palette
            .series
            .get(slot)
            .copied()
            .unwrap_or(palette.more_models),
        SeriesKey::MoreModels => palette.more_models,
        SeriesKey::Origin(origin) => self::origin(origin),
        SeriesKey::Plan => palette.plan,
        SeriesKey::Extra => palette.extra,
        SeriesKey::Token(kind) => token(kind),
    }
}

pub(super) fn origin(origin: Origin) -> u32 {
    let palette = theme::chart();
    match origin {
        Origin::Chat => palette.chat,
        Origin::Work => palette.work,
        Origin::Proxy => palette.proxy,
        Origin::Api => palette.api,
    }
}

pub(super) fn token(kind: TokenKind) -> u32 {
    let palette = theme::chart();
    match kind {
        TokenKind::Input => palette.input,
        TokenKind::Cached => palette.cached,
        TokenKind::Output => palette.output,
    }
}

pub(super) fn model(model: &str, named_models: &[String]) -> u32 {
    series(
        named_models
            .iter()
            .position(|id| id == model)
            .map(SeriesKey::Model)
            .unwrap_or(SeriesKey::MoreModels),
    )
}

pub(super) fn grid() -> u32 {
    theme::chart().grid
}

pub(super) fn axis() -> u32 {
    theme::chart().axis
}
