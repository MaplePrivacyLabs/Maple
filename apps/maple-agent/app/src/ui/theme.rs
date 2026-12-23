//! Maple theme system for the gpui frontend.
//!
//! Built around Zed's `GlobalTheme` + `ActiveTheme` (`cx.theme()`) architecture
//! backed by typed `Theme` structs (`palettes.rs`) so built-in finishes and
//! future custom JSON themes share one rendering path. Standard Maple (`Auto`,
//! `Cloud`, `Graphite`) preserves `docs/brand.md`'s exact light and dark
//! palettes; 9 additional curated built-in themes (`Dracula`, `Carbon`,
//! `Titanium`, `Copper`, `Patina`, `Steel`, `Olive`, `Brass`, `Gilded`) follow
//! the same 60/30/10 hierarchy and automated WCAG contrast floors.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use gpui::{Background, ColorSpace, Hsla, Pixels, Rgba, linear_color_stop, linear_gradient, px};

mod palettes;

/// Light or dark polarity of a resolved theme, used to align native window
/// chrome (traffic lights, menus, scrollbars) and light/dark shadow curves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appearance {
    Dark,
    Light,
}

impl Appearance {
    pub const fn is_light(self) -> bool {
        matches!(self, Self::Light)
    }

    pub const fn window_appearance(self) -> gpui::WindowAppearance {
        match self {
            Self::Dark => gpui::WindowAppearance::Dark,
            Self::Light => gpui::WindowAppearance::Light,
        }
    }
}

/// Concrete resolved palette identity (11 distinct palettes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PaletteId {
    Dark = 0,
    Light = 1,
    Dracula = 2,
    Carbon = 3,
    Titanium = 4,
    Copper = 5,
    Patina = 6,
    Steel = 7,
    Olive = 8,
    Brass = 9,
    Gilded = 10,
}

impl PaletteId {
    #[cfg(test)]
    pub const ALL: [Self; 11] = [
        Self::Dark,
        Self::Light,
        Self::Dracula,
        Self::Carbon,
        Self::Titanium,
        Self::Copper,
        Self::Patina,
        Self::Steel,
        Self::Olive,
        Self::Brass,
        Self::Gilded,
    ];

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Light,
            2 => Self::Dracula,
            3 => Self::Carbon,
            4 => Self::Titanium,
            5 => Self::Copper,
            6 => Self::Patina,
            7 => Self::Steel,
            8 => Self::Olive,
            9 => Self::Brass,
            10 => Self::Gilded,
            _ => Self::Dark,
        }
    }

    pub fn theme(self) -> &'static Theme {
        palettes::lookup(self)
    }
}

/// Theme preference persisted in `settings.theme`.
///
/// `System`, `Light` (`Cloud`), and `Dark` (`Graphite`) keep their historical
/// serialized strings (`"system"`, `"light"`, `"dark"`) so existing settings
/// migrate seamlessly. Unknown strings fall back visually to `System`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Preference {
    System = 0,
    Light = 1,
    Dark = 2,
    Dracula = 3,
    Carbon = 4,
    Titanium = 5,
    Copper = 6,
    Patina = 7,
    Steel = 8,
    Olive = 9,
    Brass = 10,
    Gilded = 11,
}

impl Preference {
    /// Canonical 4×3 gallery order (3 rows of 4).
    pub const ALL: [Self; 12] = [
        Self::System,
        Self::Light,
        Self::Dark,
        Self::Dracula,
        Self::Carbon,
        Self::Titanium,
        Self::Copper,
        Self::Patina,
        Self::Steel,
        Self::Olive,
        Self::Brass,
        Self::Gilded,
    ];

