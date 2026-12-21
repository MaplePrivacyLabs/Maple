//! Maple theme tokens for the gpui frontend.
//!
//! Values come from the Maple brand kit (`docs/brand.md`): the light
//! palette is the kit's own; the dark palette is derived from it, using
//! the Pebble scale for chrome so the dark app keeps the same lavender-grey
//! cast as the light one. Each token is a function that reads the active
//! palette, so a theme switch needs only a window refresh. A switch made in
//! Settings goes through [`transition_to`], which eases every color from the
//! one on screen instead. Values are `u32` hex literals for `gpui::rgb`.
//!
//! Scale steps referenced in comments: `maple-500` is the coral primary,
//! `pebble-*` the secondary grey-lavender, `bark-*` the tertiary brown,
//! `neutral-*` the greys.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Instant;

use gpui::{Pixels, px};

use crate::ui::motion;

/// A finish: one palette with a fixed lightness, worn in place of the
/// standard Maple look. Most are materials; Dracula is the editor theme from
/// draculatheme.com. Most are on every plan; Steel and Olive come with Max,
/// and Enamel and Gilded are earned with use.
/// [`Finish::access`] says which, and the account, never this module,
/// decides who holds one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Finish {
    Mecha,
    Dracula,
    Carbon,
    Titanium,
    Steel,
    Olive,
    Patina,
    Enamel,
    Gilded,
}

/// How a finish is held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FinishAccess {
    /// On every plan, Free included.
    Everyone,
    /// Included with Max and higher plans.
    Max,
    /// Unlocked once the account has used `usd` dollars' worth of credits,
    /// counted in credits at billing's rate. Never sold.
    CreditsUsed { usd: u32 },
}

impl Finish {
    /// Every finish, in the order the Theme grid offers them after the
    /// standard looks: Mecha, with the looks everyone has; Carbon, Titanium,
    /// Dracula and Patina, also on every plan; Steel and Olive, with Max,
    /// beside Enamel and Gilded, earned with use.
    pub const ALL: [Self; 9] = [
        Self::Mecha,
        Self::Carbon,
        Self::Titanium,
        Self::Dracula,
        Self::Patina,
        Self::Steel,
        Self::Olive,
        Self::Enamel,
        Self::Gilded,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Carbon => "carbon",
            Self::Titanium => "titanium",
            Self::Steel => "steel",
            Self::Dracula => "dracula",
            Self::Olive => "olive",
            Self::Patina => "patina",
            Self::Enamel => "enamel",
            Self::Gilded => "gilded",
            Self::Mecha => "mecha",
        }
    }

    pub fn is_light(self) -> bool {
        matches!(self, Self::Titanium | Self::Mecha)
    }

    pub fn access(self) -> FinishAccess {
        match self {
            Self::Mecha | Self::Carbon | Self::Titanium | Self::Dracula | Self::Patina => {
                FinishAccess::Everyone
            }
            Self::Steel | Self::Olive => FinishAccess::Max,
            // 10,000,000 and 21,000,000 credits at today's rate.
            Self::Enamel => FinishAccess::CreditsUsed { usd: 10_000 },
            Self::Gilded => FinishAccess::CreditsUsed { usd: 21_000 },
        }
    }

    /// The finish's place in [`Finish::ALL`], read on every color token, so
    /// a match rather than a search. `finish_indices_follow_all` keeps the
    /// two in step.
    fn index(self) -> u8 {
        match self {
            Self::Mecha => 0,
            Self::Carbon => 1,
            Self::Titanium => 2,
            Self::Dracula => 3,
            Self::Patina => 4,
            Self::Steel => 5,
            Self::Olive => 6,
            Self::Enamel => 7,
            Self::Gilded => 8,
        }
    }
}

/// Theme choice from settings. The saved value is the stable ID from
/// [`Preference::as_str`]: `system`, `light` and `dark` for the standard
/// Maple look (shown as Auto, Cloud and Graphite), and a finish's ID. The
/// standard IDs predate finishes, so earlier settings keep their meaning
/// without a migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preference {
    /// Standard Maple, following the OS appearance.
    System,
    /// Cloud, the standard light look, always.
    Light,
    /// Graphite, the standard dark look, always.
    Dark,
    /// A finish, in place of the standard look, in an accent of its own.
    Finish(Finish),
}

impl Preference {
    /// The standard looks, in the order Settings offers them.
    pub const STANDARD: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    /// An unknown ID (a newer app's finish, or a damaged value) falls back
    /// to Standard Maple. The caller keeps the saved string, so a later
    /// app that knows the ID still finds it.
    pub fn parse(value: &str) -> Self {
        match value {
            "system" => Self::System,
            "light" => Self::Light,
            "dark" => Self::Dark,
            _ => Finish::ALL
                .into_iter()
                .find(|finish| finish.as_str() == value)
                .map_or(Self::System, Self::Finish),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
            Self::Finish(finish) => finish.as_str(),
        }
    }

    /// The finish this choice wears, if any.
    pub fn finish(self) -> Option<Finish> {
        match self {
            Self::Finish(finish) => Some(finish),
            _ => None,
        }
    }

    /// The fixed palette, or `None` when the choice follows the OS.
    fn fixed_palette(self) -> Option<PaletteId> {
        match self {
            Self::System => None,
            Self::Light => Some(PaletteId::Light),
            Self::Dark => Some(PaletteId::Dark),
            Self::Finish(finish) => Some(PaletteId::Finish(finish)),
        }
    }

    /// Stable index for the process-global preference.
    fn to_u8(self) -> u8 {
        match self {
            Self::System => 0,
            Self::Light => 1,
            Self::Dark => 2,
            Self::Finish(finish) => 3 + finish.index(),
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::System,
            1 => Self::Light,
            2 => Self::Dark,
            _ => Finish::ALL
                .get(usize::from(value - 3))
                .map_or(Self::System, |finish| Self::Finish(*finish)),
        }
    }
}

/// The colors a Settings preview draws for a choice: a miniature window's
/// canvas, sidebar and selected row, its text lines, a message bubble, a
/// tool card, and the composer and its send button. Standard
/// Maple, which follows the OS, has none of its own; ask for Cloud or
/// Graphite instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swatch {
    pub app: u32,
    pub sidebar: u32,
    pub sidebar_selected: u32,
    pub faint: u32,
    pub bubble: u32,
    pub bubble_border: u32,
    pub tool: u32,
    pub border: u32,
    pub input: u32,
    pub send_top: u32,
    pub send_bottom: u32,
    pub light: bool,
}

impl Preference {
    pub fn swatch(self) -> Option<Swatch> {
        self.fixed_palette().map(|id| {
            let palette = id.palette();
            Swatch {
                app: palette.bg_app,
                sidebar: palette.bg_sidebar,
                sidebar_selected: palette.bg_sidebar_row_selected,
                faint: palette.text_faint,
                bubble: palette.bg_user_bubble,
                bubble_border: palette.user_bubble_border,
                tool: palette.bg_tool_card,
                border: palette.border,
                input: palette.bg_input,
                send_top: palette.send_top,
                send_bottom: palette.send_bottom,
                light: id.is_light(),
            }
        })
    }
}

/// A complete palette. Two dark palettes are different palettes, so the
/// resolver tracks identity rather than a light/dark flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteId {
    Dark,
    Light,
    Finish(Finish),
}

impl PaletteId {
    #[cfg(test)]
    const ALL: [Self; 11] = [
        Self::Dark,
        Self::Light,
        Self::Finish(Finish::Dracula),
        Self::Finish(Finish::Carbon),
        Self::Finish(Finish::Titanium),
        Self::Finish(Finish::Steel),
        Self::Finish(Finish::Olive),
        Self::Finish(Finish::Patina),
        Self::Finish(Finish::Enamel),
        Self::Finish(Finish::Gilded),
        Self::Finish(Finish::Mecha),
    ];

    fn to_u8(self) -> u8 {
        match self {
            Self::Dark => 0,
            Self::Light => 1,
            Self::Finish(finish) => 2 + finish.index(),
        }
    }

    fn from_u8(value: u8) -> Self {
        match value {
            0 => Self::Dark,
            1 => Self::Light,
            _ => Finish::ALL
                .get(usize::from(value - 2))
                .map_or(Self::Dark, |finish| Self::Finish(*finish)),
        }
    }

    fn is_light(self) -> bool {
        match self {
            Self::Light => true,
            Self::Dark => false,
            Self::Finish(finish) => finish.is_light(),
        }
    }

    fn palette(self) -> &'static Palette {
        match self {
            Self::Dark => &DARK,
            Self::Light => &LIGHT,
            Self::Finish(Finish::Dracula) => &DRACULA,
            Self::Finish(Finish::Carbon) => &CARBON,
            Self::Finish(Finish::Titanium) => &TITANIUM,
            Self::Finish(Finish::Steel) => &STEEL,
            Self::Finish(Finish::Olive) => &OLIVE,
            Self::Finish(Finish::Patina) => &PATINA,
            Self::Finish(Finish::Enamel) => &ENAMEL,
            Self::Finish(Finish::Gilded) => &GILDED,
            Self::Finish(Finish::Mecha) => &MECHA,
        }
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

pub fn set_preference(preference: Preference) {
    PREFERENCE.store(preference.to_u8(), Ordering::Relaxed);
}

/// Set the preference and tell the platform, so a fixed look also
/// restyles the window chrome (traffic lights, native menus, scrollbars)
/// to match its lightness. `System` hands control back to the OS. Every
/// open window renders again, including a switch between two dark finishes.
pub fn apply_preference(preference: Preference, cx: &mut gpui::App) {
    set_preference(preference);
    // A look applied at once ends any fade, and any preview, in progress.
    FADE.set(None);
    PREVIEWING.store(false, Ordering::Relaxed);
    cx.set_window_appearance(preference.fixed_palette().map(|palette| {
        if palette.is_light() {
            gpui::WindowAppearance::Light
        } else {
            gpui::WindowAppearance::Dark
        }
    }));
    // Resolve here rather than waiting for the main window's render, which
    // may not exist (only a dialog open, or the main window in the tray).
    resolve(cx.window_appearance());
    cx.refresh_windows();
}

/// [`apply_preference`] for a choice made on screen: every color eases from
/// what the windows show now to the new palette over [`motion::RECOLOR`], so
/// a finish arrives in one motion instead of snapping in. A second choice
/// mid-way starts from the colors on screen, never from an endpoint.
/// Reduced motion switches at once. A choice that keeps the palette changes
/// nothing on screen: a fade toward it carries on, as when Back re-applies
/// the theme just chosen.
pub fn transition_to(preference: Preference, cx: &mut gpui::App) {
    let on_screen = shown_palette();
    let material_on_screen = material().map(|worn| (worn.material, worn.amount));
    let before = active_palette();
    let running = FADE.take();
    apply_preference(preference, cx);
    if cx.reduce_motion() {
        return;
    }
    if active_palette() == before {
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

/// [`transition_to`] for a look worn without saving it, as Settings
/// previews a finish. The app puts the saved look back on any frame
/// Settings is not on screen, however it was left.
pub fn preview(preference: Preference, cx: &mut gpui::App) {
    transition_to(preference, cx);
    PREVIEWING.store(true, Ordering::Relaxed);
}

/// Whether the look on screen is a preview: worn, not saved.
pub fn previewing() -> bool {
    PREVIEWING.load(Ordering::Relaxed)
}

static PREVIEWING: AtomicBool = AtomicBool::new(false);

/// A palette change in progress: the colors on screen when it began, the
/// material on screen and how far in it was, and when. The palettes are
/// read where views render, on the main thread, so the fade lives there
/// too.
struct Fade {
    from: Palette,
    from_material: Option<(&'static Material, f32)>,
    started: Instant,
    /// Every role and the material as this frame draws them, mixed once when
    /// a window syncs rather than by each read; `None` until the first frame.
    frame: Option<(Palette, Option<Worn>)>,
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

    /// The material on screen `amount` of the way to `to`, as [`material`]
    /// describes.
    fn worn(&self, to: Option<&'static Material>, amount: f32) -> Option<Worn> {
        // A change back to the material on screen picks it up where it is.
        if let (Some((from, start)), Some(to)) = (self.from_material, to)
            && std::ptr::eq(from, to)
        {
            return Some(Worn {
                material: to,
                amount: start + (1. - start) * amount,
            });
        }
        if amount < 0.5 {
            self.from_material.map(|(material, start)| Worn {
                material,
                amount: start * (1. - amount * 2.),
            })
        } else {
            to.map(|material| Worn {
                material,
                amount: amount * 2. - 1.,
            })
        }
    }
}

/// A role's color on screen: the active palette's, or while a fade runs,
/// the color on its way there from the palette the fade left.
fn shown(role: impl Fn(&Palette) -> u32) -> u32 {
    let to = role(palette());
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
fn shown_palette() -> Palette {
    let to = *palette();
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

/// Whether windows need another frame for a fade: while it runs, and once
/// more after it ends so the last frame lands on the new palette exactly.
/// A running fade mixes this frame's colors and material here, once.
fn fading() -> bool {
    FADE.with_borrow_mut(|fade| {
        let Some(running) = fade else {
            return false;
        };
        match running.amount(motion::now()) {
            Some(amount) => {
                running.frame = Some((
                    running.from.toward(palette(), amount),
                    running.worn(active_palette().material(), amount),
                ));
            }
            None => *fade = None,
        }
        true
    })
}

/// Resolve against the app's appearance and repaint every window if the
/// palette changed. For changes that arrive outside any render: the Linux
/// portal helper reporting a new OS appearance. Other platforms deliver
/// appearance changes to each window's `observe_window_appearance`.
#[cfg(target_os = "linux")]
pub fn sync(cx: &mut gpui::App) {
    if resolve(cx.window_appearance()) {
        cx.refresh_windows();
    }
}

/// Resolve against one top-level window's appearance and repaint every
/// window if the palette changed. Every top-level view calls this first in
/// its render and on `observe_window_appearance`, so whichever windows are
/// open (the main window, a quit prompt, a native dialog) keep the palette
/// current; a change between two palettes of the same lightness repaints
/// them all.
pub fn sync_window(window: &gpui::Window, cx: &mut gpui::App) {
    // Reduced motion turned on mid-fade lands the fade on this frame.
    if cx.reduce_motion() && FADE.take().is_some() {
        cx.refresh_windows();
    }
    if resolve(window.appearance()) {
        cx.refresh_windows();
    }
    if fading() {
        // Every window, cached views included, draws each frame of a fade.
        window.on_next_frame(|_, cx| cx.refresh_windows());
    }
}

pub fn preference() -> Preference {
    Preference::from_u8(PREFERENCE.load(Ordering::Relaxed))
}

/// Pick the palette for the preference and the window appearance. Returns
/// whether the active palette changed, in which case every view must
/// render again.
pub fn resolve(appearance: gpui::WindowAppearance) -> bool {
    #[cfg(target_os = "linux")]
    let system = match SYSTEM_APPEARANCE.load(Ordering::Relaxed) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    };
    #[cfg(not(target_os = "linux"))]
    let system = None;
    let palette = resolved_palette(preference(), appearance, system).to_u8();
    ACTIVE_PALETTE.swap(palette, Ordering::Relaxed) != palette
}

fn resolved_palette(
    preference: Preference,
    appearance: gpui::WindowAppearance,
    system: Option<bool>,
) -> PaletteId {
    preference.fixed_palette().unwrap_or_else(|| {
        if system.unwrap_or_else(|| appearance_is_light(appearance)) {
            PaletteId::Light
        } else {
            PaletteId::Dark
        }
    })
}

/// Serializes tests that change the process-global theme and restores
/// Standard Maple on a dark OS when the test ends, panics included, so a
/// flip never leaks into another test that reads the palette.
///
/// Take it after any other test lock (`SETTINGS_IO_LOCK`, the localization
/// guard) so the locks are always acquired in one order.
#[cfg(test)]
pub(crate) struct TestThemeGuard(#[allow(dead_code)] parking_lot::MutexGuard<'static, ()>);

#[cfg(test)]
impl TestThemeGuard {
    pub(crate) fn acquire() -> Self {
        static LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
        Self(LOCK.lock())
    }
}

#[cfg(test)]
impl Drop for TestThemeGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "linux")]
        SYSTEM_APPEARANCE.store(0, Ordering::Relaxed);
        FADE.set(None);
        PREVIEWING.store(false, Ordering::Relaxed);
        set_preference(Preference::System);
        resolve(gpui::WindowAppearance::Dark);
    }
}

#[cfg(test)]
mod repaint_tests {
    use super::*;
    use gpui::{Context, IntoElement, Render, Styled as _, TestAppContext, Window, div};
    use std::{cell::Cell, rc::Rc};

    /// A top-level view that records the canvas color it last painted.
    /// `syncs` mirrors the app's top-level views, which call `sync_window`
    /// first in render; a view without it stands for a window that only
    /// reads the palette.
    struct Probe {
        painted: Rc<Cell<u32>>,
        syncs: bool,
    }

    impl Render for Probe {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if self.syncs {
                sync_window(window, cx);
            }
            self.painted.set(bg_app());
            div().size_full().bg(gpui::rgb(bg_app()))
        }
    }

    fn open(cx: &mut TestAppContext, syncs: bool) -> (gpui::WindowHandle<Probe>, Rc<Cell<u32>>) {
        let painted = Rc::new(Cell::new(0));
        let probe = painted.clone();
        let window = cx.add_window(move |_, _| Probe {
            painted: probe,
            syncs,
        });
        (window, painted)
    }

    #[gpui::test]
    fn a_switch_between_dark_themes_repaints_every_window(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        cx.update(|cx| apply_preference(Preference::Dark, cx));
        let (first, first_painted) = open(cx, true);
        let (_second, second_painted) = open(cx, true);
        cx.run_until_parked();
        assert_eq!(first_painted.get(), DARK.bg_app);
        assert_eq!(second_painted.get(), DARK.bg_app);

        // Settings: Graphite to Carbon, both dark.
        cx.update(|cx| apply_preference(Preference::Finish(Finish::Carbon), cx));
        cx.run_until_parked();
        assert_eq!(first_painted.get(), CARBON.bg_app);
        assert_eq!(second_painted.get(), CARBON.bg_app);

        // A change only one window's render notices still repaints the
        // other: resolution compares palettes, not lightness.
        set_preference(Preference::Finish(Finish::Steel));
        first
            .update(cx, |_, _, cx| cx.notify())
            .expect("first window is open");
        cx.run_until_parked();
        assert_eq!(first_painted.get(), STEEL.bg_app);
        assert_eq!(second_painted.get(), STEEL.bg_app);
    }

    /// Reduced motion turned on while a choice is fading in lands it on the
    /// next frame instead of letting it run out.
    #[gpui::test]
    fn reduced_motion_turned_on_mid_fade_lands_it_on_the_next_frame(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = std::time::Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Finish(Finish::Carbon), cx);
            transition_to(Preference::Finish(Finish::Enamel), cx);
        });
        motion::set_test_now(Some(start + motion::RECOLOR.duration / 4));
        assert_ne!(bg_app(), ENAMEL.bg_app, "mid-fade");

        cx.update(|cx| cx.set_reduce_motion(true));
        let (_window, painted) = open(cx, true);
        cx.run_until_parked();
        assert_eq!(painted.get(), ENAMEL.bg_app);
        assert!(!fading());
        motion::set_test_now(None);
    }

    /// With the main window gone (closed to the tray), an OS appearance
    /// change still reaches a remaining window that never resolves the
    /// palette itself: the portal update resolves at app level.
    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn an_os_change_repaints_a_window_that_does_not_resolve(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        set_system_appearance(gpui::WindowAppearance::Dark);
        cx.update(|cx| apply_preference(Preference::System, cx));
        let (_dialog, painted) = open(cx, false);
        cx.run_until_parked();
        assert_eq!(painted.get(), DARK.bg_app);

        // What the portal monitor does on a new color scheme.
        set_system_appearance(gpui::WindowAppearance::Light);
        cx.update(sync);
        cx.run_until_parked();
        assert_eq!(painted.get(), LIGHT.bg_app);
    }
}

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

    fn every_choice() -> Vec<Preference> {
        let mut all = Preference::STANDARD.to_vec();
        all.extend(Finish::ALL.map(Preference::Finish));
        all
    }

    #[test]
    fn finishes_ignore_the_os_appearance() {
        for finish in Finish::ALL {
            for appearance in [Light, Dark] {
                for system in [None, Some(true), Some(false)] {
                    assert_eq!(
                        resolved_palette(Preference::Finish(finish), appearance, system),
                        PaletteId::Finish(finish)
                    );
                }
            }
        }
    }

    #[test]
    fn finish_indices_follow_all() {
        for (index, finish) in Finish::ALL.into_iter().enumerate() {
            assert_eq!(usize::from(finish.index()), index, "{finish:?}");
        }
    }

    #[test]
    fn saved_ids_round_trip_and_keep_their_earlier_meaning() {
        for preference in every_choice() {
            assert_eq!(Preference::parse(preference.as_str()), preference);
            assert_eq!(Preference::from_u8(preference.to_u8()), preference);
        }
        for id in PaletteId::ALL {
            assert_eq!(PaletteId::from_u8(id.to_u8()), id);
        }
        // Values written before finishes existed.
        assert_eq!(Preference::parse("system"), Preference::System);
        assert_eq!(Preference::parse("light"), Preference::Light);
        assert_eq!(Preference::parse("dark"), Preference::Dark);
        // A newer app's finish, and damaged values.
        for unknown in ["finish-from-a-newer-app", "", "Titanium"] {
            assert_eq!(Preference::parse(unknown), Preference::System, "{unknown}");
        }
    }
}

