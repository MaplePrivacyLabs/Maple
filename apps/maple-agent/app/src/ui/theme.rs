//! Maple theme system for the gpui frontend.
//!
//! Built around Zed's `GlobalTheme` + `ActiveTheme` (`cx.theme()`) architecture
//! backed by typed `Theme` structs (`palettes.rs`) so built-in finishes and
//! future custom JSON themes share one rendering path. Cloud and Graphite
//! preserve `docs/brand.md`'s exact light and dark
//! palettes; the Maple finishes (`Mecha`, `Carbon`, `Titanium`,
//! `Dracula`, `Patina`, `Steel`, `Olive`, `Enamel`, `Gilded`, `Christmas`, `Winter Village`) follow the same
//! 60/30/10 hierarchy and automated WCAG contrast floors. Mecha, Titanium,
//! Enamel and Gilded also have materials (`materials.rs`). A choice
//! made on screen goes through [`transition_to`], which eases every color,
//! and the material, from the one on screen.

use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;

use gpui::{Hsla, Pixels, Rgba, px};

use crate::ui::motion;

mod materials;
mod palettes;
pub(crate) mod scene;

pub use materials::{
    Face, Inlaid, Part, SendShape, WornInlay, WornKeys, bubble_inlay, bubble_text, chip_keys,
    chip_tint, chips_raised, coin, groove, inlay, lamp, pill_keys, plate, plate_pill, plated,
    relief, send_key, sheet, sheet_worn,
};
use materials::{Material, Worn};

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

/// Concrete resolved palette identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PaletteId {
    Dark = 0,
    Light = 1,
    Mecha = 2,
    Carbon = 3,
    Titanium = 4,
    Dracula = 5,
    Patina = 6,
    Steel = 7,
    Olive = 8,
    Enamel = 9,
    Gilded = 10,
    Christmas = 11,
    ChristmasLight = 12,
    WinterVillage = 13,
}

impl PaletteId {
    #[cfg(test)]
    pub const ALL: [Self; 14] = [
        Self::Dark,
        Self::Light,
        Self::Mecha,
        Self::Carbon,
        Self::Titanium,
        Self::Dracula,
        Self::Patina,
        Self::Steel,
        Self::Olive,
        Self::Enamel,
        Self::Gilded,
        Self::Christmas,
        Self::ChristmasLight,
        Self::WinterVillage,
    ];

    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Light,
            2 => Self::Mecha,
            3 => Self::Carbon,
            4 => Self::Titanium,
            5 => Self::Dracula,
            6 => Self::Patina,
            7 => Self::Steel,
            8 => Self::Olive,
            9 => Self::Enamel,
            10 => Self::Gilded,
            11 => Self::Christmas,
            12 => Self::ChristmasLight,
            13 => Self::WinterVillage,
            _ => Self::Dark,
        }
    }

    pub fn theme(self) -> &'static Theme {
        palettes::lookup(self)
    }
}

/// Stable identifiers for palettes and the legacy single-choice setting.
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
    Mecha = 3,
    Carbon = 4,
    Titanium = 5,
    Dracula = 6,
    Patina = 7,
    Steel = 8,
    Olive = 9,
    Enamel = 10,
    Gilded = 11,
    Christmas = 12,
    ChristmasLight = 13,
    WinterVillage = 14,
}

impl Preference {
    /// All legacy identifiers.
    #[cfg(test)]
    pub const ALL: [Self; 15] = [
        Self::System,
        Self::Light,
        Self::Dark,
        Self::Mecha,
        Self::Carbon,
        Self::Titanium,
        Self::Dracula,
        Self::Patina,
        Self::Steel,
        Self::Olive,
        Self::Enamel,
        Self::Gilded,
        Self::Christmas,
        Self::ChristmasLight,
        Self::WinterVillage,
    ];

    /// `copper` and `brass`, from an earlier lineup, wear the closest look
    /// that remains: Carbon and Gilded.
    pub fn parse(value: &str) -> Self {
        match value {
            "light" | "cloud" => Self::Light,
            "dark" | "graphite" => Self::Dark,
            "mecha" => Self::Mecha,
            "carbon" | "copper" => Self::Carbon,
            "titanium" => Self::Titanium,
            "dracula" => Self::Dracula,
            "patina" => Self::Patina,
            "steel" => Self::Steel,
            "olive" => Self::Olive,
            "enamel" => Self::Enamel,
            "gilded" | "brass" => Self::Gilded,
            "christmas" => Self::Christmas,
            "christmas-light" => Self::ChristmasLight,
            "winter-village" => Self::WinterVillage,
            _ => Self::System,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
            Self::Mecha => "mecha",
            Self::Carbon => "carbon",
            Self::Titanium => "titanium",
            Self::Dracula => "dracula",
            Self::Patina => "patina",
            Self::Steel => "steel",
            Self::Olive => "olive",
            Self::Enamel => "enamel",
            Self::Gilded => "gilded",
            Self::Christmas => "christmas",
            Self::ChristmasLight => "christmas-light",
            Self::WinterVillage => "winter-village",
        }
    }

    pub const fn i18n_key(self) -> &'static str {
        match self {
            Self::System => "settings-theme-label-system",
            Self::Light => "settings-theme-label-light",
            Self::Dark => "settings-theme-label-dark",
            Self::Mecha => "settings-theme-label-mecha",
            Self::Carbon => "settings-theme-label-carbon",
            Self::Titanium => "settings-theme-label-titanium",
            Self::Dracula => "settings-theme-label-dracula",
            Self::Patina => "settings-theme-label-patina",
            Self::Steel => "settings-theme-label-steel",
            Self::Olive => "settings-theme-label-olive",
            Self::Enamel => "settings-theme-label-enamel",
            Self::Gilded => "settings-theme-label-gilded",
            Self::Christmas => "settings-theme-label-christmas",
            Self::ChristmasLight => "settings-theme-label-christmas-light",
            Self::WinterVillage => "settings-theme-label-winter-village",
        }
    }

    /// System is a mode and therefore has no fixed palette.
    pub const fn fixed_palette(self) -> Option<PaletteId> {
        match self {
            Self::System => None,
            Self::Light => Some(PaletteId::Light),
            Self::Dark => Some(PaletteId::Dark),
            Self::Mecha => Some(PaletteId::Mecha),
            Self::Carbon => Some(PaletteId::Carbon),
            Self::Titanium => Some(PaletteId::Titanium),
            Self::Dracula => Some(PaletteId::Dracula),
            Self::Patina => Some(PaletteId::Patina),
            Self::Steel => Some(PaletteId::Steel),
            Self::Olive => Some(PaletteId::Olive),
            Self::Enamel => Some(PaletteId::Enamel),
            Self::Gilded => Some(PaletteId::Gilded),
            Self::Christmas => Some(PaletteId::Christmas),
            Self::ChristmasLight => Some(PaletteId::ChristmasLight),
            Self::WinterVillage => Some(PaletteId::WinterVillage),
        }
    }

    /// Whether this is a Maple finish rather than a
    /// standard option (System, Cloud, Graphite).
    #[cfg(test)]
    pub const fn is_finish(self) -> bool {
        !matches!(self, Self::System | Self::Light | Self::Dark)
    }

    #[cfg(test)]
    fn from_u8(value: u8) -> Self {
        match value {
            1 => Self::Light,
            2 => Self::Dark,
            3 => Self::Mecha,
            4 => Self::Carbon,
            5 => Self::Titanium,
            6 => Self::Dracula,
            7 => Self::Patina,
            8 => Self::Steel,
            9 => Self::Olive,
            10 => Self::Enamel,
            11 => Self::Gilded,
            12 => Self::Christmas,
            13 => Self::ChristmasLight,
            14 => Self::WinterVillage,
            _ => Self::System,
        }
    }
}

