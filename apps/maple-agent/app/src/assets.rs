//! Embedded assets: brand fonts and SVG icons. Files live in `app/assets`
//! and are compiled into the binary so the app has no runtime asset path.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

macro_rules! assets {
    ($($path:literal),* $(,)?) => {
        const ASSETS: &[(&str, &[u8])] = &[
            $(($path, include_bytes!(concat!("../assets/", $path))),)*
        ];
    };
}

assets!(
    // A Maple Christmas, exported from the square-dot prototype.
    "materials/christmas-hills.png",
    "materials/christmas-light-hills.png",
    "materials/christmas-light-sky.png",
    "materials/christmas-light-tree.png",
    "materials/christmas-sky.png",
    "materials/christmas-tree.png",
    "materials/snowcap.png",
    // A material's metal: the sheet behind the sidebars, 300x1100 pt at
    // its scale (2x brushed, 1x Enamel's glaze); the plate set into bubbles
    // and the selected row; the send key's coin, three times its size.
    "materials/enamel-sheet.png",
    "materials/gilded-coin.png",
    "materials/gilded-plate.png",
    "materials/gilded-sheet.png",
    "materials/titanium-plate.png",
    "materials/titanium-sheet.png",
    // Theme thumbnails and swatches, 240x150 pt at 2x.
    "themes/carbon.png",
    "themes/christmas.png",
    "themes/christmas-light.png",
    "themes/cloud.png",
    "themes/dracula.png",
    "themes/enamel.png",
    "themes/gilded.png",
    "themes/graphite.png",
    "themes/mecha.png",
    "themes/olive.png",
    "themes/patina.png",
    "themes/steel.png",
    "themes/titanium.png",
    // Each catalog app's own logo; icons/apps/SOURCES.md says where each came from.
    "icons/apps/airtable.png",
    "icons/apps/atlassian.png",
    "icons/apps/clickup.png",
    "icons/apps/cloudflare.png",
    "icons/apps/dropbox.png",
    "icons/apps/evernote.png",
    "icons/apps/gitlab.png",
    "icons/apps/home-assistant.png",
    "icons/apps/intercom.png",
    "icons/apps/linear.png",
    "icons/apps/miro.png",
    "icons/apps/monday.png",
    "icons/apps/notion.png",
    "icons/apps/paypal.png",
    "icons/apps/playwright.png",
    "icons/apps/privacy.png",
    "icons/apps/sentry.png",
    "icons/apps/square.png",
    "icons/apps/stripe.png",
    "icons/apps/supabase.png",
    "icons/apps/todoist.png",
    "icons/apps/vana.png",
    "icons/apps/vercel.png",
    "icons/apps/wix.png",
    "icons/apps/wordpress.png",
    "icons/apps/xcode.png",
    "icons/apps/zapier.png",
    // Agent marks: one-colour copies of the mark in each vendor's favicon
    // (grok.com/images/favicon.svg, antigravity.google/favicon.svg), fetched
    // 2026-11-26. Each is a trademark of its owner, used only to name the agent.
    "icons/antigravity-mark.svg",
    "icons/archive-restore.svg",
    "icons/archive.svg",
    "icons/arrow-down.svg",
    "icons/arrow-left.svg",
    "icons/arrow-right.svg",
    "icons/arrow-up.svg",
    "icons/brain.svg",
    "icons/check.svg",
    "icons/chevron-down.svg",
    "icons/chevron-right.svg",
    "icons/circle-alert.svg",
    // Claude mark (simple-icons, CC0) for the Claude Code integration card.
    "icons/claude-mark.svg",
    "icons/coins.svg",
    "icons/copy.svg",
    "icons/credit-card.svg",
    // Contrast-safe partner marks published at https://cua.ai/branding.
    "icons/cua-mark-black.svg",
    "icons/cua-mark-white.svg",
    "icons/download.svg",
    "icons/effort-burst.svg",
    "icons/ellipsis.svg",
    "icons/external-link.svg",
    "icons/eye.svg",
    "icons/file-text.svg",
    "icons/folder-open.svg",
    "icons/folder-plus.svg",
    "icons/folder.svg",
    "icons/gauge.svg",
    "icons/globe.svg",
    "icons/grok-mark.svg",
    "icons/image.svg",
    "icons/info.svg",
    "icons/key-round.svg",
    "icons/keyboard.svg",
    "icons/layout-grid.svg",
    "icons/list-filter.svg",
    "icons/loader-circle.svg",
    "icons/lock.svg",
    "icons/mic.svg",
    "icons/maple-mark.svg",
    // The mark alone in a square box, for the Maple subagent integration card.
    "icons/maple-square-mark.svg",
    "icons/maple-wordmark.svg",
    "icons/maximize-2.svg",
    "icons/message-square.svg",
    "icons/minimize-2.svg",
    "icons/monitor.svg",
    // OpenAI mark (simple-icons, CC0) for the Codex integration card.
    "icons/openai-mark.svg",
    "icons/paperclip.svg",
    "icons/paintbrush.svg",
    "icons/pin.svg",
    "icons/plus.svg",
    "icons/puzzle.svg",
    "icons/rotate-ccw.svg",
    "icons/rotate-cw.svg",
    "icons/search.svg",
    "icons/panel-left.svg",
    "icons/pencil.svg",
    "icons/plug.svg",
    "icons/settings.svg",
    "icons/shield-check.svg",
    "icons/shield-user.svg",
    "icons/bauble.svg",
    "icons/snow.svg",
    "icons/snow-paused.svg",
    "icons/square-pen.svg",
    "icons/square.svg",
    "icons/terminal.svg",
    "icons/trash-2.svg",
    "icons/triangle-alert.svg",
    "icons/undo-2.svg",
    "icons/users.svg",
    "icons/volume-2.svg",
    "icons/wand-sparkles.svg",
    "icons/wrench.svg",
    "icons/x.svg",
    "icons/zap.svg",
);