/// Whether the active palette is a light one. Translucent overlays,
/// shadows and monochrome marks pick black or white by this; colors pick
/// from the palette itself.
pub fn is_light() -> bool {
    active_palette().is_light()
}

fn active_palette() -> PaletteId {
    PaletteId::from_u8(ACTIVE_PALETTE.load(Ordering::Relaxed))
}

macro_rules! tokens {
    ($($(#[$doc:meta])* $name:ident: $dark:literal, $light:literal;)*) => {
        #[derive(Clone, Copy)]
        struct Palette {
            $($name: u32,)*
        }

        const DARK: Palette = Palette { $($name: $dark,)* };
        const LIGHT: Palette = Palette { $($name: $light,)* };

        impl Palette {
            /// Every role `amount` of the way from this palette to `to`.
            fn toward(&self, to: &Palette, amount: f32) -> Palette {
                Palette { $($name: blend(self.$name, to.$name, amount),)* }
            }
        }

        $(
            $(#[$doc])*
            pub fn $name() -> u32 {
                shown(|palette| palette.$name)
            }
        )*
    };
}

fn palette() -> &'static Palette {
    active_palette().palette()
}

// Materials.

/// One shadow of a material, kept as data so materials stay consts: offset
/// `y` down, `blur`, `spread`, a color with alpha (`0xRRGGBBAA`), and
/// whether it is carved inside the shape rather than cast outside it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Shade {
    y: f32,
    blur: f32,
    spread: f32,
    rgba: u32,
    inset: bool,
}

impl Shade {
    /// The shadow at `amount` of its strength, for a material fading in or
    /// out.
    fn shadow(self, amount: f32) -> gpui::BoxShadow {
        let mut color = gpui::rgba(self.rgba);
        color.a *= amount.clamp(0., 1.);
        gpui::BoxShadow {
            color: color.into(),
            offset: gpui::point(px(0.), px(self.y)),
            blur_radius: px(self.blur),
            spread_radius: px(self.spread),
            inset: self.inset,
        }
    }
}

/// A soft shadow cast `y` below the shape. With no blur it is the hard
/// skirt under a plastic key.
const fn cast(y: f32, blur: f32, rgba: u32) -> Shade {
    Shade {
        y,
        blur,
        spread: 0.,
        rgba,
        inset: false,
    }
}

/// A one-pixel outline around the shape.
const fn ring(rgba: u32) -> Shade {
    Shade {
        y: 0.,
        blur: 0.,
        spread: 1.,
        rgba,
        inset: false,
    }
}

/// Light catching a raised top edge: a hairline inside the top.
const fn lip(rgba: u32) -> Shade {
    Shade {
        y: 1.,
        blur: 0.,
        spread: 0.,
        rgba,
        inset: true,
    }
}

/// Shade inside a recess, falling from its top edge.
const fn carve(y: f32, blur: f32, rgba: u32) -> Shade {
    Shade {
        y,
        blur,
        spread: 0.,
        rgba,
        inset: true,
    }
}

/// Light around the shape, as a lit button gives off.
const fn glow(blur: f32, spread: f32, rgba: u32) -> Shade {
    Shade {
        y: 0.,
        blur,
        spread,
        rgba,
        inset: false,
    }
}

/// A key's own face, for keys that differ from the surface around them
/// (Enamel's enamel caps): its fills and the colors drawn on it.
/// `material_faces_and_lamps_meet_their_floors` holds the labels to the
/// text floors.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Face {
    pub rest: u32,
    pub hover: u32,
    pub pressed: u32,
    /// Labels and icons.
    pub label: u32,
    /// A secondary label, such as the effort beside a model's name.
    pub detail: u32,
}

/// How a set of controls is raised: an optional face of its own, its
/// relief at rest and pressed, and how far a press sinks it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Keys {
    face: Option<Face>,
    rest: &'static [Shade],
    pressed: &'static [Shade],
    travel: f32,
}

/// The standard round send button's corner radius: half its 32 points.
const ROUND_SEND_RADIUS: f32 = 16.;

/// The send key's outline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SendShape {
    /// The standard round button.
    Round,
    /// A rounded key, `width` by `height` points.
    Key {
        width: f32,
        height: f32,
        radius: f32,
    },
}

/// Status marks lit as lamps: each sits in a dark bezel and glows in its
/// own color.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Lamps {
    bezel: u32,
    /// How strongly a lamp glows, 0 to 1.
    glow: f32,
}

/// A sheet's size: the sidebar's width, and taller than most windows.
const SHEET_WIDTH: Pixels = px(300.);
const SHEET_HEIGHT: Pixels = px(1100.);

/// An opaque paletted image behind the sidebars, drawn `SHEET_WIDTH` by
/// `SHEET_HEIGHT` points (taller with the sidebar) and holding `scale`
/// pixels per point. Brushed metal needs 2 to keep its grain sharp on a
/// Retina screen; a smooth glaze has no detail finer than a point, so it
/// draws as well at 1 at a quarter of the bytes.
/// `sheets_keep_sidebar_type_over_their_floors` holds the sidebars' type to
/// its floors on every color it holds, and the image to its scale.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Sheet {
    image: &'static str,
    /// Read by the size test alone: the image is drawn in points, filling
    /// its box, at any scale.
    #[cfg_attr(not(test), allow(dead_code))]
    scale: f32,
}

impl Sheet {
    /// The image's least size in pixels.
    #[cfg(test)]
    fn pixels(&self) -> (u32, u32) {
        let at_scale = |points: Pixels| (f32::from(points) * self.scale).ceil() as u32;
        (at_scale(SHEET_WIDTH), at_scale(SHEET_HEIGHT))
    }
}

/// Polished metal set into a surface: an opaque image of it stretched over
/// the surface, and the colors drawn on it in place of the palette's.
/// `inlays_keep_their_labels_over_their_floors` holds them to their floors
/// on every color the image holds.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Inlay {
    /// A paletted PNG, stretched to the surface.
    image: &'static str,
    /// Text and icons on the metal.
    label: u32,
    /// Secondary text, such as a row's project, and status marks.
    detail: u32,
    /// A control on the metal while hovered or pressed: a color and its
    /// alpha laid over the metal.
    press: u32,
    /// Hairlines over the metal's edge: the light along its top and the
    /// shade along its foot, each a color and its alpha.
    bevel: (u32, u32),
    /// The image's darkest and lightest colors, which bound how text reads
    /// on it while it fades; the inlay test keeps them true to the image.
    tones: (u32, u32),
}

/// Text on an inlay reads at this on every frame of a fade, or as well as
/// the palette's own text on the surface under it, if that is less (two
/// looks of opposite lightness pass through grey whatever the metal does).
const INLAY_FADE_FLOOR: f64 = 4.5;

impl Inlay {
    /// How the metal shows `amount` of the way in over `under`, the
    /// surface's own color, beneath `texts`, the palette's colors for what
    /// is written on it; and whether that text takes the metal's inks
    /// (`inks`) instead. Text switches to the metal's ink halfway in, so
    /// it changes lightness once, in step with the metal. Where a partly
    /// shown metal would leave the text below [`INLAY_FADE_FLOOR`], the
    /// metal holds back (before the switch) or comes forward (after it) to
    /// where the text still reads, so no frame draws it unreadable.
    fn fade(&self, amount: f32, under: u32, texts: &[u32], inks: &[u32]) -> (f32, bool) {
        if amount <= 0. {
            return (0., false);
        }
        if amount >= 1. {
            return (1., true);
        }
        let metal = amount >= 0.5;
        let floor = texts
            .iter()
            .map(|&text| contrast(text, under))
            .fold(INLAY_FADE_FLOOR, f64::min);
        let drawn = if metal { inks } else { texts };
        let (dark, light) = self.tones;
        // Contrast falls or rises with the metal's opacity, so its darkest
        // and lightest colors bound every color between.
        let reads = |opacity: f32| {
            drawn.iter().all(|&ink| {
                [dark, light]
                    .into_iter()
                    .all(|tone| contrast(ink, over(tone, under, opacity)) >= floor)
            })
        };
        if reads(amount) {
            return (amount, metal);
        }
        // The opacity nearest `amount` where the text reads: between it and
        // full metal after the switch, between none and it before.
        let (mut low, mut high) = if metal { (amount, 1.) } else { (0., amount) };
        for _ in 0..10 {
            let middle = (low + high) / 2.;
            if reads(middle) == metal {
                high = middle;
            } else {
                low = middle;
            }
        }
        (if metal { high } else { low }, metal)
    }
}

/// A surface a material can inlay with metal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inlaid {
    /// Your messages' bubbles.
    Bubble,
    /// The selected sidebar row.
    Selection,
}

/// An inlay as worn now: how opaque its image is, which its bevel and
/// tints follow, and whether text on it takes the metal's colors or still
/// the palette's. Settled, the metal is whole under its own colors; while
/// a material fades, [`Inlay::fade`] keeps its text readable.
#[derive(Debug, Clone, Copy)]
pub struct WornInlay {
    inlay: Inlay,
    amount: f32,
    metal: bool,
}

impl WornInlay {
    /// The metal's image, stretched over the box it is placed in and fading
    /// with the material.
    fn image(&self) -> gpui::Img {
        use gpui::prelude::*;
        gpui::img(self.inlay.image)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .object_fit(gpui::ObjectFit::Fill)
            .opacity(self.amount)
    }

    /// The metal's bevel over its image: drawn as a layer of its own, since
    /// a surface's inset shadows paint under its children.
    fn bevel(&self) -> gpui::Div {
        use gpui::prelude::*;
        let (light, shade) = self.inlay.bevel;
        let line = |y: f32, rgba: u32| Shade {
            y,
            blur: 0.,
            spread: 0.,
            rgba,
            inset: true,
        };
        gpui::div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .shadow(vec![
                line(1., light).shadow(self.amount),
                line(-1., shade).shadow(self.amount),
            ])
    }

    /// The metal, as the first child of the surface it covers: rounded to
    /// `radius`, the surface's own less any border.
    pub fn metal(&self, radius: Pixels) -> gpui::Div {
        use gpui::prelude::*;
        gpui::div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .child(plate(self.image(), radius))
            .child(plate(self.bevel(), radius))
    }

    /// The metal of a surface `width` wide, seen through this box: for a
    /// strip laid over the surface's end, whose right edge sits `inset`
    /// short of the surface's. The metal lines up with the surface's own
    /// underneath, grain and light alike.
    pub fn metal_through(&self, width: Pixels, inset: Pixels, radius: Pixels) -> gpui::Div {
        use gpui::prelude::*;
        gpui::div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .overflow_hidden()
            .child(
                gpui::div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(-inset)
                    .w(width)
                    .child(plate(self.image(), radius))
                    .child(plate(self.bevel(), radius)),
            )
    }