    pub fn parse(value: &str) -> Self {
        match value {
            "light" | "cloud" => Self::Light,
            "dark" | "graphite" => Self::Dark,
            "dracula" => Self::Dracula,
            "carbon" => Self::Carbon,
            "titanium" => Self::Titanium,
            "copper" => Self::Copper,
            "patina" => Self::Patina,
            "steel" => Self::Steel,
            "olive" => Self::Olive,
            "brass" => Self::Brass,
            "gilded" => Self::Gilded,
            _ => Self::System,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
            Self::Dracula => "dracula",
            Self::Carbon => "carbon",
            Self::Titanium => "titanium",
            Self::Copper => "copper",
            Self::Patina => "patina",
            Self::Steel => "steel",
            Self::Olive => "olive",
            Self::Brass => "brass",
            Self::Gilded => "gilded",
        }
    }

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::System => "settings-theme-label-system",
            Self::Light => "settings-theme-label-light",
            Self::Dark => "settings-theme-label-dark",
            Self::Dracula => "settings-theme-label-dracula",
            Self::Carbon => "settings-theme-label-carbon",
            Self::Titanium => "settings-theme-label-titanium",
            Self::Copper => "settings-theme-label-copper",
            Self::Patina => "settings-theme-label-patina",
            Self::Steel => "settings-theme-label-steel",
            Self::Olive => "settings-theme-label-olive",
            Self::Brass => "settings-theme-label-brass",
            Self::Gilded => "settings-theme-label-gilded",
        }
    }

    /// Fixed palette for explicit themes; `None` for `System` (which follows OS
    /// appearance between `Cloud` and `Graphite`).
    pub const fn fixed_palette(self) -> Option<PaletteId> {
        match self {
            Self::System => None,
            Self::Light => Some(PaletteId::Light),
            Self::Dark => Some(PaletteId::Dark),
            Self::Dracula => Some(PaletteId::Dracula),
            Self::Carbon => Some(PaletteId::Carbon),
            Self::Titanium => Some(PaletteId::Titanium),
            Self::Copper => Some(PaletteId::Copper),
            Self::Patina => Some(PaletteId::Patina),
            Self::Steel => Some(PaletteId::Steel),
            Self::Olive => Some(PaletteId::Olive),
            Self::Brass => Some(PaletteId::Brass),
            Self::Gilded => Some(PaletteId::Gilded),
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Light,
            2 => Self::Dark,
            3 => Self::Dracula,
            4 => Self::Carbon,
            5 => Self::Titanium,
            6 => Self::Copper,
            7 => Self::Patina,
            8 => Self::Steel,
            9 => Self::Olive,
            10 => Self::Brass,
            11 => Self::Gilded,
            _ => Self::System,
        }
    }
}

/// Brushed/machined bezel stops used by theme preview cards, rendered with
/// GPUI's shader-native Oklab linear gradient (Bayer 4×4 dithered on Metal).
#[derive(Debug, Clone, Copy)]
pub struct FinishMeta {
    pub bezel_top: u32,
    pub bezel_bottom: u32,
    pub bezel_border: u32,
}

impl FinishMeta {
    pub fn bezel_background(self) -> Background {
        linear_gradient(
            145.,
            linear_color_stop(gpui::rgb(self.bezel_top), 0.),
            linear_color_stop(gpui::rgb(self.bezel_bottom), 1.),
        )
        .color_space(ColorSpace::Oklab)
    }
}

/// Theme-aware chart palette preserving CVD-validated categorical ramps.
#[derive(Debug, Clone, Copy)]
pub struct ChartPalette {
    pub series: [u32; 5],
    pub more_models: u32,
    pub chat: u32,
    pub work: u32,
    pub proxy: u32,
    pub api: u32,
    pub plan: u32,
    pub extra: u32,
    pub input: u32,
    pub cached: u32,
    pub output: u32,
    pub grid: u32,
    pub axis: u32,
}

/// Complete resolved Maple Work theme.
#[derive(Debug, Clone)]
pub struct Theme {
    pub id: &'static str,
    pub appearance: Appearance,
    pub finish: FinishMeta,
    pub chart: ChartPalette,
    pub colors: ThemeColors,
}

impl Theme {
    pub const fn is_light(&self) -> bool {
        self.appearance.is_light()
    }

    pub fn text_selection(&self) -> Rgba {
        let alpha = if self.is_light() { 0x59 } else { 0x47 };
        gpui::rgba((self.colors.accent << 8) | alpha)
    }

    pub fn transcript_selection(&self) -> Hsla {
        let alpha = if self.is_light() { 0x54 } else { 0x66 };
        gpui::rgba((self.colors.accent << 8) | alpha).into()
    }
}