/// Font files registered with the text system at startup.
pub const FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/Manrope-Regular.ttf"),
    include_bytes!("../assets/fonts/Manrope-Medium.ttf"),
    include_bytes!("../assets/fonts/Manrope-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Manrope-Bold.ttf"),
    include_bytes!("../assets/fonts/Array-Regular.otf"),
    include_bytes!("../assets/fonts/Geist-Regular.ttf"),
    include_bytes!("../assets/fonts/Geist-Medium.ttf"),
    include_bytes!("../assets/fonts/Geist-SemiBold.ttf"),
    include_bytes!("../assets/fonts/Geist-Bold.ttf"),
    include_bytes!("../assets/fonts/Geist-Italic.ttf"),
    include_bytes!("../assets/fonts/GeistMono-Regular.ttf"),
    include_bytes!("../assets/fonts/GeistMono-Medium.ttf"),
    include_bytes!("../assets/fonts/GeistMono-SemiBold.ttf"),
];

/// Body font for chrome (brand kit: `--font-body`).
pub const FONT_BODY: &str = "Manrope";
/// Display font for headings (brand kit: `--font-display`).
pub const FONT_DISPLAY: &str = "Array";
/// Code font (brand kit: `--font-mono`). Bundled static Regular / Medium
/// / SemiBold, so markdown strong and inline code keep their weight.
pub const FONT_MONO: &str = "Geist Mono";
/// Optional chat reading face. Bundled static Regular through Bold;
/// gpui/font-kit does not apply variable `wght` axes.
pub const FONT_GEIST: &str = "Geist";
/// Platform UI font. GPUI maps this to SF Pro on macOS, Segoe UI on
/// Windows, and the desktop default elsewhere.
pub const FONT_SYSTEM: &str = ".SystemUIFont";
/// Chat serif option. Georgia is installed on stock macOS; New York is
/// not, and gpui fallbacks cannot rescue a missing primary family.
pub const FONT_SERIF: &str = "Georgia";

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(ASSETS
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, bytes)| Cow::Borrowed(*bytes)))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ASSETS
            .iter()
            .filter(|(name, _)| name.starts_with(path))
            .map(|(name, _)| SharedString::from(*name))
            .collect())
    }
}