    /// The metal's color for a label, or `base`, the palette's, until the
    /// metal is far enough in for its own to read better.
    pub fn label(&self, base: u32) -> u32 {
        if self.metal { self.inlay.label } else { base }
    }

    /// The metal's color for secondary text or a mark, or `base`, the
    /// palette's, as [`WornInlay::label`] chooses.
    pub fn detail(&self, base: u32) -> u32 {
        if self.metal { self.inlay.detail } else { base }
    }

    /// The tint over a hovered control on the metal.
    pub fn press(&self) -> gpui::Rgba {
        let mut color = gpui::rgba(self.inlay.press);
        color.a *= self.amount;
        color
    }

    /// The tint over a pressed control on the metal: twice the hover's, so
    /// a press reads past it.
    pub fn pressed(&self) -> gpui::Rgba {
        let hover = self.press();
        gpui::Rgba {
            a: (hover.a * 2.).min(1.),
            ..hover
        }
    }
}

/// How a finish is made beyond its colors: a sheet of its metal behind the
/// sidebars, the relief and polish of its keys, wells and cards, lamps for
/// status, and the outline of its plates. Every color text is drawn in still comes
/// from the palette, so the contrast tests keep covering what people read;
/// a key face that brings its own label colors is held to the same floors.
/// Finishes without a material draw flat, exactly as before.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Material {
    /// The metal itself, behind the sidebars.
    sheet: Option<Sheet>,
    /// The selected sidebar row's relief.
    row: &'static [Shade],
    /// The composer's chips raised as keys; `None` leaves them flat.
    chips: Option<Keys>,
    /// Pill buttons raised as keys.
    pills: Option<Keys>,
    send: SendShape,
    send_rest: &'static [Shade],
    send_pressed: &'static [Shade],
    /// The composer box: a well, or a raised plate.
    composer: &'static [Shade],
    /// Code blocks.
    code: &'static [Shade],
    /// Your messages' bubbles and permission requests.
    card: &'static [Shade],
    /// Metal set into your messages' bubbles; `None` leaves them flat.
    bubbles: Option<Inlay>,
    /// Metal set into the selected sidebar row. Only over a sheet, where
    /// titles end in an ellipsis rather than fading into a flat copy of the
    /// row's color.
    selection: Option<Inlay>,
    /// A coin struck for the send key, drawn over its fill under the arrow:
    /// a PNG with alpha, three times the key's size in points.
    coin: Option<&'static str>,
    lamps: Option<Lamps>,
    /// An engraved line over the sidebar's footer: its shadow, then the
    /// light just under it.
    groove: Option<(u32, u32)>,
    /// Armour plates: the top-right and bottom-left corners cut nearly
    /// square.
    plates: bool,
}

/// A surface a material shapes and gives relief.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    /// The selected row in a sidebar.
    Row,
    /// The composer box.
    Composer,
    /// A code block.
    Code,
    /// Your message's bubble or a permission request.
    Card,
}

/// The material on screen and how far in it is: 1 once settled, less
/// while a theme change fades one material out and the next one in.
#[derive(Debug, Clone, Copy)]
struct Worn {
    material: &'static Material,
    amount: f32,
}

/// A raised set of controls as worn now: its face, if it has one of its
/// own, and its relief and press, already faded to the material's amount.
#[derive(Debug, Clone)]
pub struct WornKeys {
    pub face: Option<Face>,
    /// How far in the material is, 0 to 1.
    pub amount: f32,
    pub rest: Vec<gpui::BoxShadow>,
    pub pressed: Vec<gpui::BoxShadow>,
    pub travel: Pixels,
}

impl Worn {
    fn keys(self, keys: Keys) -> WornKeys {
        WornKeys {
            face: keys.face,
            amount: self.amount,
            rest: self.shadows(keys.rest),
            pressed: self.shadows(keys.pressed),
            travel: px(keys.travel * self.amount),
        }
    }

    fn shadows(self, shades: &[Shade]) -> Vec<gpui::BoxShadow> {
        shades
            .iter()
            .map(|shade| shade.shadow(self.amount))
            .collect()
    }
}

impl WornKeys {
    /// `base`, the palette's color for this part, moved toward `face`'s
    /// as far as the material has come in.
    pub fn tint(&self, base: u32, face: impl FnOnce(&Face) -> u32) -> u32 {
        self.face
            .as_ref()
            .map_or(base, |own| blend(base, face(own), self.amount))
    }
}

/// The material on screen, if the finish worn has one. During a theme
/// change the material leaving fades out over the first half and the one
/// arriving fades in over the second, so two never show at once.
fn material() -> Option<Worn> {
    let to = active_palette().material();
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
        Some(fade) => fade
            .amount(motion::now())
            .map_or_else(settled, |amount| fade.worn(to, amount)),
    })
}

/// The worn material's relief for `part`; empty without one.
pub fn relief(part: Part) -> Vec<gpui::BoxShadow> {
    material().map_or_else(Vec::new, |worn| {
        worn.shadows(match part {
            Part::Row => worn.material.row,
            Part::Composer => worn.material.composer,
            Part::Code => worn.material.code,
            Part::Card => worn.material.card,
        })
    })
}

/// The composer's chips as keys, if the worn material raises them.
pub fn chip_keys() -> Option<WornKeys> {
    material().and_then(|worn| Some(worn.keys(worn.material.chips?)))
}

/// [`WornKeys::tint`] for the composer's chips without building their
/// relief, for colors drawn on every frame: `base` while they are flat or
/// have no face of their own.
pub fn chip_tint(base: u32, face: impl FnOnce(&Face) -> u32) -> u32 {
    material()
        .and_then(|worn| Some((worn.amount, worn.material.chips?.face?)))
        .map_or(base, |(amount, own)| blend(base, face(&own), amount))
}

/// How far in the material raising the composer's chips is, 0 while they
/// are flat: [`chip_keys`]'s `amount` without building their relief.
pub fn chips_raised() -> f32 {
    material()
        .filter(|worn| worn.material.chips.is_some())
        .map_or(0., |worn| worn.amount)
}

/// How far in a material that cuts its surfaces as plates ([`plate`]) is,
/// 0 without one.
pub fn plated() -> f32 {
    material()
        .filter(|worn| worn.material.plates)
        .map_or(0., |worn| worn.amount)
}

/// Pill buttons as keys, if the worn material raises them.
pub fn pill_keys() -> Option<WornKeys> {
    material().and_then(|worn| Some(worn.keys(worn.material.pills?)))
}

/// The send key as worn: its outline, its relief at rest and pressed, and
/// how far a press sinks it. Without a material, the standard round
/// button with no relief.
pub fn send_key() -> (SendShape, WornKeys) {
    match material() {
        Some(worn) => {
            let shape = match worn.material.send {
                SendShape::Key {
                    width,
                    height,
                    radius,
                } => {
                    // Grow from the 32-point circle as the material comes
                    // in: its corners start at the circle's own radius, 16,
                    // so the outline changes over the whole fade.
                    let toward = |from: f32, to: f32| from + (to - from) * worn.amount;
                    SendShape::Key {
                        width: toward(32., width),
                        height: toward(32., height),
                        radius: toward(ROUND_SEND_RADIUS, radius),
                    }
                }
                SendShape::Round => SendShape::Round,
            };
            (
                shape,
                worn.keys(Keys {
                    face: None,
                    rest: worn.material.send_rest,
                    pressed: worn.material.send_pressed,
                    travel: 1.,
                }),
            )
        }
        None => (
            SendShape::Round,
            WornKeys {
                face: None,
                amount: 0.,
                rest: Vec::new(),
                pressed: Vec::new(),
                travel: px(0.),
            },
        ),
    }
}

/// Round `element`'s corners as the worn material shapes its surfaces:
/// evenly, or as an armour plate whose top-right and bottom-left corners
/// are cut nearly square.
pub fn plate<E: gpui::Styled>(element: E, radius: Pixels) -> E {
    match material() {
        Some(worn) if worn.material.plates => {
            let big = radius + px(2.) * worn.amount;
            let small = radius + (px(2.) - radius) * worn.amount;
            element
                .rounded_tl(big)
                .rounded_br(big)
                .rounded_tr(small)
                .rounded_bl(small)
        }
        _ => element.rounded(radius),
    }
}

/// [`plate`] for a pill: fully round, or a plate a little rounder than a
/// card's.
pub fn plate_pill<E: gpui::Styled>(element: E) -> E {
    match material() {
        Some(worn) if worn.material.plates => plate(element, px(12.)),
        _ => element.rounded_full(),
    }
}

/// The worn material's sheet, for the first child of a sidebar or of a
/// part of one that must hide what scrolls beneath it while showing the
/// metal: `top` is how far below the sidebar's top the part starts and
/// `height` the sidebar's height. The sheet sits at its own width from the
/// sidebar's top left and is as tall as the sidebar, or its own height if
/// that is more, so the pieces every part draws line up. It is clipped to
/// the part and never takes the pointer.
pub fn sheet(top: Pixels, height: Pixels) -> Option<gpui::Div> {
    use gpui::prelude::*;
    let worn = material()?;
    let path = worn.material.sheet?.image;
    Some(
        gpui::div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .overflow_hidden()
            .child(
                gpui::img(path)
                    .absolute()
                    .left_0()
                    .top(-top)
                    .w(SHEET_WIDTH)
                    .h(height.max(SHEET_HEIGHT))
                    .object_fit(gpui::ObjectFit::Cover)
                    .opacity(worn.amount),
            ),
    )
}

/// Whether a sheet is behind the sidebars. Their parts then leave their own
/// background clear, and titles end in an ellipsis: a fade into a flat
/// color can't match the metal behind it.
pub fn sheet_worn() -> bool {
    material().is_some_and(|worn| worn.material.sheet.is_some())
}

/// The metal the worn material sets into `part`, if any.
pub fn inlay(part: Inlaid) -> Option<WornInlay> {
    let worn = material()?;
    let inlay = match part {
        Inlaid::Bubble => worn.material.bubbles,
        Inlaid::Selection => worn.material.selection,
    }?;
    // The surface under the metal and the palette's text on it: a bubble's
    // message and the name over it (the Appearance preview's), or a
    // selected row's title and project line.
    let (amount, metal) = match part {
        Inlaid::Bubble => inlay.fade(
            worn.amount,
            bg_user_bubble(),
            &[text_primary(), text_secondary()],
            &[inlay.label, inlay.detail],
        ),
        Inlaid::Selection => inlay.fade(
            worn.amount,
            bg_sidebar_row_selected(),
            &[text_sidebar(), text_secondary()],
            &[inlay.label, inlay.detail],
        ),
    };
    Some(WornInlay {
        inlay,
        amount,
        metal,
    })
}

/// Text on your message's bubble: the palette's, or the label of the metal
/// set into it.
pub fn bubble_text() -> u32 {
    let base = text_primary();
    inlay(Inlaid::Bubble).map_or(base, |inlay| inlay.label(base))
}

/// The metal set into your message's bubble, if any, as the bubble's first
/// child (the bubble `relative`): rounded to `radius`, the bubble's less
/// its border.
pub fn bubble_inlay(radius: Pixels) -> Option<gpui::Div> {
    inlay(Inlaid::Bubble).map(|inlay| inlay.metal(radius))
}

/// The send key's coin, if the worn material strikes one, fading with it:
/// for the key's fill layer, under the arrow.
pub fn coin() -> Option<gpui::Img> {
    use gpui::prelude::*;
    let worn = material()?;
    let path = worn.material.coin?;
    Some(
        gpui::img(path)
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .object_fit(gpui::ObjectFit::Fill)
            .opacity(worn.amount),
    )
}

/// A status mark's lamp, if the worn material lights them: the bezel it
/// sits in and the glow around it, in `color`.
pub fn lamp(color: u32) -> Vec<gpui::BoxShadow> {
    material()
        .and_then(|worn| Some((worn, worn.material.lamps?)))
        .map_or_else(Vec::new, |(worn, lamps)| {
            let glow_alpha = (lamps.glow * 255.).round() as u32;
            worn.shadows(&[ring(lamps.bezel), glow(6., 1., (color << 8) | glow_alpha)])
        })
}

/// The engraved line over a sidebar's footer, if the worn material cuts
/// one: the line's color, and the light just under it. The light is drawn
/// as a hairline of its own so it shows over a sheet.
pub fn groove() -> Option<(gpui::Rgba, gpui::Rgba)> {
    let worn = material()?;
    let (shadow, light) = worn.material.groove?;
    let fade = |rgba: u32| {
        let mut color = gpui::rgba(rgba);
        color.a *= worn.amount;
        color
    };
    Some((fade(shadow), fade(light)))
}

impl PaletteId {
    fn material(self) -> Option<&'static Material> {
        match self {
            Self::Finish(Finish::Mecha) => Some(&MECHA_MATERIAL),
            Self::Finish(Finish::Titanium) => Some(&TITANIUM_MATERIAL),
            Self::Finish(Finish::Enamel) => Some(&ENAMEL_MATERIAL),
            Self::Finish(Finish::Gilded) => Some(&GILDED_MATERIAL),
            _ => None,
        }
    }
}

/// Satin titanium, a denser grade of the sheet, set into the selected row:
/// graphite type on it, a light hairline along its top and shade along its
/// foot.
const TITANIUM_STRIP: Inlay = Inlay {
    image: "materials/titanium-plate.png",
    label: 0x182025,
    detail: 0x28333c,
    press: 0x101a220e,
    bevel: (0xffffff8c, 0x18232d45),
    tones: (0xb2b9c0, 0xdbdfe2),
};

/// Satin titanium: brushed titanium behind the sidebars, the selected row a
/// darker machined strip set into it, a recessed composer and code blocks,
/// and an engraved line over the footer. The composer's keys stay flat.
static TITANIUM_MATERIAL: Material = Material {
    sheet: Some(Sheet {
        image: "materials/titanium-sheet.png",
        scale: 2.,
    }),
    row: &[ring(0x40505eae), cast(1., 2., 0x18232d21)],
    chips: None,
    pills: None,
    send: SendShape::Round,
    send_rest: &[lip(0xffffff40), cast(1., 2., 0x18232d38)],
    send_pressed: &[carve(1., 2., 0x53170652)],
    composer: &[carve(1., 3., 0x19263120), cast(1., 0., 0xffffffa6)],
    code: &[carve(1., 2., 0x1926311a)],
    card: &[lip(0xffffff73)],
    bubbles: None,
    selection: Some(TITANIUM_STRIP),
    coin: None,
    lamps: None,
    groove: Some((0x36434f45, 0xffffffad)),
    plates: false,
};

/// Lapis enamel: glazed blue enamel behind the sidebars, the composer's
/// chips raised as enamel caps with a pale rim, a pale blue send key,
/// status marks lit as small lamps, and an engraved line over the footer.
static ENAMEL_MATERIAL: Material = Material {
    // A smooth glaze, unbrushed: nothing finer than a point to keep.
    sheet: Some(Sheet {
        image: "materials/enamel-sheet.png",
        scale: 1.,
    }),
    row: &[lip(0xc7e8ff3d), ring(0x89bae9b0), cast(1., 2., 0x070d2366)],
    chips: Some(Keys {
        face: Some(Face {
            rest: 0x213964,
            hover: 0x294879,
            pressed: 0x182f58,
            label: 0xe7f2ff,
            detail: 0xb2ccf1,
        }),
        rest: &[lip(0xc8e8ff36), ring(0x527fb58c), cast(1., 2., 0x060d2266)],
        pressed: &[carve(1., 2., 0x060d2280), ring(0x527fb58c)],
        travel: 1.,
    }),
    pills: None,
    send: SendShape::Key {
        width: 34.,
        height: 34.,
        radius: 17.,
    },
    send_rest: &[lip(0xe7f5ff85), ring(0x315e96cc), cast(1., 3., 0x060d2280)],
    send_pressed: &[carve(1., 2., 0x11294c66)],
    composer: &[carve(1., 3., 0x060d2266)],
    code: &[carve(1., 3., 0x060d2273)],
    card: &[lip(0xb7deff14)],
    bubbles: None,
    selection: None,
    coin: None,
    lamps: Some(Lamps {
        bezel: 0x050d24cc,
        glow: 0.18,
    }),
    groove: Some((0x081332e6, 0x5686be66)),
    plates: false,
};