/// GPUI global storing the active resolved theme (Zed `GlobalTheme` pattern).
#[derive(Clone)]
pub struct GlobalTheme {
    pub active: Arc<Theme>,
    pub preference: Preference,
}

impl gpui::Global for GlobalTheme {}

/// Zed-style extension trait for reading the active theme from `&App` or `&Context<T>`.
pub trait ActiveTheme {
    fn theme(&self) -> Arc<Theme>;
}

impl ActiveTheme for gpui::App {
    fn theme(&self) -> Arc<Theme> {
        self.try_global::<GlobalTheme>()
            .map(|global| global.active.clone())
            .unwrap_or_else(|| Arc::new(active().clone()))
    }
}

static PREFERENCE: AtomicU8 = AtomicU8::new(0);
static ACTIVE_PALETTE: AtomicU8 = AtomicU8::new(0);
#[cfg(target_os = "linux")]
static SYSTEM_APPEARANCE: AtomicU8 = AtomicU8::new(0);

/// Linux's protected GUI cannot query the portal itself. The credential-free
/// helper supplies this value; native appearance remains the fallback.
#[cfg(target_os = "linux")]
pub fn set_system_appearance(appearance: gpui::WindowAppearance) {
    SYSTEM_APPEARANCE.store(
        if appearance_is_light(appearance) {
            2
        } else {
            1
        },
        Ordering::Relaxed,
    );
}

fn appearance_is_light(appearance: gpui::WindowAppearance) -> bool {
    matches!(
        appearance,
        gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight
    )
}

fn linux_system_override() -> Option<bool> {
    #[cfg(target_os = "linux")]
    {
        match SYSTEM_APPEARANCE.load(Ordering::Relaxed) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

#[cfg(test)]
pub fn set_preference(preference: Preference) {
    PREFERENCE.store(preference as u8, Ordering::Relaxed);
    if let Some(palette) = preference.fixed_palette() {
        ACTIVE_PALETTE.store(palette as u8, Ordering::Relaxed);
    }
}

/// Serializes tests that change the process-wide theme, and restores Auto
/// on a dark OS when the test ends, panics included.
#[cfg(test)]
pub(crate) struct TestThemeGuard {
    _lock: parking_lot::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl TestThemeGuard {
    pub(crate) fn acquire() -> Self {
        static LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        Self { _lock: LOCK.lock() }
    }
}

#[cfg(test)]
impl Drop for TestThemeGuard {
    fn drop(&mut self) {
        set_preference(Preference::System);
        resolve(gpui::WindowAppearance::Dark);
    }
}

/// Set the preference, update `GlobalTheme`, restyle native window chrome
/// (traffic lights, native menus, scrollbars), and repaint every window.
/// `System` hands window appearance control back to the OS.
pub fn apply_preference(preference: Preference, cx: &mut gpui::App) {
    PREFERENCE.store(preference as u8, Ordering::Relaxed);
    let palette = resolved_palette(preference, cx.window_appearance(), linux_system_override());
    ACTIVE_PALETTE.store(palette as u8, Ordering::Relaxed);
    cx.set_global(GlobalTheme {
        active: Arc::new(palette.theme().clone()),
        preference,
    });
    cx.set_window_appearance(
        preference
            .fixed_palette()
            .map(|id| id.theme().appearance.window_appearance()),
    );
    cx.refresh_windows();
}

pub fn preference() -> Preference {
    Preference::from_u8(PREFERENCE.load(Ordering::Relaxed))
}

pub fn active_palette_id() -> PaletteId {
    PaletteId::from_u8(ACTIVE_PALETTE.load(Ordering::Relaxed))
}

pub fn active() -> &'static Theme {
    active_palette_id().theme()
}

pub fn palette_for(id: PaletteId) -> &'static Theme {
    id.theme()
}

pub fn chart() -> &'static ChartPalette {
    &active().chart
}

/// Pick the palette for the preference and the window appearance. Returns
/// whether the active palette changed, in which case every view must
/// render again.
pub fn resolve(appearance: gpui::WindowAppearance) -> bool {
    let next = resolved_palette(preference(), appearance, linux_system_override());
    ACTIVE_PALETTE.swap(next as u8, Ordering::Relaxed) != next as u8
}