/// The override for native windows is independent of either palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    System,
    Light,
    Dark,
}

impl Mode {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    fn forced(self) -> Option<Appearance> {
        match self {
            Self::System => None,
            Self::Light => Some(Appearance::Light),
            Self::Dark => Some(Appearance::Dark),
        }
    }

    fn resolve(self, native: gpui::WindowAppearance, system: Option<bool>) -> Appearance {
        self.forced().unwrap_or_else(|| {
            if system.unwrap_or_else(|| appearance_is_light(native)) {
                Appearance::Light
            } else {
                Appearance::Dark
            }
        })
    }

    pub fn current(self, native: gpui::WindowAppearance) -> Appearance {
        self.resolve(native, linux_system_override())
    }
}

impl Appearance {
    pub const fn choices(self) -> &'static [Preference] {
        use Preference::*;
        match self {
            Self::Light => &[Light, Mecha, Titanium, ChristmasLight],
            Self::Dark => &[
                Dark,
                Carbon,
                Dracula,
                Patina,
                Steel,
                Olive,
                Enamel,
                Gilded,
                Christmas,
                WinterVillage,
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Selection {
    pub mode: Mode,
    light: Preference,
    dark: Preference,
}

impl Selection {
    const DEFAULT: Self = Self {
        mode: Mode::System,
        light: Preference::Light,
        dark: Preference::Dark,
    };

    pub fn read(settings: &crate::settings::AppSettings) -> Self {
        // Legacy named themes were fixed. Keep their appearance until the
        // user explicitly changes it, and migrate on the next theme edit.
        let mut selection = Self::from(Preference::parse(&settings.theme));
        for (appearance, value) in [
            (Appearance::Light, &settings.light_theme),
            (Appearance::Dark, &settings.dark_theme),
        ] {
            if let Some(value) = value {
                selection.choose(appearance, Preference::parse(value));
            }
        }
        selection
    }

    pub fn write(self, settings: &mut crate::settings::AppSettings) {
        settings.theme = self.mode.as_str().into();
        settings.light_theme = Some(self.light.as_str().into());
        settings.dark_theme = Some(self.dark.as_str().into());
    }

    pub fn selected(self, appearance: Appearance) -> Preference {
        match appearance {
            Appearance::Light => self.light,
            Appearance::Dark => self.dark,
        }
    }

    pub fn choose(&mut self, appearance: Appearance, choice: Preference) -> bool {
        if !appearance.choices().contains(&choice) {
            return false;
        }
        match appearance {
            Appearance::Light => self.light = choice,
            Appearance::Dark => self.dark = choice,
        }
        true
    }

    fn palette(self, native: gpui::WindowAppearance, system: Option<bool>) -> PaletteId {
        self.selected(self.mode.resolve(native, system))
            .fixed_palette()
            .expect("each appearance has a concrete theme")
    }
}

impl From<Preference> for Selection {
    fn from(choice: Preference) -> Self {
        let mut selection = Self::DEFAULT;
        if let Some(id) = choice.fixed_palette() {
            let appearance = id.theme().appearance;
            selection.mode = if appearance.is_light() {
                Mode::Light
            } else {
                Mode::Dark
            };
            selection.choose(appearance, choice);
        }
        selection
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
    /// What the look is made of beyond its colors (`materials.rs`); `None`
    /// for the looks that draw flat.
    material: Option<&'static Material>,
    /// A built-in illustration can paint only in regions offered by its host.
    pub(crate) scene: Option<&'static scene::Scene>,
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

// Like FADE, selection is read and updated on the GPUI thread. The
// resolved palette remains available to non-window color readers.
thread_local! {
    static SELECTION: Cell<Selection> = const { Cell::new(Selection::DEFAULT) };
}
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
    SELECTION.set(preference.into());
    if let Some(palette) = preference.fixed_palette() {
        ACTIVE_PALETTE.store(palette as u8, Ordering::Relaxed);
    }
}

/// Serializes tests that change the process-wide theme, and restores System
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
        FADE.set(None);
        set_preference(Preference::System);
        resolve(gpui::WindowAppearance::Dark);
    }
}

/// Set the preference, update `GlobalTheme`, restyle native window chrome
/// (traffic lights, native menus, scrollbars), and repaint every window.
/// `System` hands window appearance control back to the OS.
pub fn apply_preference(selection: impl Into<Selection>, cx: &mut gpui::App) {
    apply_preference_inner(selection.into(), true, cx);
}

fn apply_preference_inner(selection: Selection, publish_now: bool, cx: &mut gpui::App) {
    SELECTION.set(selection);
    FADE.set(None);
    // Clear the override before querying the OS when returning to System.
    cx.set_window_appearance(selection.mode.forced().map(Appearance::window_appearance));
    resolve(cx.window_appearance());
    if publish_now {
        publish(cx);
    }
    cx.refresh_windows();
}

/// [`apply_preference`] for a choice made on screen: every color eases from
/// what the windows show now to the new palette over [`motion::RECOLOR`], so
/// a finish arrives in one motion instead of snapping in. A second choice
/// mid-way starts from the colors on screen, never from an endpoint.
/// Reduced motion switches at once. A choice that keeps the palette changes
/// nothing on screen: a fade toward it carries on. Saving
/// the choice is the caller's.
pub fn transition_to(preference: impl Into<Selection>, cx: &mut gpui::App) {
    let on_screen = shown_colors();
    let material_on_screen = material().map(|worn| (worn.material, worn.amount));
    let before = active_palette_id();
    let running = FADE.take();
    apply_preference_inner(preference.into(), false, cx);
    if !cx.reduce_motion() {
        if active_palette_id() == before {
            FADE.set(running);
        } else {
            FADE.set(Some(Fade {
                from: on_screen,
                from_material: material_on_screen,
                started: motion::now(),
                frame: None,
            }));
        }
    }
    publish(cx);
}

/// A palette change in progress: the colors on screen when it began, the
/// material on screen and how far in it was, and when. Colors are read
/// where views render, on the main thread, so the fade lives there too.
struct Fade {
    from: ThemeColors,
    from_material: Option<(&'static Material, f32)>,
    started: Instant,
    /// Every role and the material as this frame draws them, mixed once
    /// when a window syncs rather than by each read; `None` until the
    /// first frame.
    frame: Option<(ThemeColors, Option<Worn>)>,
}

thread_local! {
    static FADE: RefCell<Option<Fade>> = const { RefCell::new(None) };
}

impl Fade {
    /// How far the fade is at `now`, eased, or `None` once it has ended.
    fn amount(&self, now: Instant) -> Option<f32> {
        let token = motion::RECOLOR;
        let elapsed = now.saturating_duration_since(self.started);
        (elapsed < token.duration)
            .then(|| (token.easing)(elapsed.as_secs_f32() / token.duration.as_secs_f32()))
    }
}

/// A role's color on screen: the active palette's, or while a fade runs,
/// the color on its way there from the colors the fade left.
fn shown(role: impl Fn(&ThemeColors) -> u32) -> u32 {
    let to = role(&active().colors);
    FADE.with_borrow(|fade| match fade {
        None => to,
        Some(Fade {
            frame: Some((frame, _)),
            ..
        }) => role(frame),
        Some(fade) => fade
            .amount(motion::now())
            .map_or(to, |amount| blend(role(&fade.from), to, amount)),
    })
}

/// Every role as it is on screen now.
fn shown_colors() -> ThemeColors {
    let to = active().colors;
    FADE.with_borrow(|fade| match fade {
        None => to,
        Some(Fade {
            frame: Some((frame, _)),
            ..
        }) => *frame,
        Some(fade) => fade
            .amount(motion::now())
            .map_or(to, |amount| fade.from.toward(&to, amount)),
    })
}

/// The material on screen, if the look worn has one. During a theme
/// change the material leaving fades out over the first half and the one
/// arriving fades in over the second, so two never show at once.
fn material() -> Option<Worn> {
    let to = active().material;
    let settled = || {
        to.map(|material| Worn {
            material,
            amount: 1.,
        })
    };
    FADE.with_borrow(|fade| match fade {
        None => settled(),
        Some(Fade {
            frame: Some((_, worn)),
            ..
        }) => *worn,
        Some(fade) => fade.amount(motion::now()).map_or_else(settled, |amount| {
            Worn::crossfade(fade.from_material, to, amount)
        }),
    })
}

/// Whether windows need another frame for a fade: while it runs, and once
/// more after it ends so the last frame lands on the new palette exactly.
/// A running fade mixes this frame's colors here, once.
fn fading() -> bool {
    FADE.with_borrow_mut(|fade| {
        let Some(running) = fade else {
            return false;
        };
        match running.amount(motion::now()) {
            Some(amount) => {
                let to = active();
                running.frame = Some((
                    running.from.toward(&to.colors, amount),
                    Worn::crossfade(running.from_material, to.material, amount),
                ));
            }
            None => *fade = None,
        }
        true
    })
}

/// Point `GlobalTheme` at the theme on screen: the active one, with its
/// colors part way there while a fade runs.
fn publish(cx: &mut gpui::App) {
    let mut active = active().clone();
    active.colors = shown_colors();
    cx.set_global(GlobalTheme {
        active: Arc::new(active),
        preference: preference(),
    });
}

pub fn current_selection() -> Selection {
    SELECTION.get()
}

pub fn preference() -> Preference {
    let selection = SELECTION.get();
    selection
        .mode
        .forced()
        .map_or(Preference::System, |appearance| {
            selection.selected(appearance)
        })
}

pub fn active_palette_id() -> PaletteId {
    PaletteId::from_u8(ACTIVE_PALETTE.load(Ordering::Relaxed))
}

pub fn active() -> &'static Theme {
    active_palette_id().theme()
}

pub fn chart() -> &'static ChartPalette {
    &active().chart
}

/// Pick the palette for the preference and the window appearance. Returns
/// whether the active palette changed, in which case every view must
/// render again.
pub fn resolve(appearance: gpui::WindowAppearance) -> bool {
    let next = SELECTION.get().palette(appearance, linux_system_override());
    ACTIVE_PALETTE.swap(next as u8, Ordering::Relaxed) != next as u8
}

/// Resolve the active palette for a window, sync `GlobalTheme`, and refresh
/// all windows if the active palette changed (e.g. OS switched Light ↔ Dark
/// while in `System` mode).
pub fn sync_window(window: &gpui::Window, cx: &mut gpui::App) {
    // Reduced motion turned on mid-fade lands the fade on this frame.
    let landed = cx.reduce_motion() && FADE.take().is_some();
    let changed = resolve(window.appearance()) || landed;
    let fading = fading();
    let current = active_palette_id();
    let needs_global = fading
        || landed
        || cx
            .try_global::<GlobalTheme>()
            .is_none_or(|g| g.active.id != current.theme().id || g.preference != preference());
    if needs_global {
        publish(cx);
    }
    if changed {
        cx.refresh_windows();
    }
    if fading {
        // Every window, cached views included, draws each frame of a fade.
        window.on_next_frame(|_, cx| cx.refresh_windows());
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

        impl ThemeColors {
            /// Every role `amount` of the way from these colors to `to`.
            fn toward(&self, to: &Self, amount: f32) -> Self {
                Self {
                    $($name: blend(self.$name, to.$name, amount),)*
                }
            }
        }

        $(
            $(#[$doc])*
            pub fn $name() -> u32 {
                shown(|colors| colors.$name)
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
    /// The accent button's fill behind its `on_accent` label: the accent,
    /// a deeper or paler step where the accent itself suits marks better
    /// than a label (Titanium, Enamel, Gilded).
    accent_fill;
    accent_fill_hover;
    /// Soft accent container.
    accent_container;
    /// Accent for an icon or label on an accent container (>= 3:1), text
    /// on resting surfaces, focus rings and Vim markers.
    accent_ink;
    /// `accent_ink` for text and marks that also sit on chrome fills (the
    /// pill, a row's hover or selected fill): badges, slash commands, the
    /// Full access chip, the top effort, a menu's check, a task's pin.
    accent_ink_strong;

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
    /// A failed task's mark: `status_error`, lighter where that falls short
    /// on a selected row.
    sidebar_failed;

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

    /// Track and knob on the raised settings surface. The track can differ
    /// from a row highlight when a scene needs stronger separation.
    switch_track_off;
    switch_knob_off;

    /// Effort slider thumb fill, a lifted bright knob.
    slider_thumb;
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

/// The black or white a filled control's hover (or, `pressed`, its press)
/// lays over `fill`, and how much: away from its `label`'s lightness, so
/// the label only gains contrast. Fading the control would fade its label.
fn shading(fill: u32, label: u32, pressed: bool) -> (u32, f32) {
    let toward = if luminance(label) > luminance(fill) {
        0x000000
    } else {
        0xffffff
    };
    (toward, if pressed { 0.14 } else { 0.08 })
}

/// A filled control's hover or press as a tint, for a layer between a
/// fill of more than one color (the send gradient) and its glyph.
pub fn shade(fill: u32, label: u32, pressed: bool) -> Rgba {
    let (toward, alpha) = shading(fill, label, pressed);
    Rgba {
        a: alpha,
        ..gpui::rgb(toward)
    }
}

/// `fill` hovered or pressed: its [`shade`] laid over it, opaque.
pub fn shaded(fill: u32, label: u32, pressed: bool) -> u32 {
    let (toward, alpha) = shading(fill, label, pressed);
    over(toward, fill, alpha)
}

/// The color `amount` of the way from `from` to `to`, mixed in Oklab so a
/// fade between two hues passes through colors of even lightness rather
/// than a muddy midpoint.
fn blend(from: u32, to: u32, amount: f32) -> u32 {
    if from == to || amount >= 1. {
        return to;
    }
    if amount <= 0. {
        return from;
    }
    let (a, b) = (oklab(from), oklab(to));
    let mix = |i: usize| a[i] + (b[i] - a[i]) * amount;
    srgb([mix(0), mix(1), mix(2)])
}

/// sRGB channel bytes to linear light, looked up rather than computed:
/// every role is decoded on each frame of a fade.
fn linear(byte: u32) -> f32 {
    static TABLE: std::sync::OnceLock<[f32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|i| {
            let c = i as f32 / 255.;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        })
    })[(byte & 0xff) as usize]
}

fn oklab(color: u32) -> [f32; 3] {
    let (r, g, b) = (linear(color >> 16), linear(color >> 8), linear(color));
    let l = (0.412_221_46 * r + 0.536_332_5 * g + 0.051_445_995 * b).cbrt();
    let m = (0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b).cbrt();
    let s = (0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b).cbrt();
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn srgb([lightness, a, b]: [f32; 3]) -> u32 {
    let l = (lightness + 0.396_337_78 * a + 0.215_803_76 * b).powi(3);
    let m = (lightness - 0.105_561_346 * a - 0.063_854_17 * b).powi(3);
    let s = (lightness - 0.089_484_18 * a - 1.291_485_5 * b).powi(3);
    let encode = |c: f32| {
        let c = c.clamp(0., 1.);
        let v = if c <= 0.003_130_8 {
            c * 12.92
        } else {
            1.055 * c.powf(1. / 2.4) - 0.055
        };
        (v * 255.).round() as u32
    };
    let r = encode(4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s);
    let g = encode(-1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s);
    let b = encode(-0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s);
    (r << 16) | (g << 8) | b
}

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

/// WCAG contrast ratio between two 24-bit colors.
fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `color` laid at `alpha` over `under`, per channel.
fn over(color: u32, under: u32, alpha: f32) -> u32 {
    let channel = |shift: u32| {
        let top = f64::from((color >> shift) & 0xff);
        let bottom = f64::from((under >> shift) & 0xff);
        ((top * f64::from(alpha) + bottom * (1. - f64::from(alpha))).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Opacity of a sign-in form while its request runs.
pub const BUSY_FORM_OPACITY: f32 = 0.7;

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
    fn every_mode_preserves_both_choices_through_saved_settings() {
        for mode in Mode::ALL {
            for &light in Appearance::Light.choices() {
                for &dark in Appearance::Dark.choices() {
                    let mut selection = Selection {
                        mode,
                        ..Selection::DEFAULT
                    };
                    assert!(selection.choose(Appearance::Light, light));
                    assert!(selection.choose(Appearance::Dark, dark));
                    assert!(!selection.choose(Appearance::Light, dark));
                    assert!(!selection.choose(Appearance::Dark, light));

                    let mut settings = crate::settings::AppSettings::default();
                    selection.write(&mut settings);
                    let saved = serde_json::to_vec(&settings).unwrap();
                    let restored = Selection::read(&serde_json::from_slice(&saved).unwrap());
                    assert_eq!(restored, selection);
                    let light = light.fixed_palette().unwrap();
                    let dark = dark.fixed_palette().unwrap();
                    assert_eq!(
                        restored.palette(Light, None),
                        if mode == Mode::Dark { dark } else { light }
                    );
                    assert_eq!(
                        restored.palette(Dark, None),
                        if mode == Mode::Light { light } else { dark }
                    );
                }
            }
        }
    }

    #[test]
    fn the_two_christmas_looks_keep_separate_identities() {
        let settings = serde_json::from_str(r#"{"theme":"christmas"}"#).unwrap();
        let legacy = Selection::read(&settings);
        assert_eq!(legacy.mode, Mode::Dark);
        assert_eq!(legacy.palette(Dark, None), PaletteId::Christmas);
        assert!(PaletteId::Christmas.theme().scene.is_none());
        assert!(PaletteId::ChristmasLight.theme().scene.is_none());
        assert!(PaletteId::WinterVillage.theme().scene.is_some());
    }

    #[test]
    fn helper_overrides_stale_native_appearance_only_in_system_mode() {
        assert_eq!(
            Selection::DEFAULT.palette(Light, Some(false)),
            PaletteId::Dark
        );
        assert_eq!(
            Selection::DEFAULT.palette(Dark, Some(true)),
            PaletteId::Light
        );
        assert_eq!(
            Selection::from(Preference::Dark).palette(Light, Some(true)),
            PaletteId::Dark
        );
        assert_eq!(
            Selection::from(Preference::Light).palette(Dark, Some(false)),
            PaletteId::Light
        );
        assert_eq!(
            Selection::from(Preference::Dracula).palette(Light, Some(true)),
            PaletteId::Dracula
        );
        assert_eq!(
            Selection::from(Preference::Gilded).palette(Dark, Some(false)),
            PaletteId::Gilded
        );
    }

    #[test]
    fn missing_helper_preserves_native_fallback() {
        assert_eq!(Selection::DEFAULT.palette(Light, None), PaletteId::Light);
        assert_eq!(Selection::DEFAULT.palette(Dark, None), PaletteId::Dark);
    }

    #[test]
    fn preference_roundtrips_every_saved_theme() {
        assert_eq!(Preference::ALL.len(), 15);
        for (index, pref) in Preference::ALL.into_iter().enumerate() {
            assert_eq!(Preference::parse(pref.as_str()), pref);
            assert_eq!(pref as usize, index, "{pref:?} has a stable ID");
            assert_eq!(Preference::from_u8(pref as u8), pref);
            assert_eq!(
                pref.i18n_key(),
                format!("settings-theme-label-{}", pref.as_str())
            );
        }
        for id in PaletteId::ALL {
            assert_eq!(PaletteId::from_u8(id as u8), id);
        }
        assert_eq!(
            Preference::parse("unknown-future-theme"),
            Preference::System
        );
        assert_eq!(Preference::parse("cloud"), Preference::Light);
        assert_eq!(Preference::parse("graphite"), Preference::Dark);
        // Copper and Brass, from an earlier lineup, wear the closest look.
        assert_eq!(Preference::parse("copper"), Preference::Carbon);
        assert_eq!(Preference::parse("brass"), Preference::Gilded);
        for damaged in ["", "Titanium", "finish-from-a-newer-app"] {
            assert_eq!(Preference::parse(damaged), Preference::System, "{damaged}");
        }
    }

    #[test]
    fn every_palette_is_available_in_exactly_its_own_appearance() {
        let mut choices = Vec::new();
        for appearance in [Appearance::Light, Appearance::Dark] {
            for &choice in appearance.choices() {
                let palette = choice.fixed_palette().unwrap();
                assert_eq!(palette.theme().appearance, appearance);
                assert!(!choices.contains(&palette));
                choices.push(palette);
            }
        }
        assert_eq!(choices.len(), PaletteId::ALL.len());
    }

    #[test]
    fn christmas_follows_system_without_replacing_the_other_choice() {
        let mut selection = Selection::DEFAULT;
        selection.choose(Appearance::Light, Preference::ChristmasLight);
        assert_eq!(selection.palette(Dark, None), PaletteId::Dark);
        selection.choose(Appearance::Dark, Preference::Christmas);
        let mut settings = crate::settings::AppSettings::default();
        selection.write(&mut settings);
        let saved = Selection::read(&settings);
        assert_eq!(saved.mode, Mode::System);
        assert_eq!(saved.palette(Light, None), PaletteId::ChristmasLight);
        assert_eq!(saved.palette(Dark, None), PaletteId::Christmas);
    }

    #[test]
    fn system_restores_both_saved_choices_and_honors_the_linux_override() {
        let mut selection = Selection::DEFAULT;
        assert!(selection.choose(Appearance::Light, Preference::Mecha));
        assert!(selection.choose(Appearance::Dark, Preference::Gilded));
        assert!(!selection.choose(Appearance::Light, Preference::Steel));
        assert!(!selection.choose(Appearance::Dark, Preference::System));
        let mut settings = crate::settings::AppSettings::default();
        selection.write(&mut settings);
        let saved = serde_json::to_string(&settings).unwrap();
        let mut restored = Selection::read(&serde_json::from_str(&saved).unwrap());
        assert_eq!(restored, selection);
        assert_eq!(restored.palette(Light, None), PaletteId::Mecha);
        assert_eq!(restored.palette(Dark, None), PaletteId::Gilded);
        assert_eq!(restored.palette(Dark, Some(true)), PaletteId::Mecha);
        assert_eq!(restored.palette(Light, Some(false)), PaletteId::Gilded);
        restored.mode = Mode::Light;
        assert_eq!(restored.palette(Dark, Some(false)), PaletteId::Mecha);
        restored.mode = Mode::Dark;
        assert_eq!(restored.palette(Light, Some(true)), PaletteId::Gilded);
    }

    #[gpui::test]
    fn system_switches_live_until_a_mode_is_forced(cx: &mut gpui::TestAppContext) {
        let _guard = TestThemeGuard::acquire();
        let mut selection = Selection::DEFAULT;
        selection.choose(Appearance::Light, Preference::Titanium);
        selection.choose(Appearance::Dark, Preference::Christmas);
        cx.update(|cx| apply_preference(selection, cx));
        resolve(Light);
        assert_eq!(active_palette_id(), PaletteId::Titanium);
        assert!(resolve(Dark));
        assert_eq!(active_palette_id(), PaletteId::Christmas);
        assert_eq!(preference(), Preference::System);
        selection.mode = Mode::Dark;
        cx.update(|cx| apply_preference(selection, cx));
        assert!(!resolve(Light));
        assert_eq!(active_palette_id(), PaletteId::Christmas);
        selection.mode = Mode::System;
        cx.update(|cx| apply_preference(selection, cx));
        resolve(Light);
        assert_eq!(active_palette_id(), PaletteId::Titanium);
    }

    #[test]
    fn migrate_legacy_choices_and_reject_mismatched_slots_independently() {
        let mut settings = crate::settings::AppSettings::default();
        for choice in Preference::ALL {
            settings.theme = choice.as_str().into();
            let selected = Selection::read(&settings);
            let mut migrated = crate::settings::AppSettings::default();
            selected.write(&mut migrated);
            assert_eq!(Selection::read(&migrated), selected);
            if let Some(id) = choice.fixed_palette() {
                assert_eq!(selected.palette(Light, None), id);
                assert_eq!(selected.palette(Dark, None), id);
            }
        }
        let bad = serde_json::json!({"theme":"system","light_theme":"steel","dark_theme":"olive"});
        let selected = Selection::read(&serde_json::from_value(bad).unwrap());
        assert_eq!(selected.palette(Light, None), PaletteId::Light);
        assert_eq!(selected.palette(Dark, None), PaletteId::Olive);
    }

    #[test]
    fn legacy_fixed_themes_ignore_the_os_appearance() {
        for preference in Preference::ALL {
            assert_eq!(
                preference.is_finish(),
                !matches!(
                    preference,
                    Preference::System | Preference::Light | Preference::Dark
                )
            );
            let Some(fixed) = preference.fixed_palette() else {
                continue;
            };
            for appearance in [Light, Dark] {
                for system in [None, Some(true), Some(false)] {
                    assert_eq!(
                        Selection::from(preference).palette(appearance, system),
                        fixed
                    );
                }
            }
        }
        assert_eq!(
            Preference::ALL
                .into_iter()
                .filter(|p| p.is_finish())
                .count(),
            12
        );
        for preference in Preference::ALL.into_iter().filter(|p| p.is_finish()) {
            let light = matches!(
                preference,
                Preference::Titanium | Preference::Mecha | Preference::ChristmasLight
            );
            let theme = preference.fixed_palette().expect("a finish").theme();
            assert_eq!(theme.is_light(), light, "{preference:?}");
            assert_eq!(theme.id, preference.as_str());
        }
    }
}

#[cfg(test)]
mod fade_tests {
    use super::*;
    use gpui::{Context, IntoElement, Render, Styled as _, TestAppContext, Window, div};
    use std::{cell::Cell, rc::Rc};

    fn colors(id: PaletteId) -> ThemeColors {
        id.theme().colors
    }

    /// A choice made in Settings activates the new palette at once but
    /// draws the colors on screen first, easing to it over `RECOLOR`. A
    /// second choice mid-way starts from what is on screen, and the fade
    /// asks for one last frame after it ends.
    #[gpui::test]
    fn a_choice_eases_every_color_from_the_screen(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let (carbon, enamel, steel) = (
            colors(PaletteId::Carbon),
            colors(PaletteId::Enamel),
            colors(PaletteId::Steel),
        );
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Carbon, cx);
            transition_to(Preference::Enamel, cx);
        });
        assert_eq!(preference(), Preference::Enamel);
        assert_eq!(active_palette_id(), PaletteId::Enamel);
        assert_eq!(bg_app(), carbon.bg_app);
        assert_eq!(accent(), carbon.accent);
        cx.update(|cx| assert_eq!(cx.theme().colors.bg_app, carbon.bg_app));

        let half = start + motion::RECOLOR.duration / 2;
        motion::set_test_now(Some(half));
        let (canvas, mark) = (bg_app(), accent());
        assert!(canvas != carbon.bg_app && canvas != enamel.bg_app);
        assert!(mark != carbon.accent && mark != enamel.accent);

        cx.update(|cx| transition_to(Preference::Steel, cx));
        assert_eq!((bg_app(), accent()), (canvas, mark), "no jump");

        motion::set_test_now(Some(half + motion::RECOLOR.duration));
        assert_eq!(bg_app(), steel.bg_app);
        assert_eq!(accent(), steel.accent);
        assert!(fading(), "one last frame at the end colors");
        assert!(!fading());
        motion::set_test_now(None);
    }

    #[gpui::test]
    fn only_the_settled_scene_paints_after_a_material_or_interrupted_fade(cx: &mut TestAppContext) {
        let _guard = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Gilded, cx);
            transition_to(Preference::WinterVillage, cx);
            assert!(material().is_some());
            assert!(
                scene::selected(cx).is_some(),
                "layout follows the choice immediately"
            );
            assert!(scene::active(cx).is_none());

            motion::set_test_now(Some(start + motion::RECOLOR.duration / 8));
            transition_to(Preference::WinterVillage, cx);
            assert!(scene::active(cx).is_none());
            transition_to(Preference::Carbon, cx);
            motion::set_test_now(Some(start + motion::RECOLOR.duration * 2));
            assert!(fading());
            publish(cx);
            assert!(
                scene::active(cx).is_none(),
                "the abandoned entrance must not run"
            );

            transition_to(Preference::WinterVillage, cx);
            motion::set_test_now(Some(start + motion::RECOLOR.duration * 3));
            assert!(fading());
            publish(cx);
            assert!(scene::active(cx).is_some());
            assert!(material().is_none());

            cx.set_reduce_motion(true);
            transition_to(Preference::Gilded, cx);
            assert!(scene::active(cx).is_none());
            transition_to(Preference::WinterVillage, cx);
            assert!(scene::active(cx).is_some());
            assert!(material().is_none());
        });
        motion::set_test_now(None);
    }

    #[gpui::test]
    fn reduced_motion_and_the_same_palette_switch_at_once(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let patina = colors(PaletteId::Patina);
        motion::set_test_now(Some(Instant::now()));
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            apply_preference(Preference::Carbon, cx);
            transition_to(Preference::Patina, cx);
        });
        assert_eq!(bg_app(), patina.bg_app);
        assert!(!fading());
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            transition_to(Preference::Patina, cx);
        });
        assert!(!fading(), "the palette on screen again changes nothing");
        assert_eq!(accent(), patina.accent);
        motion::set_test_now(None);
    }

    /// Back re-applies the theme just chosen while it is still fading in:
    /// the fade carries on from the screen rather than snapping to its end.
    #[gpui::test]
    fn the_same_choice_mid_fade_lets_the_fade_finish(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let gilded = colors(PaletteId::Gilded);
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Mecha, cx);
            transition_to(Preference::Gilded, cx);
        });
        motion::set_test_now(Some(start + motion::RECOLOR.duration * 3 / 8));
        let mid_way = bg_app();
        assert_ne!(mid_way, gilded.bg_app);

        cx.update(|cx| transition_to(Preference::Gilded, cx));
        assert_eq!(bg_app(), mid_way, "no jump to the end");
        motion::set_test_now(Some(start + motion::RECOLOR.duration / 2));
        assert_ne!(bg_app(), mid_way, "the fade still runs");
        motion::set_test_now(Some(start + motion::RECOLOR.duration));
        assert_eq!(bg_app(), gilded.bg_app);
        motion::set_test_now(None);
    }

    /// Mixing lands exactly on both ends, and Oklab round-trips every
    /// palette color within a step of 8-bit rounding.
    #[test]
    fn colors_mix_from_end_to_end() {
        let near = |a: u32, b: u32| {
            [16, 8, 0]
                .into_iter()
                .all(|shift| ((a >> shift) & 0xff).abs_diff((b >> shift) & 0xff) <= 1)
        };
        for id in PaletteId::ALL {
            let p = colors(id);
            for color in [p.bg_app, p.accent, p.text_primary, p.on_accent, p.link] {
                assert_eq!(blend(color, 0x4f86f7, 0.), color);
                assert_eq!(blend(0x4f86f7, color, 1.), color);
                assert_eq!(blend(color, color, 0.5), color);
                assert!(near(srgb(oklab(color)), color), "{id:?} {color:06x}");
            }
        }
        // Orange to blue passes through a color, not a grey.
        let middle = blend(0xf67d57, 0x4f86f7, 0.5);
        let (r, g, b) = (middle >> 16, (middle >> 8) & 0xff, middle & 0xff);
        assert!(r.max(g).max(b) - r.min(g).min(b) > 30, "{middle:06x}");
    }

    /// A top-level view that records the canvas color it last painted,
    /// calling `sync_window` first in render as the app's top-level views do.
    struct Probe {
        painted: Rc<Cell<u32>>,
    }

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            sync_window(window, cx);
            self.painted.set(bg_app());
            div().size_full().bg(gpui::rgb(bg_app()))
        }
    }

    /// Reduced motion turned on while a choice is fading in lands it on the
    /// next frame instead of letting it run out.
    #[gpui::test]
    fn reduced_motion_turned_on_mid_fade_lands_it_on_the_next_frame(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let enamel = colors(PaletteId::Enamel);
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Carbon, cx);
            transition_to(Preference::Enamel, cx);
        });
        motion::set_test_now(Some(start + motion::RECOLOR.duration / 4));
        assert_ne!(bg_app(), enamel.bg_app, "mid-fade");

        cx.update(|cx| cx.set_reduce_motion(true));
        let painted = Rc::new(Cell::new(0));
        let probe = painted.clone();
        cx.add_window(move |_, _| Probe { painted: probe });
        cx.run_until_parked();
        assert_eq!(painted.get(), enamel.bg_app);
        assert!(!fading());
        cx.update(|cx| assert_eq!(cx.theme().colors.bg_app, enamel.bg_app));
        motion::set_test_now(None);
    }
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    pub(super) fn assert_chat_surfaces(theme: &Theme, message: [u32; 2], header: [u32; 2]) {
        let p = theme.colors;
        for fill in message {
            let selected =
                u32::from(gpui::rgb(fill).blend(theme.transcript_selection().to_rgb())) >> 8;
            assert!(contrast(p.text_primary, fill) >= 4.5);
            assert!(contrast(p.text_primary, selected) >= 4.5);
        }
        for fill in header {
            for ink in [p.text_muted, p.text_secondary, p.status_success] {
                assert!(contrast(ink, fill) >= 4.5);
            }
        }
    }

    #[test]
    fn scene_palettes_keep_caption_and_selected_text_legible() {
        for id in PaletteId::ALL {
            let theme = id.theme();
            if theme.scene.is_none() {
                continue;
            }
            let p = theme.colors;
            let selected =
                |background, overlay| u32::from(gpui::rgb(background).blend(overlay)) >> 8;
            let transcript = theme.transcript_selection().to_rgb();
            for (role, ink, fill) in [
                ("scene caption", p.accent, p.bg_app),
                (
                    "sidebar details",
                    p.text_muted,
                    p.bg_sidebar_row_selected_hover,
                ),
                (
                    "composer",
                    p.text_primary,
                    selected(p.bg_input, theme.text_selection()),
                ),
                ("assistant", p.text_primary, selected(p.bg_app, transcript)),
                (
                    "user",
                    p.text_primary,
                    selected(p.bg_user_bubble, transcript),
                ),
                ("code", p.code_text, selected(p.bg_code_block, transcript)),
            ] {
                let ratio = contrast(ink, fill);
                assert!(ratio >= 4.5, "{} {role} contrast is {ratio:.2}:1", theme.id);
            }
        }
    }

    /// The motion switch sits on the raised settings card. Both the track
    /// and the thumb must remain distinct in either resting state.
    #[test]
    fn scene_motion_switch_is_distinguishable_in_both_states() {
        for theme in PaletteId::ALL.map(PaletteId::theme) {
            let p = theme.colors;
            if theme.scene.is_none() {
                // Preserve the pre-scene switch styling in the original palettes.
                assert_eq!(p.switch_track_off, p.bg_sidebar_row_selected);
                continue;
            }
            for (role, a, b) in [
                ("off track", p.switch_track_off, p.bg_elevated),
                ("off thumb", p.switch_knob_off, p.switch_track_off),
                ("on track", p.accent, p.bg_elevated),
                ("on thumb", p.on_accent, p.accent),
                ("track states", p.switch_track_off, p.accent),
            ] {
                let ratio = contrast(a, b);
                assert!(ratio >= 3., "{} {role} contrast is {ratio:.2}:1", theme.id);
            }
        }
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
            // All new non-brand-locked themes keep >= 4.5:1 on accent fills
            // under a label in all three button states, and
            // 3:1 for the marks on the bare accent (a checkbox's check, an
            // on switch's knob).
            if !matches!(id, PaletteId::Dark | PaletteId::Light) {
                for (label, bg, floor) in [
                    ("accent_fill", palette.accent_fill, 4.5),
                    ("accent_fill_hover", palette.accent_fill_hover, 4.5),
                    (
                        "accent_fill_pressed",
                        shaded(palette.accent_fill, palette.on_accent, true),
                        4.5,
                    ),
                    ("send_bottom", palette.send_bottom, 4.5),
                    ("accent", palette.accent, 3.),
                ] {
                    let ratio = contrast(palette.on_accent, bg);
                    if ratio < floor {
                        failures.push(format!(
                            "{name}: on_accent on {label} is {ratio:.2}:1 (< {floor}:1)"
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

    /// Foreground and fill pairs as the app draws them, beyond the resting
    /// surfaces above: 4.5:1 for text, 3:1 for status labels and for marks,
    /// knobs and focus rings (WCAG non-text contrast).
    ///
    /// Cloud and Graphite predate these checks. Their known shortfalls in
    /// controls they already had are listed in `STOCK_EXEMPT` rather than
    /// changed; every other theme meets every floor.
    #[test]
    fn rendered_pairs_meet_their_floors() {
        const TEXT: f64 = 4.5;
        const LABEL: f64 = 3.;
        const MARK: f64 = 3.;
        const STOCK_EXEMPT: &[(PaletteId, &str)] = &[
            (PaletteId::Dark, "completed plan check"),
            (PaletteId::Dark, "recording stop square"),
            (PaletteId::Dark, "send arrow (top)"),
            (PaletteId::Light, "send arrow (top)"),
            (PaletteId::Light, "switch knob (off)"),
            // maple-900, the darkest brand coral, on the selected fill
            (
                PaletteId::Light,
                "strong accent text on bg_sidebar_row_selected",
            ),
            (PaletteId::Light, "running label on bg_app"),
            (PaletteId::Light, "running label on bg_elevated"),
            (PaletteId::Light, "running label on bg_tool_card"),
            (PaletteId::Light, "composer focus border on bg_input"),
            (
                PaletteId::Light,
                "composer focus border on bg_composer_tray",
            ),
            (PaletteId::Light, "running dot on bg_sidebar_row_selected"),
            (PaletteId::Light, "finished dot on bg_sidebar_row_selected"),
            (PaletteId::Light, "failed mark on bg_sidebar_row_selected"),
            (
                PaletteId::Light,
                "running dot on bg_sidebar_row_selected_hover",
            ),
            (
                PaletteId::Light,
                "finished dot on bg_sidebar_row_selected_hover",
            ),
            (
                PaletteId::Light,
                "failed mark on bg_sidebar_row_selected_hover",
            ),
            (
                PaletteId::Light,
                "needs-you mark on bg_sidebar_row_selected_hover",
            ),
            (PaletteId::Light, "menu note on bg_sidebar_row_hover"),
            (PaletteId::Light, "model chip effort on bg_sidebar_pill"),
        ];
        let mut failures = Vec::new();
        let mut exempt_used = Vec::new();
        for id in PaletteId::ALL {
            let theme = id.theme();
            let p = &theme.colors;
            // A sign-in form's busy submit is drawn inside the faded form:
            // the card over the canvas, the pill over the card and the
            // label over the pill, each at BUSY_FORM_OPACITY.
            let card = over(p.bg_elevated, p.bg_app, BUSY_FORM_OPACITY);
            let pill = over(p.bg_sidebar_pill, card, BUSY_FORM_OPACITY);
            let mut pairs: Vec<(String, u32, u32, f64)> = vec![
                (
                    "busy sign-in label".into(),
                    over(p.text_primary, pill, BUSY_FORM_OPACITY),
                    pill,
                    TEXT,
                ),
                // transcript::user_bubble, and the Appearance preview's name
                // over your message
                (
                    "your message's text".into(),
                    p.text_primary,
                    p.bg_user_bubble,
                    TEXT,
                ),
                (
                    "your name on your message".into(),
                    p.text_secondary,
                    p.bg_user_bubble,
                    TEXT,
                ),
                // transcript plan step, composer dictation and Send
                (
                    "completed plan check".into(),
                    p.on_accent,
                    p.status_success,
                    MARK,
                ),
                (
                    "recording stop square".into(),
                    p.on_accent,
                    p.status_error,
                    MARK,
                ),
                ("send arrow (top)".into(), p.on_accent, p.send_top, MARK),
                (
                    "send arrow (bottom)".into(),
                    p.on_accent,
                    p.send_bottom,
                    MARK,
                ),
                // widgets::switch_track
                (
                    "switch knob (off)".into(),
                    p.switch_knob_off,
                    p.switch_track_off,
                    MARK,
                ),
                // A selected task's title while hovered or holding its menu
                (
                    "selected title (hover)".into(),
                    p.text_sidebar,
                    p.bg_sidebar_row_selected_hover,
                    TEXT,
                ),
                // A menu row's note on the hovered row, and the model chip's
                // effort word on the pill it takes hovered or open
                (
                    "menu note on bg_sidebar_row_hover".into(),
                    p.text_muted,
                    p.bg_sidebar_row_hover,
                    TEXT,
                ),
                (
                    "model chip effort on bg_sidebar_pill".into(),
                    p.text_muted,
                    p.bg_sidebar_pill,
                    TEXT,
                ),
            ];
            // Accent text on resting surfaces: a sandbox's busy line, a
            // step that waits
            for (surface, fill) in [("bg_app", p.bg_app), ("bg_elevated", p.bg_elevated)] {
                pairs.push((
                    format!("accent ink text on {surface}"),
                    p.accent_ink,
                    fill,
                    TEXT,
                ));
            }
            // Accent text and marks that also sit on chrome: badges (the
            // pill), slash commands (selected and hovered rows), the Full
            // access chip (the tray, the pill, the selected fill pressed)
            // and its menu rows, the top effort, a menu's check
            for (surface, fill) in [
                ("bg_input", p.bg_input),
                ("bg_composer_tray", p.bg_composer_tray),
                ("bg_elevated", p.bg_elevated),
                ("bg_sidebar_row_hover", p.bg_sidebar_row_hover),
                ("bg_sidebar_pill", p.bg_sidebar_pill),
                ("bg_sidebar_row_selected", p.bg_sidebar_row_selected),
            ] {
                pairs.push((
                    format!("strong accent text on {surface}"),
                    p.accent_ink_strong,
                    fill,
                    TEXT,
                ));
            }
            // Secondary text on a selected or hovered row, and on every
            // frame of either fill easing to the selected hover fill: a
            // selected task's project line (a bulk selection's included),
            // a selected slash command's description, a pressed menu row's
            // note and a pressed chip's effort
            for step in 0..=4 {
                for (surface, rest) in [
                    ("bg_sidebar_row_selected", p.bg_sidebar_row_selected),
                    ("bg_sidebar_row_hover", p.bg_sidebar_row_hover),
                ] {
                    pairs.push((
                        format!("secondary text on {surface}, {step}/4 to selected hover"),
                        p.text_secondary,
                        over(p.bg_sidebar_row_selected_hover, rest, step as f32 / 4.),
                        TEXT,
                    ));
                }
            }
            for (surface, fill) in [
                ("bg_app", p.bg_app),
                ("bg_elevated", p.bg_elevated),
                ("bg_tool_card", p.bg_tool_card),
            ] {
                // a running tool's status label
                pairs.push((
                    format!("running label on {surface}"),
                    p.status_running,
                    fill,
                    LABEL,
                ));
            }
            for (surface, fill) in [
                ("bg_app", p.bg_app),
                ("bg_elevated", p.bg_elevated),
                ("bg_tool_card", p.bg_tool_card),
                ("bg_user_bubble", p.bg_user_bubble),
                ("bg_input", p.bg_input),
                ("bg_composer_tray", p.bg_composer_tray),
                ("bg_sidebar", p.bg_sidebar),
            ] {
                // widgets::focus_ring and Application Vim's marker
                pairs.push((format!("focus ring on {surface}"), p.accent_ink, fill, MARK));
            }
            for (surface, fill) in [
                ("bg_input", p.bg_input),
                ("bg_composer_tray", p.bg_composer_tray),
            ] {
                // the composer's focus border
                pairs.push((
                    format!("composer focus border on {surface}"),
                    p.composer_focus,
                    fill,
                    MARK,
                ));
            }
            // sidebar::activity_indicator on a row, a selected one (a bulk
            // selection's included) and a hovered selected one
            for (surface, fill) in [
                ("bg_sidebar", p.bg_sidebar),
                ("bg_sidebar_row_selected", p.bg_sidebar_row_selected),
                (
                    "bg_sidebar_row_selected_hover",
                    p.bg_sidebar_row_selected_hover,
                ),
            ] {
                for (mark, color) in [
                    ("running dot", p.sidebar_running),
                    ("finished dot", p.sidebar_finished),
                    ("failed mark", p.sidebar_failed),
                    ("needs-you mark", p.status_warning),
                ] {
                    pairs.push((format!("{mark} on {surface}"), color, fill, MARK));
                }
            }
            // A pinned task's pin on its row at rest and hovered, and under
            // its own hover and press tints (overlay_hover, overlay_press)
            // over the hovered row; on a selected row too, unless the row
            // is metal (materials' inlays_keep_their_labels_over_their_floors)
            let (tint, hover_alpha, press_alpha) = if theme.is_light() {
                (0x000000, 0.06, 0.11)
            } else {
                (0xffffff, 0.08, 0.14)
            };
            let metal_selection = theme
                .material
                .is_some_and(|material| material.selection.is_some());
            for (surface, rest, hovered) in [
                ("bg_sidebar", p.bg_sidebar, p.bg_sidebar_row_hover),
                (
                    "bg_sidebar_row_selected",
                    p.bg_sidebar_row_selected,
                    p.bg_sidebar_row_selected_hover,
                ),
            ]
            .into_iter()
            .take(if metal_selection { 1 } else { 2 })
            {
                for (state, fill) in [
                    ("", rest),
                    (" (row hover)", hovered),
                    (" (hover)", over(tint, hovered, hover_alpha)),
                    (" (pressed)", over(tint, hovered, press_alpha)),
                ] {
                    pairs.push((
                        format!("pin on {surface}{state}"),
                        p.accent_ink_strong,
                        fill,
                        MARK,
                    ));
                }
            }
            // Hovered and pressed, a filled control shades its fill away
            // from its label (`shading`) rather than fading the label: the
            // destructive button, and the composer's round button as Send
            // (both ends of its gradient, shaded by its top), Stop,
            // Recording, Queue and the mic. Each reads at its floor, or no
            // worse than at rest. Raised keys with a face of their own
            // (Enamel's) draw Queue and the mic on it.
            let keys = theme.material.and_then(|material| material.chips);
            let face = keys.and_then(|keys| keys.face);
            let neutral = face.map_or(p.bg_sidebar_pill, |face| face.rest);
            let mic = face.map_or(p.text_secondary, |face| face.label);
            // A raised chip with no face of its own (Gilded's) takes the
            // selected fill when hovered or open, under the effort word.
            if keys.is_some_and(|keys| keys.face.is_none()) {
                pairs.push((
                    "model chip effort on bg_sidebar_row_selected".into(),
                    p.text_muted,
                    p.bg_sidebar_row_selected,
                    TEXT,
                ));
            }
            for (label, fg, fill, (side_fill, side_label), floor) in [
                (
                    "destructive button label",
                    p.on_error,
                    p.status_error,
                    (p.status_error, p.on_error),
                    TEXT,
                ),
                (
                    "send arrow (top)",
                    p.on_accent,
                    p.send_top,
                    (p.send_top, p.on_accent),
                    MARK,
                ),
                (
                    "send arrow (bottom)",
                    p.on_accent,
                    p.send_bottom,
                    (p.send_top, p.on_accent),
                    MARK,
                ),
                (
                    "stop square",
                    p.text_on_default_button,
                    p.bg_default_button,
                    (p.bg_default_button, p.text_on_default_button),
                    MARK,
                ),
                (
                    "recording stop square",
                    p.on_accent,
                    p.status_error,
                    (p.status_error, p.on_accent),
                    MARK,
                ),
                (
                    "queue label",
                    p.text_primary,
                    neutral,
                    (neutral, p.text_primary),
                    TEXT,
                ),
                ("mic", mic, neutral, (neutral, p.text_primary), MARK),
            ] {
                for (state, pressed) in [("hover", false), ("pressed", true)] {
                    let (toward, alpha) = shading(side_fill, side_label, pressed);
                    pairs.push((
                        format!("{label} ({state})"),
                        fg,
                        over(toward, fill, alpha),
                        floor.min(contrast(fg, fill)),
                    ));
                }
            }
            for (label, fg, bg, floor) in pairs {
                let ratio = contrast(fg, bg);
                if ratio >= floor {
                    continue;
                }
                if STOCK_EXEMPT.contains(&(id, label.as_str())) {
                    exempt_used.push((id, label));
                } else {
                    failures.push(format!("{id:?}: {label} is {ratio:.2}:1 (< {floor}:1)"));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
        // An exemption that no longer fails should be removed from the list.
        for (id, label) in STOCK_EXEMPT {
            assert!(
                exempt_used
                    .iter()
                    .any(|(used, used_label)| used == id && used_label == label),
                "{id:?}: {label} now passes; drop its exemption"
            );
        }
    }
}