/// White armour plates: corners cut like plate armour, a raised composer
/// plate, a red send plate and a yellow selection ringed in its shadow.
static MECHA_MATERIAL: Material = Material {
    sheet: None,
    row: &[ring(0x8c640052), cast(1., 2., 0x0e163029)],
    chips: None,
    pills: Some(Keys {
        face: None,
        rest: &[cast(1., 2., 0x0e163024)],
        pressed: &[carve(1., 2., 0x0e163029)],
        travel: 1.,
    }),
    send: SendShape::Key {
        width: 40.,
        height: 30.,
        radius: 10.,
    },
    send_rest: &[cast(1., 2., 0x780a004d)],
    send_pressed: &[carve(1., 2., 0x50000059)],
    composer: &[cast(1., 3., 0x0e163014), cast(8., 20., 0x0e16300f)],
    code: &[],
    card: &[cast(1., 2., 0x0e163012)],
    bubbles: None,
    selection: None,
    coin: None,
    lamps: None,
    // The seam between two plates.
    groove: Some((0x0e163033, 0xffffffcc)),
    plates: true,
};

/// Brushed antique gold, set into Gilded's bubbles and selected row: ink on
/// it, a bronze detail line, a light hairline along its top and shade along
/// its foot.
const GILDED_PLATE: Inlay = Inlay {
    image: "materials/gilded-plate.png",
    label: 0x1a1203,
    detail: 0x33210a,
    press: 0x1a12031f,
    bevel: (0xfff4d680, 0x24180461),
    tones: (0xb18f4c, 0xf2e3bb),
};

/// Black and gold: brushed black metal behind the sidebars, lit from above;
/// your messages and the selected row inlaid with polished gold under ink;
/// cards, keys and the composer edged in hairlines that catch the light; a
/// gold coin to send; status marks lit as lamps; a groove over the footer.
static GILDED_MATERIAL: Material = Material {
    sheet: Some(Sheet {
        image: "materials/gilded-sheet.png",
        scale: 2.,
    }),
    row: &[ring(0x5e4714ff), cast(1., 3., 0x000000b3)],
    chips: Some(Keys {
        face: None,
        rest: &[lip(0xffecbe12), ring(0x3a3222ff), cast(1., 2., 0x00000073)],
        pressed: &[carve(1., 2., 0x00000080), ring(0x3a3222ff)],
        travel: 1.,
    }),
    pills: Some(Keys {
        face: None,
        rest: &[lip(0xfff4d659), ring(0x5e4714ff), cast(1., 2., 0x00000080)],
        pressed: &[carve(1., 2., 0x24180466), ring(0x5e4714ff)],
        travel: 1.,
    }),
    send: SendShape::Key {
        width: 36.,
        height: 36.,
        radius: 18.,
    },
    send_rest: &[ring(0x5e4714ff), cast(1., 3., 0x000000b3)],
    send_pressed: &[ring(0x5e4714ff), carve(1., 2., 0x24180466)],
    composer: &[ring(0x5c4a26ff), carve(1., 3., 0x00000080)],
    code: &[carve(1., 3., 0x0000008c)],
    card: &[lip(0xffecbe0d), cast(1., 2., 0x00000073)],
    bubbles: Some(GILDED_PLATE),
    selection: Some(GILDED_PLATE),
    coin: Some("materials/gilded-coin.png"),
    lamps: Some(Lamps {
        bezel: 0x000000b3,
        glow: 0.45,
    }),
    groove: Some((0x050403ff, 0x2a2418ff)),
    plates: false,
};

tokens! {
    // Surfaces. Light: white page, neutral-50 cards, pebble-50 sidebar.
    // Dark: lifted well (not near-black) with pebble-tinted chrome so
    // body type does not bloom. Depth is app < sidebar < elevated.
    bg_app: 0x18181c, 0xffffff;
    bg_sidebar: 0x1e1e24, 0xf7f7f9;
    bg_elevated: 0x27272e, 0xffffff;
    bg_sidebar_card: 0x27272e, 0xfafafa;
    bg_sidebar_pill: 0x32323a, 0xe8e8ed;
    bg_input: 0x1c1c22, 0xffffff;
    bg_user_bubble: 0x27272e, 0xe8e8ed;
    bg_code_block: 0x141416, 0xf7f7f9;
    bg_tool_card: 0x1e1e24, 0xfafafa;

    // Hairlines. pebble-100 on light; a step above each dark surface.
    border: 0x3a3a44, 0xe8e8ed;
    border_subtle: 0x2c2c34, 0xf1f1f4;

    // Text. Light: neutral-900 / 600 / 400 / 300.
    // Dark body is Pebble 200 (~12:1 on the well), not Pebble 50, so
    // Regular and SemiBold stay distinct. Headings sit one step brighter.
    text_primary: 0xd1d2dc, 0x171717;
    /// Sidebar text stays softer than body text in both themes.
    text_sidebar: 0xbcbdc8, 0x45454b;
    text_heading: 0xe8e8ed, 0x171717;
    text_secondary: 0xbabccb, 0x525252;
    /// Captions. Light sits between neutral-500 and 600: neutral-400 was
    /// 2.5:1 on white, under the 4.5:1 the contrast test holds text to.
    text_muted: 0x9c9dab, 0x6b6b6b;
    text_faint: 0x5e5f6e, 0xd4d4d4;

    /// Maple coral (maple-500): send button, focus, caret, question cards.
    accent: 0xff9771, 0xff9771;
    /// Hover for accent fills: maple-400 on dark, maple-600 on light.
    accent_hover: 0xffa88a, 0xf67d57;
    /// Text and icons placed on an accent fill (pebble-50).
    on_accent: 0xf7f7f9, 0xf7f7f9;
    /// Soft coral container (maple-100 / a dark coral tint).
    accent_container: 0x3a2118, 0xffe8e0;
    /// Coral for text in the accent hue (slash commands, status badges,
    /// the Full access chip) and for an icon on a coral container:
    /// maple-500 on dark, maple-800 on light, where lighter steps wash out.
    accent_ink: 0xff9771, 0xd04926;
    /// `accent_ink` where it must also read on the chrome fills a control
    /// takes when hovered, open or pressed (the pill, the selected row's
    /// fill): the model chip's top effort, a menu's current-item check.
    /// The same as `accent_ink` but on Cloud, where maple-800 falls short
    /// on those fills and this takes maple-900.
    accent_ink_strong: 0xff9771, 0xa83515;

    status_running: 0xbabccb, 0xa3a3a3;
    status_success: 0x8fa35a, 0x7b8f4a;
    status_error: 0xe07052, 0xd05e41;
    /// Wavy underline under a misspelled word in the composer.
    spell_error: 0xe07052, 0xd05e41;
    /// Amber-700 on light: the dark amber was 2.3:1 on white.
    status_warning: 0xd4a35a, 0xb45309;

    code_text: 0xe8e8ed, 0x171717;
    /// Links take the tertiary Bark scale (bark-300 / bark-500).
    link: 0xc29a8d, 0x9e7469;
    /// A short label's pill, such as the Popular badge: coral on the dark
    /// coral container on dark; on light, where coral read like an alert,
    /// secondary grey on pebble-200, a step darker than a highlighted
    /// row so the pill stays visible on one. 4.5:1 or better.
    badge_fill: 0x3a2118, 0xd1d2dc;
    badge_text: 0xff9771, 0x525252;

    /// Elicitation row fill/border: the coral container and maple-300.
    permission_fill: 0x2a1a14, 0xffe8e0;
    permission_border: 0x784a38, 0xffbaa2;

    /// Panel docked inside the composer (the out-of-usage notice): half a
    /// step above the composer's well. It also fills the frame around the
    /// composer.
    bg_composer_tray: 0x222228, 0xf7f7f9;
    /// The hairline around the composer's frame: quieter than
    /// `border` on dark, where the tray already sets the frame apart.
    composer_frame_border: 0x2c2c34, 0xe8e8ed;
    /// The composer's border while it holds focus: Maple coral, a step
    /// deeper on white so the line still reads.
    composer_focus: 0xff9771, 0xf67d57;
    /// A firmer hairline for a hovered well, such as the attach drop zone.
    border_strong: 0x4a4a56, 0xd1d2dc;

    user_bubble_border: 0x3a3a44, 0xe8e8ed;

    /// Sidebar chrome: segmented toggle track, row hover, selected row
    /// (pebble-100 / pebble-200 on light).
    bg_sidebar_chrome: 0x1e1e24, 0xffffff;
    bg_sidebar_row_hover: 0x32323a, 0xe8e8ed;
    bg_sidebar_row_selected: 0x3a3a44, 0xd1d2dc;
    bg_sidebar_row_selected_hover: 0x43434e, 0xc5c6d1;
    /// A running task's breathing dot: Pebble 300 on dark, Pebble 500 on
    /// light, where a lighter grey vanished on the selected row.
    sidebar_running: 0xbabccb, 0x8c8d96;
    /// The band that crosses a running task's title on dark (Pebble 50).
    /// Light does not shine: it has no ink brighter than its text.
    sidebar_running_shine: 0xf7f7f9, 0x171717;
    /// The dot of a task that finished while unseen: a clearer success
    /// green than `status_success`'s olive, which read as dull at 8 px.
    sidebar_finished: 0x4fc298, 0x18a44e;
    /// The mark of a task that failed: `status_error`, a step lighter where
    /// that red falls short on a selected row's fill (Dracula).
    sidebar_failed: 0xe07052, 0xd05e41;

    /// Display headings (Array face): pebble-300 on dark, pebble-800 on
    /// light, as the brand kit sets its section titles.
    display_text: 0xbabccb, 0x474854;

    /// Send button gradient stops (maple-500 to maple-700).
    send_top: 0xff9771, 0xff9771;
    send_bottom: 0xe8633d, 0xe8633d;

    /// Title bar control buttons.
    bg_title_control: 0x3a3a44, 0xe8e8ed;
    bg_title_control_hover: 0x474854, 0xd1d2dc;

    /// Text input caret; near the primary text color of each palette.
    text_cursor: 0xf7f7f9, 0x171717;

    /// High-contrast default/primary action pill (WCAG AAA in both themes,
    /// matching `maple-theme-spec.md`'s inverted button foreground/fill).
    bg_default_button: 0xe8e8ed, 0x171717;
    bg_default_button_hover: 0xf7f7f9, 0x2c2c34;
    bg_default_button_active: 0xd1d2dc, 0x404040;
    text_on_default_button: 0x18181c, 0xf7f7f9;

    /// Usage chart gridlines and axis rule.
    chart_grid: 0x262626, 0xededed;
    chart_axis: 0x3a3a3a, 0xd4d4d4;

    /// Text and icons on a `status_error` fill (destructive buttons) and on
    /// a `status_success` fill (a completed plan step). Stock palettes keep
    /// the accent foreground they used.
    on_error: 0xf7f7f9, 0xf7f7f9;
    on_success: 0xf7f7f9, 0xf7f7f9;
    /// A switch's knob while it is off, on the off track. When on, the knob
    /// takes `on_accent` on the accent track.
    switch_knob_off: 0xf7f7f9, 0xf7f7f9;
    /// The effort slider's thumb, drawn against the send-gradient fill.
    slider_thumb: 0xf7f7f9, 0xf7f7f9;
    /// Fill of the legacy accent action button behind an `on_accent` label.
    /// It equals the accent except where a theme's accent must stay bright
    /// for focus rings and marks, too bright for a readable label.
    accent_fill: 0xff9771, 0xff9771;
    accent_fill_hover: 0xffa88a, 0xf67d57;
    /// The accent button's fill while pressed, behind its `on_accent` label.
    accent_fill_active: 0xe8633d, 0xe8633d;
}

// Finishes. Each lists every role, so a new role cannot silently fall back
// to a stock color. Carbon, Titanium and Steel wear Maple orange: dark
// finishes draw it bright with an ink label (#F67D57), light ones a deeper
// step with a white label (#D2522A). Mecha, Patina, Olive, Enamel and
// Gilded carry an accent of their own and Dracula its purple. Every finish
// meets every floor in `rendered_pairs_meet_their_floors` without
// exemptions. Values are generated and pre-checked by the Maple Finishes
// palette script.

/// Carbon fibre: true black, silver hairlines. Dark.
const CARBON: Palette = Palette {
    bg_app: 0x0a0a0b,
    bg_sidebar: 0x000000,
    bg_elevated: 0x121213,
    bg_sidebar_card: 0x0e0e0f,
    bg_sidebar_pill: 0x1c1c1f,
    bg_input: 0x0f0f10,
    bg_user_bubble: 0x18181a,
    bg_code_block: 0x050505,
    bg_tool_card: 0x111112,
    border: 0x2a2a2d,
    border_subtle: 0x1a1a1c,
    text_primary: 0xe4e4e6,
    text_sidebar: 0xc9c9cd,
    text_heading: 0xf7f7f8,
    text_secondary: 0xb4b4b9,
    text_muted: 0x8e8e94,
    text_faint: 0x48484d,
    accent: 0xf67d57,
    accent_hover: 0xf98f6e,
    on_accent: 0x1a0e09,
    accent_container: 0x2a1712,
    accent_ink: 0xff9a78,
    accent_ink_strong: 0xff9a78,
    status_running: 0xb4b4b9,
    status_success: 0x97c26b,
    status_error: 0xf0806a,
    spell_error: 0xf0806a,
    status_warning: 0xe5b45e,
    code_text: 0xf7f7f8,
    link: 0x8fb0d9,
    badge_fill: 0x2a1712,
    badge_text: 0xff9a78,
    permission_fill: 0x1e110d,
    permission_border: 0x7a4535,
    bg_composer_tray: 0x141415,
    composer_frame_border: 0x1a1a1c,
    composer_focus: 0xf67d57,
    border_strong: 0x3a3a3d,
    user_bubble_border: 0x2a2a2d,
    bg_sidebar_chrome: 0x000000,
    bg_sidebar_row_hover: 0x141416,
    bg_sidebar_row_selected: 0x1e1e21,
    bg_sidebar_row_selected_hover: 0x26262a,
    sidebar_running: 0xb4b4b9,
    sidebar_running_shine: 0xf4f4f5,
    sidebar_finished: 0x97c26b,
    sidebar_failed: 0xf0806a,
    display_text: 0xb4b4b9,
    send_top: 0xf67d57,
    send_bottom: 0xe5633a,
    bg_title_control: 0x1e1e21,
    bg_title_control_hover: 0x29292d,
    text_cursor: 0xf7f7f8,
    bg_default_button: 0xf7f7f8,
    bg_default_button_hover: 0xffffff,
    bg_default_button_active: 0xe2e2e4,
    text_on_default_button: 0x0a0a0b,
    chart_grid: 0x2a2a2d,
    chart_axis: 0x3a3a3e,
    on_error: 0x0a0a0b,
    on_success: 0x0a0a0b,
    switch_knob_off: 0xe4e4e6,
    slider_thumb: 0xf7f7f8,
    accent_fill: 0xf67d57,
    accent_fill_hover: 0xf98f6e,
    accent_fill_active: 0xe86c45,
};