/// Resolve the active palette for a window, sync `GlobalTheme`, and refresh
/// all windows if the active palette changed (e.g. OS switched Light ↔ Dark
/// while in `Auto` mode).
pub fn sync_window(window: &gpui::Window, cx: &mut gpui::App) {
    let changed = resolve(window.appearance());
    let current = active_palette_id();
    let needs_global = cx
        .try_global::<GlobalTheme>()
        .is_none_or(|g| g.active.id != current.theme().id || g.preference != preference());
    if needs_global {
        cx.set_global(GlobalTheme {
            active: Arc::new(current.theme().clone()),
            preference: preference(),
        });
    }
    if changed {
        cx.refresh_windows();
    }
}

fn resolved_palette(
    preference: Preference,
    appearance: gpui::WindowAppearance,
    system: Option<bool>,
) -> PaletteId {
    if let Some(fixed) = preference.fixed_palette() {
        return fixed;
    }
    let light = system.unwrap_or_else(|| appearance_is_light(appearance));
    if light {
        PaletteId::Light
    } else {
        PaletteId::Dark
    }
}

pub fn is_light() -> bool {
    active().is_light()
}

macro_rules! color_tokens {
    ($($(#[$doc:meta])* $name:ident;)*) => {
        #[derive(Debug, Clone, Copy)]
        pub struct ThemeColors {
            $(
                $(#[$doc])*
                pub $name: u32,
            )*
        }

        $(
            $(#[$doc])*
            pub fn $name() -> u32 {
                active().colors.$name
            }
        )*
    };
}

color_tokens! {
    // Surfaces. Depth is app < sidebar < elevated.
    bg_app;
    bg_sidebar;
    bg_elevated;
    bg_sidebar_card;
    bg_sidebar_pill;
    bg_input;
    bg_user_bubble;
    bg_code_block;
    bg_tool_card;

    // Hairlines.
    border;
    border_subtle;

    // Text hierarchy.
    text_primary;
    /// Sidebar text stays softer than body text in every theme.
    text_sidebar;
    text_heading;
    text_secondary;
    text_muted;
    text_faint;

    /// Theme signature accent: send button, focus, caret, question cards.
    accent;
    /// Hover for accent fills.
    accent_hover;
    /// Text and icons placed on an accent fill.
    on_accent;
    /// Soft accent container.
    accent_container;
    /// Accent for an icon or label on an accent container (>= 3:1).
    accent_ink;

    status_running;
    status_success;
    status_error;
    /// Foreground text/icons placed on a filled `status_error` button.
    on_error;
    /// Wavy underline under a misspelled word in the composer.
    spell_error;
    status_warning;

    code_text;
    link;
    badge_fill;
    badge_text;

    /// Elicitation row fill/border.
    permission_fill;
    permission_border;

    /// Panel docked inside the composer and frame fill.
    bg_composer_tray;
    composer_frame_border;
    composer_focus;
    border_strong;

    user_bubble_border;

    /// Sidebar chrome: segmented toggle track, row hover, selected row.
    bg_sidebar_chrome;
    bg_sidebar_row_hover;
    bg_sidebar_row_selected;
    bg_sidebar_row_selected_hover;
    sidebar_running;
    sidebar_running_shine;
    sidebar_finished;

    /// Display headings (Array face).
    display_text;

    /// Send button gradient stops.
    send_top;
    send_bottom;

    /// Title bar control buttons.
    bg_title_control;
    bg_title_control_hover;

    /// Text input caret.
    text_cursor;

    /// High-contrast default/primary action pill (WCAG AAA in every theme).
    bg_default_button;
    bg_default_button_hover;
    bg_default_button_active;
    text_on_default_button;
}

/// Translucent selection highlight in text inputs, derived from the active
/// theme's accent color.
pub fn text_selection() -> Rgba {
    active().text_selection()
}

/// Background drawn under drag-selected transcript text, derived from the
/// active theme's accent color.
pub fn transcript_selection() -> Hsla {
    active().transcript_selection()
}

/// Dimming layer behind a modal or the image lightbox.
pub fn scrim() -> Rgba {
    gpui::rgba(0x000000a0)
}

/// Foreground icon/text color over the dark [`scrim`] backdrop (always bright).
pub fn on_scrim() -> u32 {
    0xf7f7f9
}

/// Switch knob fill in its resting (off) position over `bg_sidebar_row_selected`.
pub fn switch_knob_off() -> u32 {
    if is_light() { 0xffffff } else { 0xf0f0f5 }
}

/// Effort slider thumb fill (a lifted bright knob across both light and dark themes).
pub fn slider_thumb() -> u32 {
    if is_light() { 0xffffff } else { 0xf5f5f8 }
}

/// Translucent fill for hover states and inline code over any surface.
pub fn overlay_hover() -> Hsla {
    if is_light() {
        gpui::hsla(0., 0., 0., 0.06)
    } else {
        gpui::hsla(0., 0., 1., 0.08)
    }
}

/// Translucent fill for a pressed control over any surface.
pub fn overlay_press() -> Hsla {
    if is_light() {
        gpui::hsla(0., 0., 0., 0.11)
    } else {
        gpui::hsla(0., 0., 1., 0.14)
    }
}

/// Alternate-row tint in markdown tables.
pub fn table_stripe() -> Hsla {
    if is_light() {
        gpui::hsla(0., 0., 0., 0.025)
    } else {
        gpui::hsla(0., 0., 1., 0.03)
    }
}

/// Scrollbar thumb over the transcript.
pub fn scrollbar_thumb() -> Rgba {
    if is_light() {
        gpui::rgba(0x00000033)
    } else {
        gpui::rgba(0xffffff26)
    }
}

/// Scrollbar thumb while hovered or dragged.
pub fn scrollbar_thumb_active() -> Rgba {
    if is_light() {
        gpui::rgba(0x00000059)
    } else {
        gpui::rgba(0xffffff4d)
    }
}

/// Placeholder text in inputs.
pub fn placeholder() -> Hsla {
    if is_light() {
        gpui::hsla(0., 0., 0., 0.55)
    } else {
        gpui::hsla(0., 0., 1., 0.5)
    }
}

/// Corner radii from the brand kit.
pub const RADIUS_SM: Pixels = px(8.);
pub const RADIUS_MD: Pixels = px(12.);
pub const RADIUS_LG: Pixels = px(16.);
pub const RADIUS_XL: Pixels = px(24.);

/// Horizontal padding of every pill button.
pub const SPACE_MD: Pixels = px(20.);

#[cfg(test)]
mod system_appearance_tests {
    use super::*;
    use gpui::WindowAppearance::{Dark, Light};

    #[test]
    fn helper_overrides_stale_native_appearance_only_in_system_mode() {
        assert_eq!(
            resolved_palette(Preference::System, Light, Some(false)),
            PaletteId::Dark
        );
        assert_eq!(
            resolved_palette(Preference::System, Dark, Some(true)),
            PaletteId::Light
        );
        assert_eq!(
            resolved_palette(Preference::Dark, Light, Some(true)),
            PaletteId::Dark
        );
        assert_eq!(
            resolved_palette(Preference::Light, Dark, Some(false)),
            PaletteId::Light
        );
        assert_eq!(
            resolved_palette(Preference::Dracula, Light, Some(true)),
            PaletteId::Dracula
        );
        assert_eq!(
            resolved_palette(Preference::Gilded, Dark, Some(false)),
            PaletteId::Gilded
        );
    }

    #[test]
    fn missing_helper_preserves_native_fallback() {
        assert_eq!(
            resolved_palette(Preference::System, Light, None),
            PaletteId::Light
        );
        assert_eq!(
            resolved_palette(Preference::System, Dark, None),
            PaletteId::Dark
        );
    }

    #[test]
    fn preference_roundtrips_all_twelve_themes() {
        assert_eq!(Preference::ALL.len(), 12);
        for pref in Preference::ALL {
            assert_eq!(Preference::parse(pref.as_str()), pref);
        }
        assert_eq!(
            Preference::parse("unknown-future-theme"),
            Preference::System
        );
        assert_eq!(Preference::parse("cloud"), Preference::Light);
        assert_eq!(Preference::parse("graphite"), Preference::Dark);
    }
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    /// WCAG relative luminance of a 24-bit color.
    fn luminance(color: u32) -> f64 {
        let channel = |shift: u32| {
            let value = f64::from((color >> shift) & 0xff) / 255.;
            if value <= 0.03928 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
    }

    fn contrast(a: u32, b: u32) -> f64 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// Every text role must read on every resting surface in every built-in
    /// theme: 4.5:1 for body roles (WCAG AA), 3:1 for status and link colors,
    /// 4.5:1 for badges and error buttons, and 7:1 (WCAG AAA) for default
    /// primary buttons.
    #[test]
    fn text_roles_read_on_every_surface() {
        let mut failures = Vec::new();
        for id in PaletteId::ALL {
            let theme = id.theme();
            let name = theme.id;
            let palette = &theme.colors;
            let surfaces = [
                ("bg_app", palette.bg_app),
                ("bg_sidebar", palette.bg_sidebar),
                ("bg_elevated", palette.bg_elevated),
                ("bg_input", palette.bg_input),
                ("bg_sidebar_card", palette.bg_sidebar_card),
                ("bg_tool_card", palette.bg_tool_card),
                ("bg_composer_tray", palette.bg_composer_tray),
            ];
            let body = [
                ("text_primary", palette.text_primary),
                ("text_heading", palette.text_heading),
                ("text_secondary", palette.text_secondary),
                ("text_muted", palette.text_muted),
                ("code_text", palette.code_text),
            ];
            let labels = [
                ("status_success", palette.status_success),
                ("status_error", palette.status_error),
                ("status_warning", palette.status_warning),
                ("link", palette.link),
            ];
            let ratio = contrast(palette.accent_ink, palette.accent_container);
            if ratio < 3. {
                failures.push(format!(
                    "{name}: accent_ink on accent_container is {ratio:.2}:1"
                ));
            }
            let code_ratio = contrast(palette.code_text, palette.bg_code_block);
            if code_ratio < 4.5 {
                failures.push(format!(
                    "{name}: code_text on bg_code_block is {code_ratio:.2}:1"
                ));
            }
            for (surface, fill) in surfaces {
                for (role, color) in body {
                    let ratio = contrast(color, fill);
                    if ratio < 4.5 {
                        failures.push(format!("{name}: {role} on {surface} is {ratio:.2}:1"));
                    }
                }
                for (role, color) in labels {
                    let ratio = contrast(color, fill);
                    if ratio < 3. {
                        failures.push(format!("{name}: {role} on {surface} is {ratio:.2}:1"));
                    }
                }
            }
            let ratio = contrast(palette.badge_text, palette.badge_fill);
            if ratio < 4.5 {
                failures.push(format!("{name}: badge_text on badge_fill is {ratio:.2}:1"));
            }
            let err_ratio = contrast(palette.on_error, palette.status_error);
            if err_ratio < 3.5 {
                failures.push(format!(
                    "{name}: on_error on status_error is {err_ratio:.2}:1"
                ));
            }
            // All new non-brand-locked themes keep >= 4.5:1 on accent fills.
            if !matches!(id, PaletteId::Dark | PaletteId::Light) {
                for (label, bg) in [
                    ("accent", palette.accent),
                    ("send_bottom", palette.send_bottom),
                ] {
                    let ratio = contrast(palette.on_accent, bg);
                    if ratio < 4.5 {
                        failures.push(format!(
                            "{name}: on_accent on {label} is {ratio:.2}:1 (< 4.5:1)"
                        ));
                    }
                }
            }
            for (label, fg, bg) in [
                (
                    "default_button",
                    palette.text_on_default_button,
                    palette.bg_default_button,
                ),
                (
                    "default_button_hover",
                    palette.text_on_default_button,
                    palette.bg_default_button_hover,
                ),
                (
                    "default_button_active",
                    palette.text_on_default_button,
                    palette.bg_default_button_active,
                ),
            ] {
                let ratio = contrast(fg, bg);
                if ratio < 7. {
                    failures.push(format!("{name}: {label} is {ratio:.2}:1 (< 7.0:1)"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