/// Satin titanium: a brushed titanium sheet behind the sidebar, a darker
/// machined strip for the selected task, cool silver surfaces, Maple orange.
/// Light.
const TITANIUM: Palette = Palette {
    bg_app: 0xebedef,
    bg_sidebar: 0xe1e3e5,
    bg_elevated: 0xf8f9f9,
    bg_sidebar_card: 0xe9ebed,
    bg_sidebar_pill: 0xd9dde0,
    bg_input: 0xfcfdfd,
    bg_user_bubble: 0xdde1e4,
    bg_code_block: 0xd5dadf,
    bg_tool_card: 0xe4e8eb,
    border: 0xb4bcc3,
    border_subtle: 0xcfd4d8,
    text_primary: 0x202428,
    text_sidebar: 0x2e353b,
    text_heading: 0x111518,
    text_secondary: 0x394148,
    text_muted: 0x49545d,
    text_faint: 0x5b656f,
    accent: 0xd2522a,
    accent_hover: 0xb5431f,
    on_accent: 0xffffff,
    accent_container: 0xf8e2d8,
    accent_ink: 0x832f13,
    accent_ink_strong: 0x832f13,
    status_running: 0x394148,
    status_success: 0x226345,
    status_error: 0xa0213d,
    spell_error: 0xa0213d,
    status_warning: 0x804907,
    code_text: 0x111518,
    link: 0x22577a,
    badge_fill: 0xf8e2d8,
    badge_text: 0x832f13,
    permission_fill: 0xf9ebe3,
    permission_border: 0xc17457,
    bg_composer_tray: 0xe7eaec,
    composer_frame_border: 0xb4bcc3,
    composer_focus: 0xd2522a,
    border_strong: 0xa3abb3,
    user_bubble_border: 0xb4bcc3,
    bg_sidebar_chrome: 0xe1e3e5,
    bg_sidebar_row_hover: 0xd3d8dd,
    bg_sidebar_row_selected: 0xc0c7ce,
    bg_sidebar_row_selected_hover: 0xb6bfc7,
    sidebar_running: 0x49545d,
    sidebar_running_shine: 0x202428,
    sidebar_finished: 0x226345,
    sidebar_failed: 0xa0213d,
    display_text: 0x394148,
    send_top: 0xd2522a,
    send_bottom: 0xb6421f,
    bg_title_control: 0xd5dadf,
    bg_title_control_hover: 0xc9cfd5,
    text_cursor: 0x111518,
    bg_default_button: 0x23282d,
    bg_default_button_hover: 0x333a40,
    bg_default_button_active: 0x424b53,
    text_on_default_button: 0xf8fafb,
    chart_grid: 0xd4d9dd,
    chart_axis: 0xb9c1c8,
    on_error: 0xffffff,
    on_success: 0xffffff,
    switch_knob_off: 0x505c66,
    slider_thumb: 0xffffff,
    accent_fill: 0xc14a23,
    accent_fill_hover: 0xad3d19,
    accent_fill_active: 0x963212,
};

/// Blued steel: cool gunmetal, Maple orange accent. Dark.
const STEEL: Palette = Palette {
    bg_app: 0x121a22,
    bg_sidebar: 0x0e151c,
    bg_elevated: 0x18222c,
    bg_sidebar_card: 0x131c25,
    bg_sidebar_pill: 0x233140,
    bg_input: 0x151e27,
    bg_user_bubble: 0x1e2a36,
    bg_code_block: 0x0c1218,
    bg_tool_card: 0x17212b,
    border: 0x2e3c4b,
    border_subtle: 0x212d39,
    text_primary: 0xd2dce6,
    text_sidebar: 0xb7c4d1,
    text_heading: 0xedf3f8,
    text_secondary: 0xadbbc9,
    text_muted: 0x8a9aab,
    text_faint: 0x4b5a6a,
    accent: 0xf67d57,
    accent_hover: 0xf98f6e,
    on_accent: 0x1a0e09,
    accent_container: 0x3b2621,
    accent_ink: 0xff9a78,
    accent_ink_strong: 0xff9a78,
    status_running: 0xadbbc9,
    status_success: 0x93c27a,
    status_error: 0xef8a70,
    spell_error: 0xef8a70,
    status_warning: 0xe2b666,
    code_text: 0xedf3f8,
    link: 0x9dbcdd,
    badge_fill: 0x3b2621,
    badge_text: 0xff9a78,
    permission_fill: 0x2e201c,
    permission_border: 0x8e5746,
    bg_composer_tray: 0x1a2530,
    composer_frame_border: 0x212d39,
    composer_focus: 0xf67d57,
    border_strong: 0x3d4b5a,
    user_bubble_border: 0x2e3c4b,
    bg_sidebar_chrome: 0x0e151c,
    bg_sidebar_row_hover: 0x1b2631,
    bg_sidebar_row_selected: 0x263443,
    bg_sidebar_row_selected_hover: 0x2e3e50,
    sidebar_running: 0xadbbc9,
    sidebar_running_shine: 0xf1f3f6,
    sidebar_finished: 0x93c27a,
    sidebar_failed: 0xef8a70,
    display_text: 0xadbbc9,
    send_top: 0xf67d57,
    send_bottom: 0xe5633a,
    bg_title_control: 0x263443,
    bg_title_control_hover: 0x2e3e50,
    text_cursor: 0xedf3f8,
    bg_default_button: 0xedf3f8,
    bg_default_button_hover: 0xffffff,
    bg_default_button_active: 0xd8e1ea,
    text_on_default_button: 0x121a22,
    chart_grid: 0x2a3846,
    chart_axis: 0x3a4b5e,
    on_error: 0x121a22,
    on_success: 0x121a22,
    switch_knob_off: 0xd2dce6,
    slider_thumb: 0xedf3f8,
    accent_fill: 0xf67d57,
    accent_fill_hover: 0xf98f6e,
    accent_fill_active: 0xe86c45,
};

/// Verdigris: copper left to the weather, verdigris accent. Dark, on every
/// plan.
const PATINA: Palette = Palette {
    bg_app: 0x111816,
    bg_sidebar: 0x0d1412,
    bg_elevated: 0x18221f,
    bg_sidebar_card: 0x131c19,
    bg_sidebar_pill: 0x22302b,
    bg_input: 0x151e1b,
    bg_user_bubble: 0x1e2a26,
    bg_code_block: 0x0a100e,
    bg_tool_card: 0x17201d,
    border: 0x2d3d37,
    border_subtle: 0x1f2b27,
    text_primary: 0xd3e1da,
    text_sidebar: 0xbacdc4,
    text_heading: 0xecf4f0,
    text_secondary: 0xafc3ba,
    text_muted: 0x89a298,
    text_faint: 0x4b6058,
    accent: 0x56c2a2,
    accent_hover: 0x72cfb3,
    on_accent: 0x05130e,
    accent_container: 0x15302a,
    accent_ink: 0x86d9c0,
    accent_ink_strong: 0x86d9c0,
    status_running: 0xafc3ba,
    status_success: 0x8ccb8a,
    status_error: 0xf08c72,
    spell_error: 0xf08c72,
    status_warning: 0xe3b867,
    code_text: 0xecf4f0,
    link: 0x7ccbb1,
    badge_fill: 0x15302a,
    badge_text: 0x86d9c0,
    permission_fill: 0x102420,
    permission_border: 0x2f6b5a,
    bg_composer_tray: 0x1a2521,
    composer_frame_border: 0x1f2b27,
    composer_focus: 0x56c2a2,
    border_strong: 0x3c4d47,
    user_bubble_border: 0x2d3d37,
    bg_sidebar_chrome: 0x0d1412,
    bg_sidebar_row_hover: 0x1a2522,
    bg_sidebar_row_selected: 0x24342f,
    bg_sidebar_row_selected_hover: 0x2c3f39,
    sidebar_running: 0xafc3ba,
    sidebar_running_shine: 0xf1f5f3,
    sidebar_finished: 0x8ccb8a,
    sidebar_failed: 0xf08c72,
    display_text: 0xafc3ba,
    send_top: 0x64caab,
    send_bottom: 0x3ea486,
    bg_title_control: 0x24342f,
    bg_title_control_hover: 0x2c3f39,
    text_cursor: 0xecf4f0,
    bg_default_button: 0xecf4f0,
    bg_default_button_hover: 0xffffff,
    bg_default_button_active: 0xd6e3dd,
    text_on_default_button: 0x111816,
    chart_grid: 0x2a3a34,
    chart_axis: 0x3a4f47,
    on_error: 0x111816,
    on_success: 0x111816,
    switch_knob_off: 0xd3e1da,
    slider_thumb: 0xecf4f0,
    accent_fill: 0x56c2a2,
    accent_fill_hover: 0x72cfb3,
    accent_fill_active: 0x4ab394,
};

/// Lapis enamel: a glazed blue sheet behind the sidebar, enamel keys, pale blue
/// controls, status lamps. Dark, unlocked with use.
const ENAMEL: Palette = Palette {
    bg_app: 0x111a34,
    bg_sidebar: 0x162955,
    bg_elevated: 0x1a2b50,
    bg_sidebar_card: 0x203563,
    bg_sidebar_pill: 0x294274,
    bg_input: 0x152342,
    bg_user_bubble: 0x1c3464,
    bg_code_block: 0x0c1429,
    bg_tool_card: 0x172746,
    border: 0x39558d,
    border_subtle: 0x253d6c,
    text_primary: 0xe2e9f7,
    text_sidebar: 0xd1dff8,
    text_heading: 0xf5f8ff,
    text_secondary: 0xbecfec,
    text_muted: 0xa4b9e0,
    text_faint: 0x8da2cb,
    accent: 0x78b4ef,
    accent_hover: 0xa9d8ff,
    on_accent: 0x071833,
    accent_container: 0x1c4076,
    accent_ink: 0xc2e5ff,
    accent_ink_strong: 0xc2e5ff,
    status_running: 0xbecfec,
    status_success: 0x70d7be,
    status_error: 0xff899c,
    spell_error: 0xff899c,
    status_warning: 0xffa884,
    code_text: 0xf5f8ff,
    link: 0x9dd8ff,
    badge_fill: 0x204677,
    badge_text: 0xcbeaff,
    permission_fill: 0x162f58,
    permission_border: 0x598dce,
    bg_composer_tray: 0x1a2b52,
    composer_frame_border: 0x253d6c,
    composer_focus: 0x78b4ef,
    border_strong: 0x4a659a,
    user_bubble_border: 0x39558d,
    bg_sidebar_chrome: 0x162955,
    bg_sidebar_row_hover: 0x1f396d,
    bg_sidebar_row_selected: 0x264687,
    bg_sidebar_row_selected_hover: 0x31579f,
    sidebar_running: 0xbecfec,
    sidebar_running_shine: 0xf6f9fe,
    sidebar_finished: 0x70d7be,
    sidebar_failed: 0xff899c,
    display_text: 0xbecfec,
    send_top: 0xb4deff,
    send_bottom: 0x669fe7,
    bg_title_control: 0x253f75,
    bg_title_control_hover: 0x2e508f,
    text_cursor: 0xf5f8ff,
    bg_default_button: 0xddebff,
    bg_default_button_hover: 0xf7faff,
    bg_default_button_active: 0xb9d0f6,
    text_on_default_button: 0x0e1834,
    chart_grid: 0x334977,
    chart_axis: 0x49669a,
    on_error: 0x101b37,
    on_success: 0x101b37,
    switch_knob_off: 0xe2eeff,
    slider_thumb: 0xf2f6ff,
    accent_fill: 0x92cbff,
    accent_fill_hover: 0xb5deff,
    accent_fill_active: 0x78b1f4,
};

/// Olive drab and bone: field-gear olive, a bone accent. Dark.
const OLIVE: Palette = Palette {
    bg_app: 0x181a13,
    bg_sidebar: 0x121410,
    bg_elevated: 0x20231a,
    bg_sidebar_card: 0x1b1d16,
    bg_sidebar_pill: 0x2c3024,
    bg_input: 0x1c1f17,
    bg_user_bubble: 0x282c20,
    bg_code_block: 0x0e100b,
    bg_tool_card: 0x1e2118,
    border: 0x3a3f2e,
    border_subtle: 0x272b1f,
    text_primary: 0xe1e4d5,
    text_sidebar: 0xc9cdb8,
    text_heading: 0xf3f5ea,
    text_secondary: 0xc2c7af,
    text_muted: 0x9ca287,
    text_faint: 0x555b45,
    accent: 0xe2d9bc,
    accent_hover: 0xece5ce,
    on_accent: 0x1a1c12,
    accent_container: 0x343527,
    accent_ink: 0xeae2c8,
    accent_ink_strong: 0xeae2c8,
    status_running: 0xc2c7af,
    status_success: 0xa6ce7e,
    status_error: 0xf08a72,
    spell_error: 0xf08a72,
    status_warning: 0xe2b666,
    code_text: 0xf3f5ea,
    link: 0xb9c98f,
    badge_fill: 0x343527,
    badge_text: 0xeae2c8,
    permission_fill: 0x25271c,
    permission_border: 0x6d6b50,
    bg_composer_tray: 0x21241a,
    composer_frame_border: 0x272b1f,
    composer_focus: 0xe2d9bc,
    border_strong: 0x4a4f3c,
    user_bubble_border: 0x3a3f2e,
    bg_sidebar_chrome: 0x121410,
    bg_sidebar_row_hover: 0x22261b,
    bg_sidebar_row_selected: 0x30352a,
    bg_sidebar_row_selected_hover: 0x3a4033,
    sidebar_running: 0xc2c7af,
    sidebar_running_shine: 0xf4f5f1,
    sidebar_finished: 0xa6ce7e,
    sidebar_failed: 0xf08a72,
    display_text: 0xc2c7af,
    send_top: 0xede6cc,
    send_bottom: 0xbdb28e,
    bg_title_control: 0x30352a,
    bg_title_control_hover: 0x3a4033,
    text_cursor: 0xf3f5ea,
    bg_default_button: 0xf3f5ea,
    bg_default_button_hover: 0xffffff,
    bg_default_button_active: 0xdfe2d3,
    text_on_default_button: 0x181a13,
    chart_grid: 0x323827,
    chart_axis: 0x434a37,
    on_error: 0x181a13,
    on_success: 0x181a13,
    switch_knob_off: 0xe1e4d5,
    slider_thumb: 0xf3f5ea,
    accent_fill: 0xe2d9bc,
    accent_fill_hover: 0xece5ce,
    accent_fill_active: 0xd3c9a9,
};

/// Black and gold: brushed black metal behind the sidebar, ivory reading text, gold type, gold set into your messages and the selected task, a gold coin to send. Dark, unlocked with use.
const GILDED: Palette = Palette {
    bg_app: 0x0d0b08,
    bg_sidebar: 0x12100c,
    bg_elevated: 0x1a1712,
    bg_sidebar_card: 0x17140f,
    bg_sidebar_pill: 0x26211a,
    bg_input: 0x0f0d0a,
    bg_user_bubble: 0x2a2418,
    bg_code_block: 0x0a0907,
    bg_tool_card: 0x15120e,
    border: 0x3a3222,
    border_subtle: 0x2a2418,
    text_primary: 0xf1e6cc,
    text_sidebar: 0xe9d29a,
    text_heading: 0xf6e7b8,
    text_secondary: 0xcdb37e,
    text_muted: 0xa8945f,
    text_faint: 0x6e6248,
    accent: 0xd8bc78,
    accent_hover: 0xe3ca8e,
    on_accent: 0x1a1203,
    accent_container: 0x2e2716,
    accent_ink: 0xe3ca8e,
    accent_ink_strong: 0xe3ca8e,
    status_running: 0xcdb37e,
    status_success: 0x8fcb7a,
    status_error: 0xff8a70,
    spell_error: 0xff8a70,
    status_warning: 0xf2b85c,
    code_text: 0xf6e7b8,
    link: 0xdec283,
    badge_fill: 0x2e2716,
    badge_text: 0xf1e6cc,
    permission_fill: 0x15120e,
    permission_border: 0x846a34,
    bg_composer_tray: 0x12100c,
    composer_frame_border: 0x2a2418,
    composer_focus: 0xd8bc78,
    border_strong: 0x4c422c,
    user_bubble_border: 0x5e4714,
    bg_sidebar_chrome: 0x12100c,
    bg_sidebar_row_hover: 0x1e1a14,
    bg_sidebar_row_selected: 0x1f1a12,
    bg_sidebar_row_selected_hover: 0x241f16,
    sidebar_running: 0xcdb37e,
    sidebar_running_shine: 0xfbf6eb,
    sidebar_finished: 0x8fcb7a,
    sidebar_failed: 0xff8a70,
    display_text: 0xdcc07e,
    send_top: 0xe1c68a,
    send_bottom: 0xae8a46,
    bg_title_control: 0x1a1712,
    bg_title_control_hover: 0x242019,
    text_cursor: 0xf6e7b8,
    bg_default_button: 0xc4a15a,
    bg_default_button_hover: 0xd1b06c,
    bg_default_button_active: 0xc09e58,
    text_on_default_button: 0x1a1203,
    chart_grid: 0x353022,
    chart_axis: 0x4a3f2a,
    on_error: 0x1a1203,
    on_success: 0x1a1203,
    switch_knob_off: 0xa8945f,
    slider_thumb: 0xf1e6cc,
    accent_fill: 0xc4a15a,
    accent_fill_hover: 0xd1b06c,
    accent_fill_active: 0xb2904d,
};

/// White armour plates, a yellow selection, cobalt controls and a red send
/// plate. Light, on every plan.
const MECHA: Palette = Palette {
    bg_app: 0xe9ecf0,
    bg_sidebar: 0xcdd3dc,
    bg_elevated: 0xffffff,
    bg_sidebar_card: 0xd6dbe3,
    bg_sidebar_pill: 0xdce0e7,
    bg_input: 0xffffff,
    bg_user_bubble: 0xdce4ff,
    bg_code_block: 0xeceff4,
    bg_tool_card: 0xf7f8fa,
    border: 0xcbd2dc,
    border_subtle: 0xdfe3ea,
    text_primary: 0x0e1630,
    text_sidebar: 0x1c2546,
    text_heading: 0x070d22,
    text_secondary: 0x2a3459,
    text_muted: 0x465074,
    text_faint: 0xa1a9c0,
    accent: 0x2346d1,
    accent_hover: 0x1c39ae,
    on_accent: 0xffffff,
    accent_container: 0xe0e7ff,
    accent_ink: 0x1b35a0,
    accent_ink_strong: 0x1b35a0,
    status_running: 0x2a3459,
    status_success: 0x1d44bd,
    status_error: 0xcc2119,
    spell_error: 0xcc2119,
    status_warning: 0x855400,
    code_text: 0x070d22,
    link: 0x1e3ebe,
    badge_fill: 0xffd23f,
    badge_text: 0x0e1630,
    permission_fill: 0xfff3c0,
    permission_border: 0xebb300,
    bg_composer_tray: 0xedeff3,
    composer_frame_border: 0xcbd2dc,
    composer_focus: 0x2346d1,
    border_strong: 0xb6bdcb,
    user_bubble_border: 0xb9c7f4,
    bg_sidebar_chrome: 0xcdd3dc,
    bg_sidebar_row_hover: 0xc2c9d3,
    bg_sidebar_row_selected: 0xffd23f,
    bg_sidebar_row_selected_hover: 0xffdb5e,
    sidebar_running: 0x465074,
    sidebar_running_shine: 0x0e1630,
    sidebar_finished: 0x1d44bd,
    sidebar_failed: 0xcc2119,
    display_text: 0x2a3459,
    send_top: 0xe8362c,
    send_bottom: 0xbc1f17,
    bg_title_control: 0xdfe4ec,
    bg_title_control_hover: 0xd3dae6,
    text_cursor: 0x070d22,
    bg_default_button: 0x0e1630,
    bg_default_button_hover: 0x1e2a55,
    bg_default_button_active: 0x2a3459,
    text_on_default_button: 0xffffff,
    chart_grid: 0xdce0e7,
    chart_axis: 0xbec6d3,
    on_error: 0xffffff,
    on_success: 0xffffff,
    switch_knob_off: 0x465074,
    slider_thumb: 0xffffff,
    accent_fill: 0x2346d1,
    accent_fill_hover: 0x1c39ae,
    accent_fill_active: 0x162c8a,
};

/// Dracula (draculatheme.com) as #1653 first drew it, with its own purple
/// accent.
const DRACULA: Palette = Palette {
    bg_app: 0x282a36,
    bg_sidebar: 0x21222c,
    bg_elevated: 0x343746,
    bg_sidebar_card: 0x2c2e3b,
    bg_sidebar_pill: 0x3b3e4f,
    bg_input: 0x21222c,
    bg_user_bubble: 0x44475a,
    bg_code_block: 0x191a21,
    bg_tool_card: 0x2c2e3b,
    border: 0x4d5066,
    border_subtle: 0x363949,
    text_primary: 0xeaeae4,
    text_sidebar: 0xd6d7e0,
    text_heading: 0xf8f8f2,
    text_secondary: 0xcfd1e3,
    text_muted: 0xaab0d4,
    text_faint: 0x6272a4,
    accent: 0xbd93f9,
    accent_hover: 0xcaa7fa,
    on_accent: 0x21222c,
    accent_container: 0x3e3558,
    accent_ink: 0xc9a6ff,
    accent_ink_strong: 0xc9a6ff,
    status_running: 0xcfd1e3,
    status_success: 0x50fa7b,
    status_error: 0xff5555,
    spell_error: 0xff5555,
    status_warning: 0xffb86c,
    code_text: 0xf8f8f2,
    link: 0x8be9fd,
    badge_fill: 0x3e3558,
    badge_text: 0xd6bcfc,
    permission_fill: 0x2f2b41,
    permission_border: 0x6e5c9e,
    bg_composer_tray: 0x2c2e3b,
    composer_frame_border: 0x363949,
    composer_focus: 0xbd93f9,
    border_strong: 0x5c5f78,
    user_bubble_border: 0x55586f,
    bg_sidebar_chrome: 0x21222c,
    bg_sidebar_row_hover: 0x343746,
    bg_sidebar_row_selected: 0x44475a,
    bg_sidebar_row_selected_hover: 0x4d5066,
    sidebar_running: 0xcfd1e3,
    sidebar_running_shine: 0xf7f7f9,
    sidebar_finished: 0x50fa7b,
    sidebar_failed: 0xff7b7b,
    display_text: 0xd6bcfc,
    send_top: 0xff79c6,
    send_bottom: 0xbd93f9,
    bg_title_control: 0x44475a,
    bg_title_control_hover: 0x55586f,
    text_cursor: 0xf8f8f2,
    bg_default_button: 0xf8f8f2,
    bg_default_button_hover: 0xffffff,
    bg_default_button_active: 0xe2e2dc,
    text_on_default_button: 0x21222c,
    chart_grid: 0x44475a,
    chart_axis: 0x6272a4,
    on_error: 0x21222c,
    on_success: 0x21222c,
    switch_knob_off: 0xf8f8f2,
    slider_thumb: 0xf8f8f2,
    accent_fill: 0xbd93f9,
    accent_fill_hover: 0xcaa7fa,
    accent_fill_active: 0xbd93f9,
};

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

/// `color` drawn at `alpha` over `under`, per channel, as gpui paints
/// each primitive of an element with reduced opacity.
fn over(color: u32, under: u32, alpha: f32) -> u32 {
    let channel = |shift: u32| {
        let top = f64::from((color >> shift) & 0xff);
        let bottom = f64::from((under >> shift) & 0xff);
        ((top * f64::from(alpha) + bottom * (1. - f64::from(alpha))).round() as u32) << shift
    };
    channel(16) | channel(8) | channel(0)
}

/// Translucent selection highlight in text inputs: the palette's accent at
/// a low alpha, a little stronger on light where the pale field washes it
/// out.
pub fn text_selection() -> gpui::Rgba {
    accent_alpha(if is_light() { 0x59 } else { 0x47 })
}

/// Background drawn under selected transcript text: the accent at ~40%.
pub fn transcript_selection() -> gpui::Rgba {
    accent_alpha(0x66)
}

fn accent_alpha(alpha: u8) -> gpui::Rgba {
    gpui::rgba((accent() << 8) | u32::from(alpha))
}

/// Dimming layer behind a modal or the image lightbox. One opacity for
/// every overlay, so a dialog and the lightbox darken the app equally.
pub fn scrim() -> gpui::Rgba {
    gpui::rgba(0x000000a0)
}

/// Opacity of a sign-in form while its request runs.
pub const BUSY_FORM_OPACITY: f32 = 0.7;

/// The busy submit button of a sign-in form: a neutral pill whose label
/// reads at 4.5:1 even with the form at [`BUSY_FORM_OPACITY`].
pub fn busy_button_fill() -> u32 {
    shown(|palette| busy_pair(palette).0)
}

pub fn busy_button_text() -> u32 {
    shown(|palette| busy_pair(palette).1)
}

/// Fill and label of a busy submit, shared with the contrast test.
fn busy_pair(palette: &Palette) -> (u32, u32) {
    (palette.bg_sidebar_pill, palette.text_primary)
}

/// Icons drawn over the dimming [`scrim`], such as the lightbox close
/// button: the scrim is black in every palette, so this stays light.
pub fn on_scrim() -> u32 {
    0xf7f7f9
}

/// Translucent fill for hover states and inline code over any surface.
pub fn overlay_hover() -> gpui::Hsla {
    if is_light() {
        gpui::hsla(0., 0., 0., 0.06)
    } else {
        gpui::hsla(0., 0., 1., 0.08)
    }
}

/// Translucent fill for a pressed control over any surface: one step past
/// [`overlay_hover`], so a press always reads darker (lighter on dark)
/// than the hover and the row beneath, whatever that row's own state.
pub fn overlay_press() -> gpui::Hsla {
    if is_light() {
        gpui::hsla(0., 0., 0., 0.11)
    } else {
        gpui::hsla(0., 0., 1., 0.14)
    }
}

/// Alternate-row tint in markdown tables: a whisper of the hover overlay,
/// so a long table reads row by row without stripes competing with the
/// text.
pub fn table_stripe() -> gpui::Hsla {
    if is_light() {
        gpui::hsla(0., 0., 0., 0.025)
    } else {
        gpui::hsla(0., 0., 1., 0.03)
    }
}

/// Scrollbar thumb over the transcript.
pub fn scrollbar_thumb() -> gpui::Rgba {
    if is_light() {
        gpui::rgba(0x00000033)
    } else {
        gpui::rgba(0xffffff26)
    }
}

/// Scrollbar thumb while hovered or dragged.
pub fn scrollbar_thumb_active() -> gpui::Rgba {
    if is_light() {
        gpui::rgba(0x00000059)
    } else {
        gpui::rgba(0xffffff4d)
    }
}

/// Placeholder text in inputs.
pub fn placeholder() -> gpui::Hsla {
    if is_light() {
        gpui::hsla(0., 0., 0., 0.55)
    } else {
        gpui::hsla(0., 0., 1., 0.5)
    }
}

/// Corner radii from the brand kit. `SM` is for small controls (icon
/// buttons, menu rows, chips), `MD` for popups and inputs, `LG` for cards
/// and message bubbles, `XL` for the composer and dialogs. Pills use
/// `rounded_full`.
pub const RADIUS_SM: Pixels = px(8.);
pub const RADIUS_MD: Pixels = px(12.);
pub const RADIUS_LG: Pixels = px(16.);
pub const RADIUS_XL: Pixels = px(24.);

/// The brand kit's medium spacing step (`--space-md`): horizontal padding
/// of every pill button.
pub const SPACE_MD: Pixels = px(20.);

#[cfg(test)]
mod fade_tests {
    use super::*;
    use gpui::TestAppContext;

    fn carbon() -> Preference {
        Preference::Finish(Finish::Carbon)
    }

    /// A choice made in Settings activates the new palette at once but
    /// draws the colors on screen first, easing to it over `RECOLOR`. A
    /// second choice mid-way starts from what is on screen, and the fade
    /// asks for one last frame after it ends.
    #[gpui::test]
    fn a_choice_eases_every_color_from_the_screen(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(carbon(), cx);
        });
        let enamel = Preference::Finish(Finish::Enamel);
        cx.update(|cx| transition_to(enamel, cx));
        assert_eq!(preference(), enamel);
        assert_eq!(bg_app(), CARBON.bg_app);
        assert_eq!(accent(), CARBON.accent);

        let half = start + motion::RECOLOR.duration / 2;
        motion::set_test_now(Some(half));
        let (canvas, mark) = (bg_app(), accent());
        assert!(canvas != CARBON.bg_app && canvas != ENAMEL.bg_app);
        assert!(mark != CARBON.accent && mark != ENAMEL.accent);

        let steel = Preference::Finish(Finish::Steel);
        cx.update(|cx| transition_to(steel, cx));
        assert_eq!((bg_app(), accent()), (canvas, mark), "no jump");

        motion::set_test_now(Some(half + motion::RECOLOR.duration));
        assert_eq!(bg_app(), STEEL.bg_app);
        assert_eq!(accent(), STEEL.accent);
        assert_eq!(busy_button_fill(), busy_pair(&STEEL).0);
        assert!(fading(), "one last frame at the end colors");
        assert!(!fading());
        motion::set_test_now(None);
    }

    #[gpui::test]
    fn reduced_motion_and_the_same_palette_switch_at_once(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        motion::set_test_now(Some(Instant::now()));
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            apply_preference(carbon(), cx);
            transition_to(Preference::Finish(Finish::Patina), cx);
        });
        assert_eq!(bg_app(), PATINA.bg_app);
        assert!(!fading());
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            transition_to(Preference::Finish(Finish::Patina), cx);
        });
        assert!(!fading(), "the palette on screen again changes nothing");
        assert_eq!(accent(), PATINA.accent);
        motion::set_test_now(None);
    }

    /// Back re-applies the theme just chosen while it is still fading in:
    /// the fade carries on from the screen rather than snapping to its end.
    #[gpui::test]
    fn the_same_choice_mid_fade_lets_the_fade_finish(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        let gilded = Preference::Finish(Finish::Gilded);
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(Preference::Finish(Finish::Mecha), cx);
            transition_to(gilded, cx);
        });
        motion::set_test_now(Some(start + motion::RECOLOR.duration * 3 / 8));
        let shown = || (bg_app(), material().map(|worn| worn.amount));
        let mid_way = shown();
        assert_ne!(mid_way.0, GILDED.bg_app);

        cx.update(|cx| transition_to(gilded, cx));
        assert_eq!(shown(), mid_way, "no jump to the end");
        motion::set_test_now(Some(start + motion::RECOLOR.duration / 2));
        assert_ne!(shown(), mid_way, "the fade still runs");
        motion::set_test_now(Some(start + motion::RECOLOR.duration));
        assert_eq!(shown(), (GILDED.bg_app, Some(1.)));
        motion::set_test_now(None);
    }

    /// A choice made while a material is fading starts from the material on
    /// screen: back to the one leaving, it returns from where it is; on to
    /// a third, the one arriving fades back out first. Nothing jumps, and
    /// two never show at once.
    #[gpui::test]
    fn an_interrupted_material_fade_carries_on_from_the_screen(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        let mecha = Preference::Finish(Finish::Mecha);
        let worn = || {
            material().map(|worn| {
                let name = [
                    (&MECHA_MATERIAL, "mecha"),
                    (&GILDED_MATERIAL, "gilded"),
                    (&TITANIUM_MATERIAL, "titanium"),
                ]
                .into_iter()
                .find(|(material, _)| std::ptr::eq(*material, worn.material))
                .map_or("other", |(_, name)| name);
                (name, worn.amount)
            })
        };
        // The materials seen from `from` over one fade, in steps.
        let course = |from: Instant| {
            (0..=40)
                .map(|step| {
                    motion::set_test_now(Some(from + motion::RECOLOR.duration * step / 40));
                    worn()
                })
                .collect::<Vec<_>>()
        };
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(mecha, cx);
            transition_to(Preference::Finish(Finish::Gilded), cx);
        });
        let back = start + motion::RECOLOR.duration / 8;
        motion::set_test_now(Some(back));
        let leaving = worn().expect("Mecha is still fading out");
        assert!(
            leaving.0 == "mecha" && leaving.1 > 0. && leaving.1 < 1.,
            "{leaving:?}"
        );

        cx.update(|cx| transition_to(mecha, cx));
        assert_eq!(worn(), Some(leaving), "no jump");
        let returning = course(back);
        assert!(
            returning
                .windows(2)
                .all(|pair| pair[0].unwrap().0 == "mecha"
                    && pair[1].unwrap().1 >= pair[0].unwrap().1),
            "{returning:?}"
        );
        assert_eq!(returning.last(), Some(&Some(("mecha", 1.))));

        let on = back + motion::RECOLOR.duration * 2;
        motion::set_test_now(Some(on));
        cx.update(|cx| transition_to(Preference::Finish(Finish::Gilded), cx));
        let third = on + motion::RECOLOR.duration * 3 / 4;
        motion::set_test_now(Some(third));
        let arriving = worn().expect("Gilded is fading in");
        assert!(arriving.0 == "gilded" && arriving.1 < 1., "{arriving:?}");
        cx.update(|cx| transition_to(Preference::Finish(Finish::Titanium), cx));
        assert_eq!(worn(), Some(arriving), "no jump");
        let seen: Vec<_> = course(third).into_iter().flatten().collect();
        let first_titanium = seen
            .iter()
            .position(|(name, _)| *name == "titanium")
            .expect("Titanium arrives");
        let (out, into) = seen.split_at(first_titanium);
        assert!(
            out.iter().all(|(name, _)| *name == "gilded")
                && out.windows(2).all(|pair| pair[1].1 <= pair[0].1),
            "{out:?}"
        );
        assert!(
            into.iter().all(|(name, _)| *name == "titanium")
                && into.windows(2).all(|pair| pair[1].1 >= pair[0].1),
            "{into:?}"
        );
        assert_eq!(into.last(), Some(&("titanium", 1.)));
        motion::set_test_now(None);
    }

    /// Looks without a material draw flat. A change between materials fades
    /// the old one out and then the new one in, never both at once, and
    /// settles with the new one whole; a look without one fades out alone.
    #[gpui::test]
    fn materials_fade_out_then_in(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(carbon(), cx);
        });
        assert!(material().is_none());
        assert!(relief(Part::Card).is_empty() && !sheet_worn() && groove().is_none());
        assert!(lamp(accent()).is_empty());

        let mecha = Preference::Finish(Finish::Mecha);
        cx.update(|cx| apply_preference(mecha, cx));
        let worn = material().expect("Mecha wears a material");
        assert!(std::ptr::eq(worn.material, &MECHA_MATERIAL) && worn.amount == 1.);
        assert!(!relief(Part::Composer).is_empty() && groove().is_some());

        cx.update(|cx| transition_to(Preference::Finish(Finish::Gilded), cx));
        let steps = 40;
        let mut seen = Vec::new();
        for step in 0..=steps {
            motion::set_test_now(Some(start + motion::RECOLOR.duration * step / steps));
            if let Some(worn) = material() {
                let gilded = std::ptr::eq(worn.material, &GILDED_MATERIAL);
                assert!(gilded || std::ptr::eq(worn.material, &MECHA_MATERIAL));
                seen.push((gilded, worn.amount));
            }
        }
        let first_gilded = seen
            .iter()
            .position(|(gilded, _)| *gilded)
            .expect("Gilded arrives");
        assert!(first_gilded > 0, "Mecha fades out first");
        assert!(
            seen[first_gilded..].iter().all(|(gilded, _)| *gilded),
            "then only Gilded"
        );
        let (leaving, arriving) = seen.split_at(first_gilded);
        assert!(
            leaving.windows(2).all(|pair| pair[1].1 <= pair[0].1),
            "{leaving:?}"
        );
        assert!(
            arriving.windows(2).all(|pair| pair[1].1 >= pair[0].1),
            "{arriving:?}"
        );
        motion::set_test_now(Some(start + motion::RECOLOR.duration * 2));
        assert_eq!(material().map(|worn| worn.amount), Some(1.));

        // To a look with none, the material only fades out.
        let later = start + motion::RECOLOR.duration * 2;
        cx.update(|cx| transition_to(Preference::Dark, cx));
        motion::set_test_now(Some(later + motion::RECOLOR.duration / 8));
        if let Some(worn) = material() {
            assert!(std::ptr::eq(worn.material, &GILDED_MATERIAL) && worn.amount < 1.);
        }
        motion::set_test_now(Some(later + motion::RECOLOR.duration * 2));
        assert!(material().is_none());
        motion::set_test_now(None);
    }

    /// A material's send key grows out of the round button over the whole
    /// of its fade: from the first frame it shows, its corners are tighter
    /// than the circle's, rather than staying round until its radius
    /// shrinks under half the key.
    #[gpui::test]
    fn the_send_key_changes_shape_over_the_whole_fade(cx: &mut TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| {
            cx.set_reduce_motion(false);
            apply_preference(carbon(), cx);
            transition_to(Preference::Finish(Finish::Mecha), cx);
        });
        let mut keys_seen = 0;
        for step in 0..=40 {
            motion::set_test_now(Some(start + motion::RECOLOR.duration * step / 40));
            let (
                SendShape::Key {
                    width,
                    height,
                    radius,
                },
                keys,
            ) = send_key()
            else {
                continue;
            };
            if keys.amount <= 0. {
                continue;
            }
            keys_seen += 1;
            assert!(
                radius < width.min(height) / 2.,
                "{:.2} in: radius {radius} on a {width}x{height} key draws a circle",
                keys.amount
            );
        }
        assert!(keys_seen > 1, "Mecha's key fades in over several frames");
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
            let p = id.palette();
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
}

#[cfg(test)]
mod contrast_tests {
    use super::*;

    /// Every text role must read on every resting surface in every shipped
    /// palette: 4.5:1 for body roles (WCAG AA), 3:1 for status and link
    /// colors, which carry short labels. `text_faint` is decorative and not
    /// held to a ratio. Hover fills are transient and not checked; the
    /// selected sidebar row persists, so its text is.
    #[test]
    fn text_roles_read_on_every_surface() {
        let mut failures = Vec::new();
        for id in PaletteId::ALL {
            let name = format!("{id:?}");
            let palette = id.palette();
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
            // A selected row's title, and its project line, a bulk
            // selection's included.
            for (role, color) in [
                ("text_sidebar", palette.text_sidebar),
                ("text_primary", palette.text_primary),
                ("text_secondary", palette.text_secondary),
            ] {
                let ratio = contrast(color, palette.bg_sidebar_row_selected);
                if ratio < 4.5 {
                    failures.push(format!(
                        "{name}: {role} on bg_sidebar_row_selected is {ratio:.2}:1"
                    ));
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

    /// A material's key face brings its own label colors: they read at
    /// 4.5:1 on every fill the key shows. A lamp stands out from the
    /// sidebar at 3:1 by its own color or by its bezel: the dot of a task
    /// that finished unseen is the one lit.
    #[test]
    fn material_faces_and_lamps_meet_their_floors() {
        let mut failures = Vec::new();
        for id in PaletteId::ALL {
            let Some(material) = id.material() else {
                continue;
            };
            let p = id.palette();
            if let Some(face) = material.chips.and_then(|keys| keys.face) {
                for (fill_name, fill) in [
                    ("rest", face.rest),
                    ("hover", face.hover),
                    ("pressed", face.pressed),
                ] {
                    for (label_name, label) in [("label", face.label), ("detail", face.detail)] {
                        let ratio = contrast(label, fill);
                        if ratio < 4.5 {
                            failures.push(format!(
                                "{id:?}: chip {label_name} on its {fill_name} face is {ratio:.2}:1"
                            ));
                        }
                    }
                }
            }
            if material.selection.is_some() && material.sheet.is_none() {
                failures.push(format!(
                    "{id:?}: inlays the selection without a sheet, where titles fade into it"
                ));
            }
            if let Some(lamps) = material.lamps {
                let bezel = over(
                    lamps.bezel >> 8,
                    p.bg_sidebar,
                    (lamps.bezel & 0xff) as f32 / 255.,
                );
                let rim = contrast(bezel, p.bg_sidebar);
                let own = contrast(p.sidebar_finished, p.bg_sidebar);
                if own.max(rim) < 3. {
                    failures.push(format!(
                        "{id:?}: finished lamp is {own:.2}:1, its bezel {rim:.2}:1"
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A sheet is the metal behind the sidebars, under everything in them.
    /// It is opaque, `SHEET_WIDTH` by `SHEET_HEIGHT` at its scale (2x for
    /// brushed metal, 1x for a smooth glaze, and no larger, since a sheet
    /// is the biggest asset a finish ships), and on every color it holds
    /// (read from its palette) the sidebars' text, muted text, secondary
    /// text (Settings' unselected pages) and icons meet their floors, and
    /// so does the focus ring.
    #[test]
    fn sheets_keep_sidebar_type_over_their_floors() {
        let mut failures = Vec::new();
        for id in PaletteId::ALL {
            let Some(sheet) = id.material().and_then(|material| material.sheet) else {
                continue;
            };
            let p = id.palette();
            let path = sheet.image;
            let file = format!("{}/assets/{path}", env!("CARGO_MANIFEST_DIR"));
            let png = std::fs::read(&file).unwrap_or_else(|error| panic!("{file}: {error}"));
            let image = png_palette(&png);
            if (image.width, image.height) != sheet.pixels() {
                failures.push(format!(
                    "{id:?}: {path} is {}x{}, not {:?} at {}x",
                    image.width,
                    image.height,
                    sheet.pixels(),
                    sheet.scale
                ));
            }
            let sheet = image;
            if sheet.alphas.iter().any(|&alpha| alpha < 0xff) {
                failures.push(format!("{id:?}: {path} is not opaque"));
            }
            for &color in &sheet.colors {
                for (what, fg, floor) in [
                    ("text", p.text_sidebar, 4.5),
                    ("muted text", p.text_muted, 4.5),
                    ("secondary text and icons", p.text_secondary, 4.5),
                    ("focus ring", p.accent, 3.),
                ] {
                    let ratio = contrast(fg, color);
                    if ratio < floor {
                        failures.push(format!(
                            "{id:?}: sidebar {what} on #{color:06x} is {ratio:.2}:1"
                        ));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Metal set into a surface is opaque and at least twice the size it is
    /// most often drawn at (a one-line bubble), and on every color it holds
    /// its label and detail read at 4.5:1, and its label still reads as an
    /// icon at 3:1 under a hovered or pressed control's tint. A coin for the
    /// send key is at least three times the key's size, and the arrow reads
    /// at 3:1 on every opaque color it holds.
    #[test]
    fn inlays_keep_their_labels_over_their_floors() {
        let mut failures = Vec::new();
        for id in PaletteId::ALL {
            let Some(material) = id.material() else {
                continue;
            };
            let p = id.palette();
            let read = |path: &str| {
                let file = format!("{}/assets/{path}", env!("CARGO_MANIFEST_DIR"));
                let png = std::fs::read(&file).unwrap_or_else(|error| panic!("{file}: {error}"));
                png_palette(&png)
            };
            for (surface, inlay) in [
                ("bubble", material.bubbles),
                ("selected row", material.selection),
            ] {
                let Some(inlay) = inlay else {
                    continue;
                };
                let metal = read(inlay.image);
                if metal.width < 512 || metal.height < 80 {
                    failures.push(format!(
                        "{id:?}: the {surface}'s {} is {}x{}",
                        inlay.image, metal.width, metal.height
                    ));
                }
                if metal.alphas.iter().any(|&alpha| alpha < 0xff) {
                    failures.push(format!("{id:?}: the {surface}'s metal is not opaque"));
                }
                // A fade reads text against these two alone.
                let by_light = |a: &&u32, b: &&u32| luminance(**a).total_cmp(&luminance(**b));
                let tones = (
                    metal.colors.iter().min_by(by_light).copied(),
                    metal.colors.iter().max_by(by_light).copied(),
                );
                if tones != (Some(inlay.tones.0), Some(inlay.tones.1)) {
                    failures.push(format!(
                        "{id:?}: the {surface}'s tones are {:06x?}, its metal's {tones:06x?}",
                        inlay.tones
                    ));
                }
                // WornInlay::pressed lays the tint twice as strong as hover.
                let press_alpha = ((inlay.press & 0xff) as f32 / 255. * 2.).min(1.);
                for &color in &metal.colors {
                    for (what, fg) in [("label", inlay.label), ("detail", inlay.detail)] {
                        let ratio = contrast(fg, color);
                        if ratio < 4.5 {
                            failures.push(format!(
                                "{id:?}: {surface} {what} on #{color:06x} is {ratio:.2}:1"
                            ));
                        }
                    }
                    let pressed = over(inlay.press >> 8, color, press_alpha);
                    let ratio = contrast(inlay.label, pressed);
                    if ratio < 3. {
                        failures.push(format!(
                            "{id:?}: {surface} icon on pressed #{pressed:06x} is {ratio:.2}:1"
                        ));
                    }
                }
            }
            if let Some(path) = material.coin {
                let coin = read(path);
                let size = match material.send {
                    SendShape::Key { width, height, .. } => width.max(height),
                    SendShape::Round => 32.,
                };
                if (coin.width as f32) < size * 3. || coin.width != coin.height {
                    failures.push(format!("{id:?}: {path} is {}x{}", coin.width, coin.height));
                }
                for (index, &color) in coin.colors.iter().enumerate() {
                    let opaque = coin.alphas.get(index).is_none_or(|&alpha| alpha == 0xff);
                    let ratio = contrast(p.on_accent, color);
                    if opaque && ratio < 3. {
                        failures.push(format!(
                            "{id:?}: the send arrow on #{color:06x} is {ratio:.2}:1"
                        ));
                    }
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Text on metal reads on every frame of a fade into or out of its
    /// material, and of a fade turned back part way: on every color the
    /// metal holds, laid at the opacity drawn over the surface under it, at
    /// `INLAY_FADE_FLOOR`, or as well as the palette's own text on that
    /// surface where two looks of opposite lightness pass through grey.
    /// Text that eased toward the metal's ink while the metal faded in read
    /// at about 1.4:1 three quarters of the way from Graphite to Gilded.
    #[gpui::test]
    fn inlaid_text_reads_on_every_frame_of_a_fade(cx: &mut gpui::TestAppContext) {
        let _theme = TestThemeGuard::acquire();
        let metals: std::collections::HashMap<&str, Vec<u32>> =
            [GILDED_PLATE.image, TITANIUM_STRIP.image]
                .into_iter()
                .map(|path| {
                    let file = format!("{}/assets/{path}", env!("CARGO_MANIFEST_DIR"));
                    let png =
                        std::fs::read(&file).unwrap_or_else(|error| panic!("{file}: {error}"));
                    (path, png_palette(&png).colors)
                })
                .collect();
        let preference = |id: PaletteId| match id {
            PaletteId::Dark => Preference::Dark,
            PaletteId::Light => Preference::Light,
            PaletteId::Finish(finish) => Preference::Finish(finish),
        };
        let mut failures = Vec::new();
        let mut inlays_seen = 0;
        // Every frame of one fade from `from`, each inlay on screen checked.
        let mut frames = |fade: String, from: Instant| {
            for step in 0..=24 {
                motion::set_test_now(Some(from + motion::RECOLOR.duration * step / 24));
                for part in [Inlaid::Bubble, Inlaid::Selection] {
                    let Some(worn) = inlay(part) else {
                        continue;
                    };
                    inlays_seen += 1;
                    let (under, texts) = match part {
                        Inlaid::Bubble => (
                            bg_user_bubble(),
                            vec![
                                (text_primary(), worn.label(text_primary())),
                                (text_secondary(), worn.detail(text_secondary())),
                            ],
                        ),
                        Inlaid::Selection => (
                            bg_sidebar_row_selected(),
                            vec![
                                (text_sidebar(), worn.label(text_sidebar())),
                                (text_secondary(), worn.detail(text_secondary())),
                            ],
                        ),
                    };
                    let floor = texts
                        .iter()
                        .map(|&(own, _)| contrast(own, under))
                        .fold(INLAY_FADE_FLOOR, f64::min);
                    let worst = texts
                        .iter()
                        .flat_map(|&(_, ink)| {
                            metals[worn.inlay.image]
                                .iter()
                                .map(move |&color| (ink, color))
                        })
                        .map(|(ink, color)| {
                            let ratio = contrast(ink, over(color, under, worn.amount));
                            (ratio, ink, color)
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0));
                    // A hair under, for colors between the metal's darkest
                    // and lightest that the mix rounds differently.
                    if let Some((ratio, ink, color)) = worst
                        && ratio < floor * 0.99
                    {
                        failures.push(format!(
                            "{fade}, frame {step}: {part:?} text #{ink:06x} on #{color:06x} at \
                             {:.2} over #{under:06x} is {ratio:.2}:1 (< {floor:.2}:1)",
                            worn.amount
                        ));
                    }
                }
            }
        };
        let inlaid = PaletteId::ALL.into_iter().filter(|id| {
            id.material()
                .is_some_and(|material| material.bubbles.is_some() || material.selection.is_some())
        });
        for id in inlaid {
            for other in PaletteId::ALL.into_iter().filter(|other| *other != id) {
                for (from, to) in [(other, id), (id, other)] {
                    let start = Instant::now();
                    motion::set_test_now(Some(start));
                    cx.update(|cx| {
                        cx.set_reduce_motion(false);
                        apply_preference(preference(from), cx);
                        transition_to(preference(to), cx);
                    });
                    frames(format!("{from:?} to {to:?}"), start);
                }
            }
        }
        // Turned back with the metal part way in or out, and on to another
        // inlaid look with one still fading.
        let gilded = PaletteId::Finish(Finish::Gilded);
        let titanium = PaletteId::Finish(Finish::Titanium);
        for (from, to, then, at) in [
            (PaletteId::Dark, gilded, PaletteId::Dark, 5),
            (PaletteId::Dark, gilded, PaletteId::Dark, 7),
            (gilded, PaletteId::Dark, gilded, 1),
            (gilded, PaletteId::Dark, gilded, 3),
            (gilded, titanium, gilded, 6),
            (titanium, gilded, PaletteId::Light, 7),
        ] {
            let start = Instant::now();
            motion::set_test_now(Some(start));
            cx.update(|cx| {
                cx.set_reduce_motion(false);
                apply_preference(preference(from), cx);
                transition_to(preference(to), cx);
            });
            let turn = start + motion::RECOLOR.duration * at / 8;
            motion::set_test_now(Some(turn));
            cx.update(|cx| transition_to(preference(then), cx));
            frames(format!("{from:?} to {to:?}, then {then:?} at {at}/8"), turn);
        }
        motion::set_test_now(None);
        assert!(inlays_seen > 0, "no inlay was on screen");
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// A paletted PNG's size, colors and their alphas, from its IHDR, PLTE
    /// and tRNS chunks.
    struct PngPalette {
        width: u32,
        height: u32,
        colors: Vec<u32>,
        alphas: Vec<u8>,
    }

    fn png_palette(png: &[u8]) -> PngPalette {
        assert_eq!(png.get(..8), Some(&b"\x89PNG\r\n\x1a\n"[..]), "a PNG");
        let mut sheet = PngPalette {
            width: 0,
            height: 0,
            colors: Vec::new(),
            alphas: Vec::new(),
        };
        let mut at = 8;
        while let Some(header) = png.get(at..at + 8) {
            let length = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
            let data = &png[at + 8..at + 8 + length];
            match &header[4..] {
                b"IHDR" => {
                    sheet.width = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
                    sheet.height = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
                }
                b"PLTE" => {
                    sheet.colors = data
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .map(|&[r, g, b]| u32::from_be_bytes([0, r, g, b]))
                        .collect();
                }
                b"tRNS" => sheet.alphas = data.to_vec(),
                _ => {}
            }
            at += 12 + length;
        }
        assert!(!sheet.colors.is_empty(), "a paletted PNG");
        sheet
    }

    /// The busy submit of a sign-in form is drawn inside a card at
    /// `BUSY_FORM_OPACITY`: the card over the canvas, the pill over the card
    /// and the label over the pill, each faded. Its label still reads at
    /// 4.5:1 in every palette.
    #[test]
    fn busy_sign_in_label_reads_inside_the_faded_form() {
        let mut failures = Vec::new();
        for id in PaletteId::ALL {
            let p = id.palette();
            let (fill, text) = busy_pair(p);
            let card = over(p.bg_elevated, p.bg_app, BUSY_FORM_OPACITY);
            let pill = over(fill, card, BUSY_FORM_OPACITY);
            let label = over(text, pill, BUSY_FORM_OPACITY);
            let ratio = contrast(label, pill);
            if ratio < 4.5 {
                failures.push(format!("{id:?}: busy label is {ratio:.2}:1"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Foreground and fill pairs as the app draws them. Labels hold 4.5:1;
    /// icons, marks, knobs and focus rings hold 3:1 (WCAG non-text
    /// contrast); chart rules only need to separate from their card.
    ///
    /// The stock palettes predate this check. Their known shortfalls (the
    /// coral fill under a light label, coral text on light surfaces, the pale
    /// light-theme track and running label, the near-invisible dark chart
    /// grid) are listed in
    /// `STOCK_EXEMPT` rather than changed here; every finish meets every
    /// floor.
    #[test]
    fn rendered_pairs_meet_their_floors() {
        const TEXT: f64 = 4.5;
        const MARK: f64 = 3.;
        const STOCK_EXEMPT: &[(PaletteId, &str)] = &[
            (PaletteId::Dark, "destructive button label"),
            (PaletteId::Dark, "accent button label"),
            (PaletteId::Dark, "accent button label (hover)"),
            (PaletteId::Dark, "accent button label (pressed)"),
            (PaletteId::Dark, "completed plan check"),
            (PaletteId::Dark, "recording stop square"),
            (PaletteId::Dark, "send arrow (top)"),
            (PaletteId::Dark, "checkbox mark"),
            (PaletteId::Dark, "switch knob (on)"),
            (PaletteId::Dark, "chart grid"),
            (PaletteId::Dark, "chart axis"),
            (PaletteId::Light, "destructive button label"),
            (PaletteId::Light, "accent button label"),
            (PaletteId::Light, "accent button label (hover)"),
            (PaletteId::Light, "accent button label (pressed)"),
            (PaletteId::Light, "accent ink text on bg_composer_tray"),
            (PaletteId::Light, "accent ink text on bg_sidebar_row_hover"),
            (PaletteId::Light, "accent ink text on bg_sidebar_pill"),
            (
                PaletteId::Light,
                "accent ink text on bg_sidebar_row_selected",
            ),
            (PaletteId::Light, "running label on bg_tool_card"),
            (PaletteId::Light, "running label on bg_app"),
            (PaletteId::Light, "running label on bg_elevated"),
            (PaletteId::Light, "send arrow (top)"),
            (PaletteId::Light, "checkbox mark"),
            (PaletteId::Light, "switch knob (off)"),
            (PaletteId::Light, "switch knob (on)"),
            (PaletteId::Light, "focus ring on bg_app"),
            (PaletteId::Light, "focus ring on bg_elevated"),
            (PaletteId::Light, "focus ring on bg_tool_card"),
            (PaletteId::Light, "focus ring on bg_user_bubble"),
            (PaletteId::Light, "focus ring on bg_input"),
            (PaletteId::Light, "focus ring on bg_sidebar"),
            (PaletteId::Light, "chart grid"),
            (PaletteId::Light, "chart axis"),
            (PaletteId::Light, "running dot on bg_sidebar_row_selected"),
            (PaletteId::Light, "finished dot on bg_sidebar_row_selected"),
            (
                PaletteId::Light,
                "running dot on bg_sidebar_row_selected_hover",
            ),
            (
                PaletteId::Light,
                "finished dot on bg_sidebar_row_selected_hover",
            ),
            (PaletteId::Light, "failed mark on bg_sidebar_row_selected"),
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
            let p = id.palette();
            let mut pairs: Vec<(String, u32, u32, f64)> = vec![
                // widgets::danger_button
                (
                    "destructive button label".into(),
                    p.on_error,
                    p.status_error,
                    TEXT,
                ),
                // login submit while signing in, opaque; the faded form is
                // busy_sign_in_label_reads_inside_the_faded_form
                (
                    "busy sign-in label".into(),
                    busy_pair(p).1,
                    busy_pair(p).0,
                    TEXT,
                ),
                // widgets::primary_button
                (
                    "accent button label".into(),
                    p.on_accent,
                    p.accent_fill,
                    TEXT,
                ),
                (
                    "accent button label (hover)".into(),
                    p.on_accent,
                    p.accent_fill_hover,
                    TEXT,
                ),
                // transcript plan step, composer dictation, send button
                (
                    "completed plan check".into(),
                    p.on_success,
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
                // widgets::checkbox and widgets::switch_track
                ("checkbox mark".into(), p.on_accent, p.accent, MARK),
                (
                    "switch knob (off)".into(),
                    p.switch_knob_off,
                    p.bg_sidebar_row_selected,
                    MARK,
                ),
                ("switch knob (on)".into(), p.on_accent, p.accent, MARK),
                // The effort slider's thumb sits where the fill meets the
                // track; it must stand out from at least one of them. The
                // pair listed is whichever it contrasts with more.
                if contrast(p.slider_thumb, p.send_bottom)
                    >= contrast(p.slider_thumb, p.bg_sidebar_pill)
                {
                    ("slider thumb".into(), p.slider_thumb, p.send_bottom, MARK)
                } else {
                    (
                        "slider thumb".into(),
                        p.slider_thumb,
                        p.bg_sidebar_pill,
                        MARK,
                    )
                },
                // transcript::user_bubble, flat; on metal it is
                // inlays_keep_their_labels_over_their_floors
                (
                    "your message's text".into(),
                    p.text_primary,
                    p.bg_user_bubble,
                    TEXT,
                ),
                // the Appearance preview's name over your message
                (
                    "your name on your message".into(),
                    p.text_secondary,
                    p.bg_user_bubble,
                    TEXT,
                ),
                // usage chart rules on the chart card
                ("chart grid".into(), p.chart_grid, p.bg_elevated, 1.25),
                ("chart axis".into(), p.chart_axis, p.bg_elevated, 1.5),
            ];
            // widgets::primary_button while pressed
            pairs.push((
                "accent button label (pressed)".into(),
                p.on_accent,
                p.accent_fill_active,
                TEXT,
            ));
            // Slash commands (panel, highlighted and selected rows), status
            // badges such as Updating (pill), the composer's Full access chip
            // (on the tray, the pill when open or hovered, the selected fill
            // pressed) and its menu row, the Manage integrations and update
            // menu rows (row hover), and the attach drop hint. All predate
            // the finishes; Cloud's shortfalls among them are exempt above.
            for (surface, fill) in [
                ("bg_input", p.bg_input),
                ("bg_composer_tray", p.bg_composer_tray),
                ("bg_elevated", p.bg_elevated),
                ("bg_sidebar_row_hover", p.bg_sidebar_row_hover),
                ("bg_sidebar_pill", p.bg_sidebar_pill),
                ("bg_sidebar_row_selected", p.bg_sidebar_row_selected),
            ] {
                pairs.push((
                    format!("accent ink text on {surface}"),
                    p.accent_ink,
                    fill,
                    TEXT,
                ));
            }
            for (surface, fill) in [
                ("bg_tool_card", p.bg_tool_card),
                ("bg_app", p.bg_app),
                ("bg_elevated", p.bg_elevated),
            ] {
                // tool status label
                pairs.push((
                    format!("running label on {surface}"),
                    p.status_running,
                    fill,
                    TEXT,
                ));
            }
            for (surface, fill) in [
                ("bg_app", p.bg_app),
                ("bg_elevated", p.bg_elevated),
                ("bg_tool_card", p.bg_tool_card),
                ("bg_user_bubble", p.bg_user_bubble),
                ("bg_input", p.bg_input),
                ("bg_sidebar", p.bg_sidebar),
            ] {
                // widgets::focus_ring and the composer's focus border
                pairs.push((format!("focus ring on {surface}"), p.accent, fill, MARK));
            }
            for (surface, fill) in [
                ("bg_sidebar", p.bg_sidebar),
                ("bg_sidebar_row_selected", p.bg_sidebar_row_selected),
            ] {
                // sidebar::activity_indicator's dots
                pairs.push((
                    format!("running dot on {surface}"),
                    p.sidebar_running,
                    fill,
                    MARK,
                ));
                pairs.push((
                    format!("finished dot on {surface}"),
                    p.sidebar_finished,
                    fill,
                    MARK,
                ));
            }
            // The other marks on a row, a bulk selection's included, and
            // every mark while a selected row is hovered.
            for (surface, fill) in [
                ("bg_sidebar", p.bg_sidebar),
                ("bg_sidebar_row_selected", p.bg_sidebar_row_selected),
                (
                    "bg_sidebar_row_selected_hover",
                    p.bg_sidebar_row_selected_hover,
                ),
            ] {
                pairs.push((
                    format!("failed mark on {surface}"),
                    p.sidebar_failed,
                    fill,
                    MARK,
                ));
                pairs.push((
                    format!("needs-you mark on {surface}"),
                    p.status_warning,
                    fill,
                    MARK,
                ));
            }
            for (label, fg) in [
                ("running dot", p.sidebar_running),
                ("finished dot", p.sidebar_finished),
            ] {
                pairs.push((
                    format!("{label} on bg_sidebar_row_selected_hover"),
                    fg,
                    p.bg_sidebar_row_selected_hover,
                    MARK,
                ));
            }
            // A selected row's project line brightens to the title's ink
            // while the row is hovered or holds its menu open
            // (sidebar::selected_detail_on_hover).
            pairs.push((
                "selected project line (hover)".into(),
                p.text_sidebar,
                p.bg_sidebar_row_selected_hover,
                TEXT,
            ));
            // A menu row's note, on the menu, the hovered row and, pressed,
            // in secondary text on the pressed fill; the current item's
            // check on all three.
            pairs.push(("menu note".into(), p.text_muted, p.bg_elevated, TEXT));
            pairs.push((
                "menu note on bg_sidebar_row_hover".into(),
                p.text_muted,
                p.bg_sidebar_row_hover,
                TEXT,
            ));
            pairs.push((
                "menu note (pressed)".into(),
                p.text_secondary,
                p.bg_sidebar_row_selected,
                TEXT,
            ));
            for (surface, fill) in [
                ("bg_elevated", p.bg_elevated),
                ("bg_sidebar_row_hover", p.bg_sidebar_row_hover),
                ("bg_sidebar_row_selected", p.bg_sidebar_row_selected),
            ] {
                pairs.push((
                    format!("menu check on {surface}"),
                    p.accent_ink_strong,
                    fill,
                    MARK,
                ));
            }
            // The model chip's effort word: muted, or at the top level
            // `accent_ink_strong`, on the composer box, its tray and the
            // pill the chip takes hovered or open; pressed, the chip draws
            // it in secondary text on the selected fill. A raised chip with
            // no face of its own (Gilded) takes the selected fill hovered.
            // Chips with a face draw its detail, held to its floors in
            // material_faces_and_lamps_meet_their_floors.
            let faceless_keys = id
                .material()
                .and_then(|material| material.chips)
                .is_some_and(|keys| keys.face.is_none());
            for (surface, fill) in [
                ("bg_input", p.bg_input),
                ("bg_composer_tray", p.bg_composer_tray),
                ("bg_sidebar_pill", p.bg_sidebar_pill),
            ]
            .into_iter()
            .chain(faceless_keys.then_some(("bg_sidebar_row_selected", p.bg_sidebar_row_selected)))
            {
                pairs.push((
                    format!("model chip effort on {surface}"),
                    p.text_muted,
                    fill,
                    TEXT,
                ));
                pairs.push((
                    format!("model chip top effort on {surface}"),
                    p.accent_ink_strong,
                    fill,
                    TEXT,
                ));
            }
            pairs.push((
                "model chip effort (pressed)".into(),
                p.text_secondary,
                p.bg_sidebar_row_selected,
                TEXT,
            ));
            // The Theme grid's rings around a selected or focused tile on
            // the card, and an earned finish's meter fill on its track:
            // new controls, so `accent_ink`, where the bare accent falls to
            // 2.1:1 and 1.7:1 on Cloud.
            pairs.push(("theme tile ring".into(), p.accent_ink, p.bg_elevated, MARK));
            pairs.push((
                "earned meter fill".into(),
                p.accent_ink,
                p.bg_sidebar_pill,
                MARK,
            ));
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
