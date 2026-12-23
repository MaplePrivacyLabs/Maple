//! Inside the Theme row: the current theme with Change beside it, which
//! unfolds the current lineup as one radio group, four to a
//! row, with what the account holds and how to get the rest. This module
//! reads the plan and the credits the account has used, and never grants
//! anything on its own.
//!
//! Choices move: the app's colors ease to the new palette
//! ([`theme::transition_to`]), the selection ring fades from one tile to the
//! next, and how to get a locked theme unfolds in place and stays until it
//! is put away (`choose_finish` lists how), then folds away again.

use std::rc::Rc;

use gpui::{BoxShadow, Pixels, SharedString};

use super::*;
use crate::billing::{PlanReading, PlanTier, UsageQuery, UsageSummary, format_count};
use crate::ui::i18n::{tr, tr_args};
use crate::ui::motion;
use crate::ui::theme::{ActiveTheme as _, Preference};

/// The picker always has three rows and twelve focus handles. Only the
/// menu changes with the calendar; both IDs remain valid saved themes.
pub(super) type Tiles = [Preference; 12];
pub(super) const TILES: Tiles = {
    use Preference::*;
    [
        System, Light, Dark, Mecha, Carbon, Titanium, Dracula, Patina, Steel, Olive, Enamel, Gilded,
    ]
};
pub(super) const HOLIDAY_TILES: Tiles = {
    use Preference::*;
    [
        System, Christmas, Light, Dark, Mecha, Carbon, Dracula, Patina, Steel, Olive, Enamel,
        Gilded,
    ]
};

pub(super) fn tiles_for(day: chrono::NaiveDate) -> &'static Tiles {
    use chrono::Datelike as _;
    match day.month() {
        12 => &HOLIDAY_TILES,
        1 if day.day() <= 6 => &HOLIDAY_TILES,
        _ => &TILES,
    }
}
const COLUMNS: usize = 4;

/// [`SettingsScreen::theme_focused`]'s slot for Upgrade; a tile's slot is
/// its position.
const UPGRADE_SLOT: usize = TILES.len();
/// Change takes the first tab stop after the sidebar filter (0); the grid's
/// one stop follows it, then Upgrade.
pub(super) const CHANGE_TAB_INDEX: isize = 1;
pub(super) const FIRST_TAB_INDEX: isize = 2;
/// The current theme's swatch beside Change, 8:5 like a tile.
const SWATCH_WIDTH: f32 = 56.;
const SWATCH_RADIUS: f32 = 7.;

/// Space between the tiles of a row, and between rows.
const TILE_GAP: f32 = 12.;
const ROW_GAP: f32 = 14.;
/// A thumbnail is as wide as its column, 8:5, with these corners.
const THUMB_RATIO: f32 = 1.6;
const THUMB_RADIUS: f32 = 10.;
/// What [`tile_ring`] adds around a tile on each side: its 2 px gap and
/// 2 px line.
const RING: f32 = 4.;
/// The least a tile's name keeps when its requirement crowds it: a few
/// letters and the ellipsis.
pub(super) const NAME_MIN: Pixels = px(32.);
/// How strongly the ring shows under the pointer, or while a locked
/// tile's details are open.
const HOVER_RING: f32 = 0.55;

/// The usage range asked for. Its months reach back as far as billing
/// keeps them, whatever the range, so the shortest range is enough.
const USAGE_RANGE: &str = "last_30_days";

/// Who can wear a look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Access {
    /// Every plan.
    Everyone,
    /// Max and above.
    Max,
    /// Earned once the account has used `usd` worth of credits.
    CreditsUsed { usd: u32 },
}

pub(super) const fn access(preference: Preference) -> Access {
    match preference {
        Preference::Steel | Preference::Olive => Access::Max,
        Preference::Enamel => Access::CreditsUsed { usd: 10_000 },
        Preference::Gilded => Access::CreditsUsed { usd: 21_000 },
        _ => Access::Everyone,
    }
}

/// The material a tile's miniature window floats on. Auto draws Cloud's
/// and Graphite's halves side by side.
fn wall(preference: Preference) -> &'static str {
    match preference {
        Preference::Light => "themes/cloud.png",
        Preference::System | Preference::Dark => "themes/graphite.png",
        Preference::Mecha => "themes/mecha.png",
        Preference::Carbon => "themes/carbon.png",
        Preference::Titanium => "themes/titanium.png",
        Preference::Christmas => "themes/christmas.png",
        Preference::Dracula => "themes/dracula.png",
        Preference::Patina => "themes/patina.png",
        Preference::Steel => "themes/steel.png",
        Preference::Olive => "themes/olive.png",
        Preference::Enamel => "themes/enamel.png",
        Preference::Gilded => "themes/gilded.png",
    }
}

/// What the account holds toward the locked looks. `None` is still
/// loading, or in an override, left to the account.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Holdings {
    pub(super) tier: Option<PlanTier>,
    /// Credits the account has used, across every Maple app and API key.
    pub(super) credits_used: Option<f64>,
    /// Billing's credits per US dollar, which turns an earned theme's
    /// dollar goal into credits.
    pub(super) credits_per_usd: Option<f64>,
}

impl Holdings {
    /// The credits an earned theme takes, once billing's rate is known.
    pub(super) fn goal(&self, preference: Preference) -> Option<f64> {
        match access(preference) {
            Access::CreditsUsed { usd } => self.credits_per_usd.map(|rate| f64::from(usd) * rate),
            Access::Everyone | Access::Max => None,
        }
    }

    pub(super) fn holds(&self, preference: Preference) -> bool {
        match access(preference) {
            Access::Everyone => true,
            Access::Max => self.tier.is_some_and(|tier| tier >= PlanTier::Max),
            Access::CreditsUsed { .. } => self
                .credits_used
                .zip(self.goal(preference))
                .is_some_and(|(used, goal)| used >= goal),
        }
    }

    /// Whether the answer for this look has arrived. Locks stay hidden
    /// until it has, so a tile never flashes a lock while billing loads.
    pub(super) fn known(&self, preference: Preference) -> bool {
        match access(preference) {
            Access::Everyone => true,
            Access::Max => self.tier.is_some(),
            Access::CreditsUsed { .. } => {
                self.credits_used.is_some() && self.credits_per_usd.is_some()
            }
        }
    }

    /// Fields set in `over` win.
    fn with(self, over: Self) -> Self {
        Self {
            tier: over.tier.or(self.tier),
            credits_used: over.credits_used.or(self.credits_used),
            credits_per_usd: over.credits_per_usd.or(self.credits_per_usd),
        }
    }
}

/// The look to wear for a saved choice: a Max look the account is known
/// not to hold gives way to Auto. The choice stays saved, so it comes back
/// with the plan; an unknown plan keeps it. A saved earned look is never
/// taken back, even when the credits billing sums over its months fall
/// below the goal.
pub(crate) fn wearable(saved: Preference, tier: Option<PlanTier>) -> Preference {
    if access(saved) != Access::Max {
        return saved;
    }
    let holdings = Holdings {
        tier,
        ..Holdings::default()
    };
    if holdings.known(saved) && !holdings.holds(saved) {
        Preference::System
    } else {
        saved
    }
}

/// Debug builds (never tests, never release) wear the look
/// `MAPLE_DEBUG_THEME` names by its saved ID (`mecha`, `gilded`, ...)
/// without saving it, so a QA launch can capture any look. Plan readings
/// leave it on; choosing a look in Settings goes back to the saved one.
pub(crate) fn debug_look() -> Option<Preference> {
    if cfg!(debug_assertions)
        && !cfg!(test)
        && let Ok(id) = std::env::var("MAPLE_DEBUG_THEME")
    {
        return Some(Preference::parse(id.trim()));
    }
    None
}

/// Debug builds (never tests) open the Theme grid with Settings when
/// `MAPLE_DEBUG_OPEN_SETTINGS` is `themes`, so a QA launch can capture it
/// without any input.
pub(super) fn debug_grid_open() -> bool {
    cfg!(debug_assertions)
        && !cfg!(test)
        && std::env::var("MAPLE_DEBUG_OPEN_SETTINGS").is_ok_and(|name| name.trim() == "themes")
}

/// Debug builds read `MAPLE_DEBUG_FINISHES` (for example
/// `plan=free,credits=720000`) so locked and earned states can be seen on
/// any account. Release builds ignore it.
pub(super) fn debug_override() -> Holdings {
    if cfg!(debug_assertions)
        && !cfg!(test)
        && let Ok(raw) = std::env::var("MAPLE_DEBUG_FINISHES")
    {
        return parse_override(&raw);
    }
    Holdings::default()
}

fn parse_override(raw: &str) -> Holdings {
    let mut holdings = Holdings::default();
    for part in raw.split(',') {
        let Some((key, value)) = part.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "plan" => {
                holdings.tier = match value {
                    "free" => Some(PlanTier::Free),
                    "pro" => Some(PlanTier::Pro),
                    "max" => Some(PlanTier::Max),
                    "team" => Some(PlanTier::Team),
                    _ => None,
                }
            }
            "credits" => {
                holdings.credits_used = value
                    .parse::<f64>()
                    .ok()
                    .filter(|credits| credits.is_finite() && *credits >= 0.)
            }
            _ => {}
        }
    }
    holdings
}

/// Credits the account has used over the history billing keeps: every
/// month's credits from every Maple app and API key, plan and Extra credits
/// alike, as the Usage page adds its months up.
pub(super) fn credits_used(summary: &UsageSummary) -> f64 {
    summary
        .months
        .iter()
        .map(|row| row.counts.credits)
        .filter(|credits| credits.is_finite())
        .sum::<f64>()
        .max(0.)
}

/// Billing's credits per dollar, when it is a rate a goal can use.
pub(super) fn usable_rate(rate: f64) -> Option<f64> {
    (rate.is_finite() && rate > 0.).then_some(rate)
}

/// Credits as Settings shows them: whole and grouped, as in 1,000,000.
fn format_credits(credits: f64) -> String {
    format_count(credits.max(0.).floor() as i64)
}

/// A locked plan look is previewed when it is chosen. Earned looks are
/// never tried on, and a look on every plan is never locked.
fn can_preview(preference: Preference) -> bool {
    access(preference) == Access::Max
}

/// Whether the Theme grid, and a locked look's details under it, are still
/// on screen, so neither is built while folded away.
#[derive(Default)]
pub(super) struct Folds {
    pub(super) grid: motion::Presence,
    pub(super) details: motion::Presence,
}

/// Text a screen reader reads while `live`. While what holds it folds
/// away it is only drawn: nothing there is left to use.
pub(super) fn spoken(live: bool, id: &'static str, text: SharedString) -> gpui::Text {
    if live {
        gpui::Text::new(id.into(), text)
    } else {
        gpui::Text::new_inaccessible(text)
    }
}

/// The Theme grid's radio group, a radio group only while it is open.
pub(super) fn radio_group(live: bool) -> gpui::Stateful<Div> {
    div().id("setting-value-appearance").when(live, |group| {
        group
            .role(gpui::Role::RadioGroup)
            .aria_label(tr("settings-appearance"))
    })
}

/// Grid arrows: Left and Right step through the tiles in reading order,
/// Up and Down move a row within the column, all wrapping, and Home and End
/// go to the first and last tile. Other keys and modified arrows return
/// `None`.
fn grid_arrow_target(position: usize, event: &gpui::KeyDownEvent) -> Option<usize> {
    if event.keystroke.modifiers.modified() {
        return None;
    }
    grid_step(position, event.keystroke.key.as_str())
}

fn grid_step(position: usize, key: &str) -> Option<usize> {
    let count = TILES.len();
    match key {
        "left" => Some((position + count - 1) % count),
        "right" => Some((position + 1) % count),
        "up" => Some((position + count - COLUMNS) % count),
        "down" => Some((position + COLUMNS) % count),
        "home" => Some(0),
        "end" => Some(count - 1),
        _ => None,
    }
}

/// What a locked look takes, as short as a tile's footer: the plan, or
/// the credits to use (10M, 21M), once billing's rate gives the goal.
fn requirement(preference: Preference, earned: &EarnedFigures) -> Option<SharedString> {
    match access(preference) {
        Access::Everyone => None,
        Access::Max => Some(tr("settings-theme-needs-max")),
        Access::CreditsUsed { .. } => earned.of(preference).map(|copy| copy.requirement.clone()),
    }
}

/// What the earned looks show, worked out when the credits used or
/// billing's rate move (and dropped with the language), never per frame:
/// each one's requirement and how to earn it, its meter, and the width the
/// longest meter's figures take.
pub(super) struct EarnedFigures {
    /// The credits used and the rate, as bits, these were worked out from.
    from: (Option<u64>, Option<u64>),
    looks: Vec<(Preference, EarnedCopy)>,
    /// The longest "used / goal" among the earned looks, in the monospaced
    /// face it is set in. One width for all of them keeps the bar beside
    /// the figures from shifting when another earned look takes the
    /// details over.
    width: Pixels,
}

struct EarnedCopy {
    /// "10M credits", for its tile's footer.
    requirement: SharedString,
    /// "Unlocks after 10,000,000 credits used.", for its details.
    access: SharedString,
    /// Once the credits used are known.
    meter: Option<Meter>,
}

/// An earned look's meter as it settles.
struct Meter {
    /// The share of the goal used.
    share: f32,
    /// The goal in thousands, which the figures count toward.
    thousands: f32,
    /// What the goal counts by on its way: its third significant digit,
    /// so the digits below hold still instead of churning.
    step: f64,
    /// "312,480 / ", which holds still while the goal counts.
    used: SharedString,
    /// "312,480 / 10,000,000", once the goal has counted in.
    figures: SharedString,
    /// "312,480 of 10,000,000 credits used", for a screen reader.
    value: SharedString,
}

/// The size the meter's figures are set at.
const FIGURES: Pixels = px(11.5);

fn reading(holdings: &Holdings) -> (Option<u64>, Option<u64>) {
    (
        holdings.credits_used.map(f64::to_bits),
        holdings.credits_per_usd.map(f64::to_bits),
    )
}

impl EarnedFigures {
    fn new(holdings: &Holdings, cx: &App) -> Self {
        let looks: Vec<_> = TILES
            .into_iter()
            .filter_map(|preference| {
                let goal = holdings.goal(preference)?;
                let copy = EarnedCopy {
                    requirement: tr_args(
                        "settings-credits-balance",
                        [("credits", super::usage::fmt_compact(goal).into())],
                    ),
                    access: tr_args(
                        "settings-finish-access-credits",
                        [("goal", format_credits(goal).into())],
                    ),
                    meter: holdings.credits_used.map(|used| Meter::new(used, goal)),
                };
                Some((preference, copy))
            })
            .collect();
        let longest = looks
            .iter()
            .filter_map(|(_, copy)| copy.meter.as_ref())
            .map(|meter| meter.figures.len())
            .max()
            .unwrap_or(0);
        let text_system = cx.text_system();
        let font = text_system.resolve_font(&gpui::font(crate::assets::FONT_MONO));
        let advance = text_system
            .advance(font, FIGURES, '0')
            .map_or(FIGURES * 0.6, |size| size.width);
        Self {
            from: reading(holdings),
            looks,
            // A pixel to spare, so rounding never pushes the last figure over.
            width: advance * longest as f32 + px(1.),
        }
    }

    fn of(&self, preference: Preference) -> Option<&EarnedCopy> {
        self.looks
            .iter()
            .find(|(earned, _)| *earned == preference)
            .map(|(_, copy)| copy)
    }
}

impl Meter {
    fn new(used: f64, goal: f64) -> Self {
        let share = if goal > 0. {
            (used / goal).clamp(0., 1.) as f32
        } else {
            0.
        };
        let goal_text = format_credits(goal);
        let used = format_credits(used.min(goal));
        let digits = goal_text.bytes().filter(u8::is_ascii_digit).count();
        Self {
            share,
            thousands: (goal / 1_000.) as f32,
            step: 10_f64.powi(digits.saturating_sub(3) as i32),
            value: tr_args(
                "settings-finish-progress",
                [
                    ("used", used.clone().into()),
                    ("goal", goal_text.clone().into()),
                ],
            ),
            figures: format!("{used} / {goal_text}").into(),
            used: format!("{used} / ").into(),
        }
    }
}

/// A look's material, rounded, with a hairline that reads on any card.
fn material(preference: Preference, size: f32, radius: f32) -> Div {
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .child(
            gpui::img(wall(preference))
                .size(px(size))
                .object_fit(gpui::ObjectFit::Cover)
                .rounded(px(radius)),
        )
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .size(px(size))
                .rounded(px(radius))
                .border_1()
                .border_color(gpui::rgba(0x7f7f7f47)),
        )
}

/// The current theme's material, as on its tile, small enough to sit
/// beside its name. Auto shows Cloud's and Graphite's halves.
fn theme_swatch(preference: Preference) -> Div {
    // Each image rounds its own corners: a box's clip is square, so the
    // image would otherwise show square corners inside the hairline. Auto's
    // dark half is the whole image shifted under a clip, so its rounded
    // right corners land on the swatch's.
    let image = |path: &'static str| {
        gpui::img(path)
            .absolute()
            .top_0()
            .left_0()
            .w(px(SWATCH_WIDTH))
            .h_full()
            .rounded(px(SWATCH_RADIUS))
            .object_fit(gpui::ObjectFit::Cover)
    };
    let walls = match preference {
        Preference::System => div()
            .absolute()
            .inset_0()
            .child(image(wall(Preference::Light)))
            .child(
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .left(px(SWATCH_WIDTH / 2.))
                    .w(px(SWATCH_WIDTH / 2.))
                    .overflow_hidden()
                    .child(image(wall(Preference::Dark)).left(px(-SWATCH_WIDTH / 2.))),
            ),
        _ => div().absolute().inset_0().child(image(wall(preference))),
    };
    div()
        .relative()
        .flex_none()
        .w(px(SWATCH_WIDTH))
        .h(px(SWATCH_WIDTH / THUMB_RATIO))
        .rounded(px(SWATCH_RADIUS))
        .overflow_hidden()
        .child(walls)
        .child(
            div()
                .absolute()
                .inset_0()
                .rounded(px(SWATCH_RADIUS))
                .border_1()
                .border_color(gpui::rgba(0x7f7f7f4d)),
        )
}

/// The ring around a tile: a 2 px line with a 2 px gap that keeps its
/// space when off, so choosing never shifts the row. The accent ring fades
/// onto the chosen tile as it fades off the one it left; a quieter ring
/// eases in under the pointer. Its ids are the tile's own children.
fn tile_ring(selected: bool, hovered: bool, inner_radius: f32) -> Div {
    let radius = inner_radius + RING;
    let line = move |color: fn() -> u32| {
        move |shown: f32| {
            div()
                .absolute()
                .inset_0()
                .rounded(px(radius))
                .border_2()
                .border_color(motion::mix(
                    gpui::transparent_black(),
                    gpui::rgb(color()).into(),
                    shown,
                ))
                .into_any_element()
        }
    };
    div()
        .relative()
        .flex_none()
        .p(px(RING))
        .rounded(px(radius))
        .child(motion::animated(
            "hover-ring",
            if hovered && !selected { HOVER_RING } else { 0. },
            motion::HOVER,
            line(theme::text_muted),
        ))
        // The accent's ink, not the accent: on Cloud the accent is about 2:1
        // against the card, the ink 4.5:1.
        .child(motion::animated(
            "ring",
            if selected { 1. } else { 0. },
            motion::TOGGLE,
            line(theme::accent_ink),
        ))
}

/// A tile's keyboard focus ring: the card's fill inside, so the footer never
/// sits on the ring's color, and the accent's ink around it like the
/// selected ring, so it holds 3:1 on the card in every look.
fn tile_focus_ring(style: gpui::StyleRefinement) -> gpui::StyleRefinement {
    let ink: gpui::Hsla = gpui::rgb(theme::accent_ink()).into();
    style.bg(gpui::rgb(theme::bg_elevated())).shadow(vec![
        BoxShadow::new(px(0.), px(0.), ink).spread_radius(px(2.)),
    ])
}

/// A tile's preview: the look's material with its miniature window floating
/// on it, and for an earned look still out of reach, the credits used
/// toward it as a bar under the window. Auto shows Cloud and Graphite side
/// by side.
fn theme_thumb(preference: Preference, progress: Option<f32>) -> Div {
    let frame = div()
        .relative()
        .w_full()
        .aspect_ratio(THUMB_RATIO)
        .rounded(px(THUMB_RADIUS));
    let hairline = div()
        .absolute()
        .inset_0()
        .rounded(px(THUMB_RADIUS))
        .border_1()
        .border_color(gpui::rgba(0x7f7f7f4d));
    let scene = |look: Preference, slug: &'static str| {
        div()
            .absolute()
            .inset_0()
            .child(
                gpui::img(wall(look))
                    .absolute()
                    .inset_0()
                    .size_full()
                    .rounded(px(THUMB_RADIUS))
                    .object_fit(gpui::ObjectFit::Cover),
            )
            .children(
                look.fixed_palette()
                    .map(|id| mini_window(theme::palette_for(id), slug)),
            )
    };
    let slug = preference.as_str();
    match preference {
        Preference::System => {
            // Each half draws the whole thumbnail and shows its side of it.
            // The send key shows on Graphite's side, so its window answers
            // for Auto's.
            let half = |right: bool, look: Preference| {
                let slug = if right { slug } else { "system-light" };
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .w(gpui::relative(0.5))
                    .left(gpui::relative(if right { 0.5 } else { 0. }))
                    .overflow_hidden()
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .h_full()
                            .w(gpui::relative(2.))
                            .left(gpui::relative(if right { -1. } else { 0. }))
                            .child(scene(look, slug)),
                    )
            };
            frame
                .child(half(false, Preference::Light))
                .child(half(true, Preference::Dark))
                .child(hairline)
        }
        _ => frame
            .child(scene(preference, slug))
            .children(
                progress
                    .zip(preference.fixed_palette())
                    .map(|(fraction, id)| {
                        progress_line(slug, fraction, theme::palette_for(id).colors.send_top)
                    }),
            )
            .child(hairline),
    }
}

/// A miniature Maple window in a look's own colors: a sidebar with the
/// window controls and a selected row, a message, a tool card and the
/// composer with its send button. The composer keeps its place at the
/// bottom; on a small tile the transcript above it gives up its last lines.
fn mini_window(look: &'static theme::Theme, slug: &'static str) -> Div {
    const RADIUS: f32 = 6.;
    let colors = &look.colors;
    let faint = colors.text_faint;
    let line = move |width: f32| {
        div()
            .flex_none()
            .h(px(3.))
            .w(gpui::relative(width))
            .rounded(px(2.))
            .bg(gpui::rgb(faint))
            .opacity(0.8)
    };
    let control = |color: u32| div().size(px(4.)).rounded_full().bg(gpui::rgb(color));
    let shadow = if look.is_light() {
        vec![
            BoxShadow::new(px(0.), px(0.), gpui::hsla(0., 0., 0., 0.16)).spread_radius(px(0.5)),
            BoxShadow::new(px(0.), px(7.), gpui::hsla(0.11, 0.6, 0.1, 0.2)).blur_radius(px(16.)),
            BoxShadow::new(px(0.), px(1.), gpui::hsla(0., 0., 0., 0.1)).blur_radius(px(3.)),
        ]
    } else {
        vec![
            BoxShadow::new(px(0.), px(0.), gpui::hsla(0., 0., 1., 0.13)).spread_radius(px(0.5)),
            BoxShadow::new(px(0.), px(7.), gpui::hsla(0., 0., 0., 0.45)).blur_radius(px(16.)),
            BoxShadow::new(px(0.), px(1.), gpui::hsla(0., 0., 0., 0.3)).blur_radius(px(3.)),
        ]
    };
    div()
        .debug_selector(move || format!("setting-theme-window-{slug}"))
        .absolute()
        .left(gpui::relative(0.09))
        .right(gpui::relative(0.09))
        .top(gpui::relative(0.12))
        .bottom(gpui::relative(0.12))
        .flex()
        .rounded(px(RADIUS))
        .shadow(shadow)
        .child(
            div()
                .w(gpui::relative(0.28))
                .h_full()
                .flex_none()
                .overflow_hidden()
                .rounded_l(px(RADIUS))
                .bg(gpui::rgb(colors.bg_sidebar))
                .flex()
                .flex_col()
                .gap(px(5.))
                .px(px(6.))
                .pt(px(6.))
                .pb(px(8.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .gap(px(2.5))
                        .mb(px(2.))
                        .child(control(0xec6765))
                        .child(control(0xf2ca44))
                        .child(control(0x65c466)),
                )
                .child(
                    div()
                        .flex_none()
                        .h(px(8.))
                        .w_full()
                        .rounded(px(3.))
                        .bg(gpui::rgb(colors.bg_sidebar_row_selected)),
                )
                .child(line(0.8))
                .child(line(0.58))
                .child(line(0.7)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .h_full()
                .overflow_hidden()
                .rounded_r(px(RADIUS))
                .bg(gpui::rgb(colors.bg_app))
                .flex()
                .flex_col()
                .gap(px(5.))
                .px(px(9.))
                .pt(px(9.))
                .pb(px(7.))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .overflow_hidden()
                        .flex()
                        .flex_col()
                        .gap(px(5.))
                        .child(
                            div().flex().flex_none().justify_end().child(
                                div()
                                    .w(gpui::relative(0.46))
                                    .h(px(10.))
                                    .rounded(px(4.))
                                    .bg(gpui::rgb(colors.bg_user_bubble))
                                    .border_1()
                                    .border_color(gpui::rgb(colors.user_bubble_border)),
                            ),
                        )
                        .child(line(0.88))
                        .child(line(0.64))
                        .child(
                            div()
                                .flex_none()
                                .h(px(10.))
                                .w_full()
                                .rounded(px(3.))
                                .bg(gpui::rgb(colors.bg_tool_card))
                                .border_1()
                                .border_color(gpui::rgb(colors.border)),
                        )
                        .child(line(0.76)),
                )
                .child(
                    div()
                        .flex_none()
                        .h(px(16.))
                        .w_full()
                        .rounded(px(5.))
                        .bg(gpui::rgb(colors.bg_input))
                        .border_1()
                        .border_color(gpui::rgb(colors.border))
                        .flex()
                        .items_center()
                        .pl(px(6.))
                        .pr(px(3.))
                        .child(
                            div()
                                .w(gpui::relative(0.34))
                                .h(px(3.))
                                .rounded(px(2.))
                                .bg(gpui::rgb(faint))
                                .opacity(0.75),
                        )
                        .child(
                            div()
                                .debug_selector(move || format!("setting-theme-send-{slug}"))
                                .ml_auto()
                                .size(px(10.))
                                .rounded_full()
                                .bg(gpui::linear_gradient(
                                    180.,
                                    gpui::linear_color_stop(gpui::rgb(colors.send_top), 0.),
                                    gpui::linear_color_stop(gpui::rgb(colors.send_bottom), 1.),
                                )),
                        ),
                ),
        )
}

/// The credits used toward an earned look, as a bar under its window in
/// the look's own color. It fills as the grid appears and eases to a new
/// share, as the details' meter does; its id is the tile's own child.
fn progress_line(slug: &'static str, fraction: f32, color: u32) -> Div {
    div()
        .absolute()
        .left(gpui::relative(0.09))
        .right(gpui::relative(0.09))
        .bottom(px(4.))
        .h(px(3.))
        .rounded_full()
        .bg(gpui::hsla(0., 0., 0., 0.38))
        .debug_selector(move || format!("setting-theme-progress-{slug}"))
        .child(
            motion::animated("progress-fill", fraction, motion::PANEL, move |shown| {
                div()
                    .debug_selector(move || format!("setting-theme-progress-fill-{slug}"))
                    .h_full()
                    .w(gpui::relative(shown))
                    // Any use at all shows as a dot; none shows none.
                    .when(shown > 0., |fill| fill.min_w(px(3.)))
                    .rounded_full()
                    .bg(gpui::rgb(color))
                    .into_any_element()
            })
            .entering_from(0.),
        )
}

/// A tile's name, and for one the account does not hold, a lock and what
/// it takes, on one line: when the two do not fit, the name truncates
/// first, down to [`NAME_MIN`], then the requirement. The words name the
/// tile's radio for a screen reader, as they read on screen.
fn tile_footer(
    slug: &'static str,
    label: SharedString,
    active: bool,
    needs: Option<SharedString>,
    live: bool,
) -> Div {
    div()
        .flex()
        .items_center()
        .gap_2()
        .min_w(px(0.))
        .px(px(RING))
        .child(
            div()
                .debug_selector(move || format!("setting-theme-name-{slug}"))
                .flex_1()
                .min_w(NAME_MIN)
                .truncate()
                .text_xs()
                .font_weight(if active {
                    gpui::FontWeight::SEMIBOLD
                } else {
                    gpui::FontWeight::MEDIUM
                })
                .text_color(gpui::rgb(if active {
                    theme::text_heading()
                } else {
                    theme::text_secondary()
                }))
                .child(spoken(live, "setting-theme-name", label)),
        )
        .when_some(needs, |footer, needs| {
            footer.child(
                div()
                    .debug_selector(move || format!("setting-theme-needs-{slug}"))
                    .flex_initial()
                    .min_w(px(0.))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(lock_mark(live))
                    .child(div().min_w(px(0.)).truncate().child(spoken(
                        live,
                        "setting-theme-needs",
                        needs,
                    ))),
            )
        })
}

/// The lock on a tile the account does not hold, which a screen reader
/// reads with the tile's name.
pub(super) fn lock_mark(live: bool) -> gpui::Stateful<Div> {
    div()
        .id("setting-theme-lock")
        .flex()
        .flex_none()
        .when(live, |lock| {
            lock.role(gpui::Role::Image)
                .aria_label(tr("settings-finish-locked"))
        })
        .child(crate::ui::icons::icon("lock", px(11.), theme::text_muted()))
}

impl SettingsScreen {
    /// What the account holds, with any debug or test override on top.
    pub(super) fn finish_holdings(&self) -> Holdings {
        Holdings {
            tier: self.plan_tier,
            credits_used: self.finish_credits,
            credits_per_usd: self.usage_credits_per_usd().and_then(usable_rate),
        }
        .with(self.finish_override)
    }

    /// The plan reading Settings holds, for the app to take back when
    /// Settings goes if it is newer than the app's.
    pub(crate) fn plan_reading(&self) -> PlanReading {
        PlanReading {
            tier: self.plan_tier,
            asked: self.plan_asked,
        }
    }

    #[cfg(test)]
    pub(crate) fn plan_tier(&self) -> Option<PlanTier> {
        self.plan_tier
    }

    /// A plan answer, from the app or from Settings' own billing load. A
    /// tier from a request newer than the reading held replaces it; no tier
    /// (a failed read, or a plan this build cannot name) or an older
    /// request's keeps it. Either way, what waited on the plan settles. An
    /// answer that names a plan also has the screen wear the saved look as
    /// the plan allows it, unless a preview or debug look is on; one that
    /// names none changes nothing the plan allows, so it leaves the look.
    pub(crate) fn take_plan_answer(&mut self, answer: PlanReading, cx: &mut Context<Self>) {
        if answer.replaces(self.plan_reading()) {
            self.plan_tier = answer.tier;
            self.plan_asked = answer.asked;
        }
        self.reconcile_finishes(cx);
        let shown = self.shown_theme();
        if answer.tier.is_some()
            && self.finish_preview().is_none()
            && debug_look().is_none()
            && theme::preference() != shown
        {
            theme::transition_to(shown, cx);
        }
        cx.notify();
    }

    /// [`Self::take_plan_answer`] for an answer to a request made just now.
    #[cfg(test)]
    pub(crate) fn take_plan_reading(&mut self, tier: Option<PlanTier>, cx: &mut Context<Self>) {
        self.take_plan_answer(PlanReading::now(tier), cx);
    }

    /// Ask billing for the credits the account has used, and for its rate
    /// unless it already has a usable one, on arrival at Appearance, so
    /// progress is current for the visit.
    pub(super) fn load_finish_credits(&mut self, cx: &mut Context<Self>) {
        self.load_usage_prices(cx);
        self.load_credits_used(cx);
    }

    /// The credits the account has used, unless a read is on its way.
    fn load_credits_used(&mut self, cx: &mut Context<Self>) {
        if self.finish_credits_loading {
            return;
        }
        self.finish_credits_loading = true;
        let backend = self.backend.clone();
        let user_id = self.user_id.clone();
        let query = UsageQuery {
            range: USAGE_RANGE.into(),
            tz: self.usage.tz.clone(),
            period_start: None,
            period_end: None,
            // Every key's credits, not one key's.
            api_key_id: None,
        };
        self.call_presented(
            async move {
                backend
                    .call_presented::<UsageSummary>("usage_summary", (&user_id, query))
                    .await
            },
            cx,
            |this, result, cx| {
                this.finish_credits_loading = false;
                match result {
                    Ok(summary) => this.finish_credits = Some(credits_used(&summary)),
                    // The earned looks keep their last reading; the next
                    // visit to Appearance asks again.
                    Err(_) => log::warn!("credits used for the earned themes are unavailable"),
                }
                this.reconcile_finishes(cx);
                cx.notify();
            },
        );
    }

    /// The saved choice as worn: Auto in place of a Max look the account
    /// no longer holds.
    pub(crate) fn shown_theme(&self) -> Preference {
        wearable(self.theme, self.finish_holdings().tier)
    }

    /// The look on screen: a preview first, then the saved choice.
    fn worn_theme(&self) -> Preference {
        self.finish_preview().unwrap_or_else(|| self.shown_theme())
    }

    /// The look worn without saving: open details are a preview exactly
    /// when they are a Max look's.
    pub(super) fn finish_preview(&self) -> Option<Preference> {
        self.finish_disclosed.filter(|&look| can_preview(look))
    }

    /// Whether the grid draws `preference` locked: known not to be held.
    /// The saved look being worn never is, even an earned one whose
    /// credits, summed over the months billing keeps, have since fallen
    /// below its goal.
    fn finish_locked(&self, preference: Preference, holdings: &Holdings) -> bool {
        holdings.known(preference)
            && !holdings.holds(preference)
            && self.shown_theme() != preference
    }

    /// Whether the account's answer for `preference` is still on its way.
    fn finish_answer_pending(&self, preference: Preference) -> bool {
        match access(preference) {
            Access::Everyone => false,
            Access::Max => self.billing.status_pending > 0,
            Access::CreditsUsed { .. } => self.finish_credits_loading || self.usage.prices_loading,
        }
    }

    /// Ask again for what `preference` needs, after a read that failed:
    /// only what is neither known nor already on its way. The plan alone,
    /// not the balance and plans Billing shows; for an earned look the
    /// rate, the credits used, or both.
    fn ask_for_holdings(&mut self, preference: Preference, cx: &mut Context<Self>) {
        match access(preference) {
            Access::Everyone => {}
            Access::Max => {
                if self.billing.status_pending == 0 {
                    self.load_billing_status(cx);
                }
            }
            Access::CreditsUsed { .. } => {
                // Prices ask only while no usable rate is in or on its way.
                self.load_usage_prices(cx);
                if self.finish_credits.is_none() {
                    self.load_credits_used(cx);
                }
            }
        }
    }

    /// Once billing, credits or prices answer: a look chosen while its
    /// answer was on its way is chosen again, or let go if the read failed,
    /// which is said under the grid until a reading for it succeeds;
    /// details for a look the account turns out to hold fold away, saving
    /// nothing. A preview, and a debug look, stay on; the look itself
    /// follows the plan in [`Self::take_plan_answer`].
    pub(super) fn reconcile_finishes(&mut self, cx: &mut Context<Self>) {
        let mut unchecked = None;
        if let Some(look) = self.finish_pending {
            let known = self.finish_holdings().known(look);
            if known || !self.finish_answer_pending(look) {
                self.finish_pending = None;
                unchecked = (!known).then_some(look);
            }
            if known && self.section == Section::Appearance && self.theme_picker_open {
                self.choose_finish(look, cx);
            }
        }
        if let Some(look) = self.finish_disclosed
            && self.finish_holdings().holds(look)
        {
            // Upgrade goes with the details; focus on it goes back to the
            // look's tile once render has the window.
            self.theme_focus_return = self.tile_position(look);
            self.dismiss_finish_details(cx);
        }
        if unchecked.is_some() {
            self.finish_unchecked = unchecked;
        } else if self
            .finish_unchecked
            .is_some_and(|look| self.finish_holdings().known(look))
        {
            self.finish_unchecked = None;
        }
    }

    /// Upgrade, put away by a reading, hands keyboard focus to its look's
    /// tile, as Escape does; focus anywhere else stays.
    pub(super) fn return_theme_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(position) = self.theme_focus_return.take()
            && self.theme_upgrade_focus.is_focused(window)
        {
            window.focus(&self.theme_card_focus[position], cx);
        }
    }

    /// Keyboard focus that moves to a tile or to Upgrade scrolls it into
    /// the pane, as Application Vim's reveal does: an arrow chooses and
    /// saves a theme, so where it lands has to show. A click only lands on
    /// what is in sight already.
    pub(super) fn reveal_theme_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let focused = self
            .theme_card_focus
            .iter()
            .position(|handle| handle.is_focused(window))
            .or_else(|| {
                self.theme_upgrade_focus
                    .is_focused(window)
                    .then_some(UPGRADE_SLOT)
            });
        if std::mem::replace(&mut self.theme_focused, focused) == focused
            || focused.is_none()
            || !window.last_input_was_keyboard()
        {
            return;
        }
        // What has focus takes the anchor later in this render.
        self.theme_anchor.scroll_to(window, cx);
        // The scroll alone draws nothing; draw the frame it lands on.
        let screen = cx.entity_id();
        window.on_next_frame(move |_, cx| cx.notify(screen));
    }

    /// Whether Upgrade is on screen, and so in the Application Vim order.
    pub(super) fn finish_upgrade_shown(&self) -> bool {
        self.finish_preview().is_some()
    }

    /// What a look let go because its read failed says under the grid.
    fn unchecked_message(&self, preference: Preference) -> SharedString {
        match access(preference) {
            Access::CreditsUsed { .. } => tr("settings-finish-credits-check-failed"),
            Access::Everyone | Access::Max => tr(crate::ui::plan_gate::CHECK_FAILED),
        }
    }

    /// A held look is worn and saved at once. A locked Max look is
    /// previewed: worn without saving, with its details open. An earned
    /// one is never tried on: it ends any preview and opens its details.
    /// Choosing the open one again keeps its details; choosing another tile
    /// replaces or closes them. A click off the grid and them, Escape,
    /// Done, a reading that shows the look held, or leaving the page puts
    /// them away, and the preview ends with them.
    pub(crate) fn choose_finish(&mut self, preference: Preference, cx: &mut Context<Self>) {
        self.finish_unchecked = None;
        let holdings = self.finish_holdings();
        // Until the account answers, a tile shows no lock, so a choice waits
        // for the answer rather than offering an upgrade for a look the
        // account may hold. It is the newest choice, so whatever was open
        // goes first. A read that failed is asked for again, only the part
        // that is missing; failing again lets the choice go.
        if !holdings.known(preference) {
            self.dismiss_finish_details(cx);
            self.ask_for_holdings(preference, cx);
            self.finish_pending = Some(preference);
            return;
        }
        self.finish_pending = None;
        if !self.finish_locked(preference, &holdings) {
            self.choose_theme(preference, cx);
        } else if can_preview(preference) {
            self.preview_finish(preference, cx);
        } else if self.finish_disclosed != Some(preference) {
            self.end_finish_preview(cx);
            self.finish_disclosed = Some(preference);
            // Upgrade went with the preview: a Vim selection on it moves.
            self.reconcile_application_vim_target();
            cx.notify();
        }
    }

    /// A click off the grid and the details puts a locked look's details
    /// away and ends a preview with them: it is the way out of one. A look
    /// still waiting for the plan is let go too, and so is what a failed
    /// read said about the last one.
    pub(super) fn dismiss_finish_details(&mut self, cx: &mut Context<Self>) {
        let said = self.finish_unchecked.take().is_some();
        self.finish_pending = None;
        if self.finish_disclosed.is_some() {
            self.end_finish_preview(cx);
            self.finish_disclosed = None;
            self.reconcile_application_vim_target();
            cx.notify();
        } else if said {
            cx.notify();
        }
    }

    /// Escape on Appearance does the same before it leaves the page.
    /// Whether there was anything to put away.
    pub(super) fn close_finish_details(&mut self, cx: &mut Context<Self>) -> bool {
        if self.section != Section::Appearance || self.finish_disclosed.is_none() {
            return false;
        }
        self.dismiss_finish_details(cx);
        true
    }

    /// Wear a Max look without saving it, with its details open. A click
    /// off the grid, another choice, or leaving Settings puts back the
    /// saved one.
    pub(super) fn preview_finish(&mut self, preference: Preference, cx: &mut Context<Self>) {
        if !can_preview(preference) || self.finish_disclosed == Some(preference) {
            return;
        }
        self.finish_disclosed = Some(preference);
        theme::preview(preference, cx);
        cx.notify();
    }

    /// Put a preview, and the details that show it, away.
    pub(super) fn end_finish_preview(&mut self, cx: &mut Context<Self>) {
        if self.finish_preview().is_some() {
            self.finish_disclosed = None;
            theme::transition_to(self.shown_theme(), cx);
        }
        cx.notify();
    }

    /// Change opens the Theme grid; Done folds it, putting away a locked
    /// look's details, any preview and a choice waiting for the plan.
    pub(super) fn toggle_theme_picker(&mut self, cx: &mut Context<Self>) {
        if self.theme_picker_open {
            self.dismiss_finish_details(cx);
        } else {
            // Don't move the tile under the pointer if midnight passes.
            self.theme_tiles = tiles_for(chrono::Local::now().date_naive());
        }
        self.theme_picker_open = !self.theme_picker_open;
        // Folded tiles hear no hover-out; no ring waits for the next unfold.
        self.appearance_hover = None;
        self.reconcile_application_vim_target();
        cx.notify();
    }

    /// Leaving Appearance drops the Theme row without letting it fold, so
    /// nothing it had open is on screen to fold away, or to build again on
    /// the way back.
    pub(super) fn forget_theme_folds(&self) {
        self.theme_folds.grid.clear();
        self.theme_folds.details.clear();
        self.finish_details_last.set(None);
    }

    /// Escape on Appearance folds an open grid before it leaves the page.
    /// Whether there was a grid to fold.
    pub(super) fn close_theme_picker(&mut self, cx: &mut Context<Self>) -> bool {
        if self.section != Section::Appearance || !self.theme_picker_open {
            return false;
        }
        self.toggle_theme_picker(cx);
        true
    }

    pub(super) fn upgrade_for_finish(&mut self, cx: &mut Context<Self>) {
        self.navigate_to(Section::Billing, cx);
    }

    /// Track the tile under the pointer for its ring.
    fn hover_tile(&mut self, preference: Preference, hovered: bool, cx: &mut Context<Self>) {
        let next = if hovered {
            Some(preference)
        } else if self.appearance_hover == Some(preference) {
            None
        } else {
            return;
        };
        if self.appearance_hover != next {
            self.appearance_hover = next;
            cx.notify();
        }
    }

    /// Escape on Appearance puts away what the Theme row has open, nearest
    /// first: a locked look's details, then the grid. Focus inside what
    /// folds goes back to what stays: from Upgrade to its look's tile, from
    /// a tile to Change. Whether there was anything to put away.
    pub(super) fn put_away_theme_grid(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let disclosed = self.finish_disclosed;
        if self.close_finish_details(cx) {
            if let Some(position) = disclosed.and_then(|look| self.tile_position(look))
                && self.theme_upgrade_focus.is_focused(window)
            {
                window.focus(&self.theme_card_focus[position], cx);
            }
            return true;
        }
        if self.close_theme_picker(cx) {
            let inside = self
                .theme_card_focus
                .iter()
                .chain([&self.theme_upgrade_focus])
                .any(|handle| handle.is_focused(window));
            if inside {
                window.focus(&self.theme_toggle_focus, cx);
            }
            return true;
        }
        false
    }

    /// The Theme row: the current theme with Change beside it, and under
    /// it every look as one grid, four to a row, unfolded by Change. A lock
    /// marks what the account does not hold, and choosing one unfolds how
    /// to get it under the grid. The grid is built only while it is open or
    /// folding away.
    pub(super) fn theme_selector_row(&self, cx: &mut Context<Self>) -> Div {
        let open = self.theme_picker_open;
        let current = self.shown_theme();
        let current_label = general::theme_label(current);
        let button = widgets::secondary_button("setting-appearance-toggle")
            .debug_selector(|| "setting-appearance-toggle".to_string())
            .py_1p5()
            .flex_shrink_0()
            .track_focus(&self.theme_toggle_focus)
            .aria_expanded(open)
            // Change and Done name the theme they are about.
            .aria_description(current_label.clone())
            .on_key_down(
                cx.listener(|this, event: &gpui::KeyDownEvent, _window, cx| {
                    if activates(event) {
                        cx.stop_propagation();
                        this.toggle_theme_picker(cx);
                    }
                }),
            )
            // Enter and Space act on key down; the click GPUI adds on their
            // release would act twice.
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, _window, cx| {
                if !event.is_keyboard() {
                    this.toggle_theme_picker(cx);
                }
            }))
            .child(gpui::text!(tr(if open {
                "settings-done"
            } else {
                "settings-theme-change"
            })));
        let summary = div()
            .debug_selector(|| "setting-theme-summary".to_string())
            .flex()
            .items_center()
            .gap_3()
            .child(theme_swatch(current))
            .child(
                widgets::title_and_description(
                    gpui::text!(tr("settings-appearance")),
                    gpui::text!(current_label),
                )
                .flex_1()
                .min_w_0(),
            )
            .child(self.application_target(
                || SettingsTarget::Appearance(AppearanceTarget::ThemeToggle),
                button,
            ));
        if !self.theme_folds.grid.shown(false) {
            // The grid had folded away, and the details went with it
            // without being laid out on their own way down: nothing of
            // theirs is on screen to fold, or to build again on Change.
            self.theme_folds.details.clear();
            self.finish_details_last.set(None);
        }
        let grid = self
            .theme_folds
            .grid
            .shown(open)
            .then(|| self.theme_grid(open, cx));
        // The grid's rings hang past its edges; the fold reaches out over
        // them so it never clips one, and gives the room back inside.
        div().flex().flex_col().child(summary).child(
            div().mx(px(-RING)).child(
                motion::unfold(
                    "appearance-theme-gallery",
                    open,
                    div().px(px(RING)).pt(px(18.)).children(grid),
                )
                .presence(&self.theme_folds.grid),
            ),
        )
    }

    /// Every look as one grid, with a locked look's details unfolding under
    /// it. While the grid folds away (`live` is false) it is only drawn:
    /// nothing in it takes a click or focus.
    fn theme_grid(&self, live: bool, cx: &mut Context<Self>) -> Div {
        let grid = self.grid_state(live, cx);
        // The details keep drawing the look they last showed while they
        // fold away, and let it go once folded.
        let details_open = grid.disclosed.is_some();
        if details_open {
            self.finish_details_last.set(grid.disclosed);
        } else if !self.theme_folds.details.shown(false) {
            self.finish_details_last.set(None);
        }
        let details = self
            .finish_details_last
            .get()
            .filter(|_| self.theme_folds.details.shown(details_open))
            .map(|look| self.finish_details(look, live && details_open, &grid, cx));
        // A choice let go because its read failed says so; the next
        // reading that succeeds takes it away.
        let unchecked = self.finish_unchecked.map(|look| {
            div()
                .debug_selector(|| "setting-finish-unchecked".to_string())
                .pt(px(12.))
                .text_sm()
                .text_color(gpui::rgb(theme::text_secondary()))
                .child(spoken(
                    live,
                    "setting-finish-unchecked",
                    self.unchecked_message(look),
                ))
        });
        let row =
            div()
                .debug_selector(|| "setting-theme-row".to_string())
                .flex()
                .flex_col()
                .child(
                    radio_group(live)
                        .flex()
                        .flex_col()
                        .gap(px(ROW_GAP))
                        // Thumbnails, not their rings, line up with the row's
                        // edges.
                        .mx(px(-RING))
                        .mt(px(-RING))
                        .children(self.theme_tiles.chunks(COLUMNS).enumerate().map(
                            |(line, tiles)| {
                                div().flex().gap(px(TILE_GAP)).children(
                                    tiles.iter().enumerate().map(|(column, &tile)| {
                                        self.theme_tile(line * COLUMNS + column, tile, &grid, cx)
                                    }),
                                )
                            },
                        )),
                )
                .children(unchecked)
                .child(
                    motion::unfold(
                        "setting-finish-details-fold",
                        details_open,
                        div().pt(px(14.)).children(details),
                    )
                    .presence(&self.theme_folds.details),
                );
        // A click that lands off the grid and the details puts them away. The
        // tiles' rings hang past the row's edges, so the box that listens
        // reaches out over them and gives the room back, and a click on a
        // ring stays a click on its tile.
        div()
            .flex()
            .flex_col()
            .mx(px(-RING))
            .mt(px(-RING))
            .px(px(RING))
            .pt(px(RING))
            .when(live, |area| {
                area.on_mouse_down_out(cx.listener(
                    |this, _: &gpui::MouseDownEvent, _window, cx| {
                        this.dismiss_finish_details(cx);
                    },
                ))
            })
            .child(row)
    }

    fn tile_position(&self, preference: Preference) -> Option<usize> {
        self.theme_tiles.iter().position(|&tile| tile == preference)
    }

    /// What every tile of one render of the grid shares.
    pub(super) fn grid_state(&self, live: bool, cx: &App) -> GridState {
        let holdings = self.finish_holdings();
        let mut grid = GridState {
            earned: self.earned_figures(&holdings, cx),
            holdings,
            shown: self.shown_theme(),
            worn: self.worn_theme(),
            disclosed: self.finish_disclosed,
            stop: None,
            live,
        };
        // One Tab stop for the whole grid, as a radio group has: the tile
        // whose details are open, or else the chosen one. Arrows move
        // within it.
        // A saved theme outside the current lineup keeps its swatch above
        // the grid. Tab enters at Auto without selecting or saving it.
        grid.stop = self
            .tile_position(grid.disclosed.unwrap_or(grid.worn))
            .or(Some(0));
        grid
    }

    /// The earned looks' copy for `holdings`, worked out again only when
    /// the credits used or billing's rate have moved; a new language drops
    /// it.
    pub(super) fn earned_figures(&self, holdings: &Holdings, cx: &App) -> Rc<EarnedFigures> {
        let from = reading(holdings);
        if let Some(figures) = self
            .earned_figures
            .borrow()
            .as_ref()
            .filter(|figures| figures.from == from)
        {
            return figures.clone();
        }
        let figures = Rc::new(EarnedFigures::new(holdings, cx));
        *self.earned_figures.borrow_mut() = Some(figures.clone());
        figures
    }

    fn theme_tile(
        &self,
        position: usize,
        tile: Preference,
        grid: &GridState,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let element = self.tile_element(position, tile, grid, cx);
        // The column's share goes on the outermost box, so an Application
        // Vim target around the tile keeps the four columns even.
        div()
            .flex_1()
            .min_w(px(0.))
            .child(self.application_target(
                || SettingsTarget::Appearance(AppearanceTarget::Theme(tile)),
                element,
            ))
            .into_any_element()
    }

    /// A tile: a radio named by the words under it, the name and, for one
    /// the account does not hold, its lock and what it takes. While the
    /// grid folds away it is only drawn.
    pub(super) fn tile_element(
        &self,
        position: usize,
        tile: Preference,
        grid: &GridState,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        // Drawn as chosen while worn, a preview too; announced as checked
        // only as the saved choice, with a preview said in its description.
        let active = grid.worn == tile;
        let checked = grid.shown == tile;
        let previewing = self.finish_preview() == Some(tile);
        let holdings = &grid.holdings;
        let locked = self.finish_locked(tile, holdings);
        let open = !active && grid.disclosed == Some(tile);
        let label = general::theme_label(tile);
        let slug = tile.as_str();
        let needs = locked.then(|| requirement(tile, &grid.earned)).flatten();
        // A preview is said beside the name and requirement its footer reads.
        let description = previewing.then(|| self.previewing_label(slug, &label));
        let progress = locked
            .then(|| grid.earned.of(tile))
            .flatten()
            .and_then(|copy| copy.meter.as_ref())
            .map(|meter| meter.share);
        div()
            .id(("setting-theme-tile", position))
            .debug_selector(move || format!("setting-appearance-{slug}"))
            .when(grid.live, |element| {
                element
                    .role(gpui::Role::RadioButton)
                    .aria_toggled(if checked {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .aria_position_in_set(position + 1)
                    .aria_size_of_set(TILES.len())
                    .when_some(description, |tile, description| {
                        tile.aria_description(description)
                    })
            })
            .w_full()
            .flex()
            .flex_col()
            .gap(px(7.))
            .rounded(px(14.))
            .focus_visible(tile_focus_ring)
            .when(grid.live, |element| {
                element
                    .track_focus(
                        &self.theme_card_focus[position]
                            .clone()
                            .tab_stop(grid.stop == Some(position)),
                    )
                    .when(self.theme_focused == Some(position), |element| {
                        element.anchor_scroll(Some(self.theme_anchor.clone()))
                    })
                    .hover(|style| style.cursor_pointer())
                    .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                        this.hover_tile(tile, *hovered, cx);
                    }))
                    .on_click(
                        cx.listener(move |this, event: &gpui::ClickEvent, _window, cx| {
                            if !event.is_keyboard() {
                                this.choose_finish(tile, cx);
                            }
                        }),
                    )
                    .on_key_down(cx.listener(
                        move |this, event: &gpui::KeyDownEvent, window, cx| {
                            if activates(event) {
                                cx.stop_propagation();
                                this.choose_finish(tile, cx);
                            } else if let Some(target) = grid_arrow_target(position, event) {
                                cx.stop_propagation();
                                this.choose_finish(this.theme_tiles[target], cx);
                                window.focus(&this.theme_card_focus[target], cx);
                            }
                        },
                    ))
            })
            .child(
                tile_ring(
                    active,
                    open || self.appearance_hover == Some(tile),
                    THUMB_RADIUS,
                )
                .w_full()
                .child(
                    theme_thumb(tile, progress)
                        .debug_selector(move || format!("setting-theme-thumb-{slug}")),
                ),
            )
            .child(tile_footer(slug, label, active, needs, grid.live))
    }

    /// Upgrade, under a Max look's preview. While the details fold away it
    /// is only drawn: no focus, no click, and no button for a screen reader
    /// to land on.
    pub(super) fn upgrade_button(
        &self,
        live: bool,
        cx: &mut Context<Self>,
    ) -> motion::HoverBackground {
        widgets::default_button("setting-finish-upgrade")
            .debug_selector(|| "setting-finish-upgrade".to_string())
            .flex_none()
            .py_1p5()
            .when(live, |button| {
                button
                    .track_focus(&self.theme_upgrade_focus)
                    .on_key_down(
                        cx.listener(|this, event: &gpui::KeyDownEvent, _window, cx| {
                            if activates(event) {
                                cx.stop_propagation();
                                this.upgrade_for_finish(cx);
                            }
                        }),
                    )
                    .on_click(cx.listener(|this, event: &gpui::ClickEvent, _window, cx| {
                        if !event.is_keyboard() {
                            this.upgrade_for_finish(cx);
                        }
                    }))
            })
            .when(!live, motion::HoverBackground::drawn_only)
            .child(spoken(
                live,
                "setting-finish-upgrade-label",
                tr("settings-finish-upgrade-max"),
            ))
            .child(widgets::navigate_mark(theme::text_on_default_button()))
    }

    /// "Previewing Steel", for the tile and the details of a look tried on.
    fn previewing_label(&self, slug: &'static str, label: &SharedString) -> SharedString {
        self.messages.computed("finish-previewing", slug, || {
            tr_args(
                "settings-finish-previewing",
                [("finish", label.to_string().into())],
            )
        })
    }

    /// How to get a locked look, or the preview in progress: a Max look's
    /// details are always its preview. Earned looks show the credits used
    /// toward them where Max looks offer an upgrade. While the details fold
    /// away (`live` is false), they are only drawn.
    fn finish_details(
        &self,
        look: Preference,
        live: bool,
        grid: &GridState,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let previewing = can_preview(look);
        let label = general::theme_label(look);
        let title = if previewing {
            self.previewing_label(look.as_str(), &label)
        } else {
            label
        };
        let earned = grid.earned.of(look);
        let line = if previewing {
            let current = self.shown_theme();
            self.messages
                .computed("finish-previewing-description", current.as_str(), || {
                    tr_args(
                        "settings-finish-previewing-description",
                        [("current", general::theme_label(current).to_string().into())],
                    )
                })
        } else {
            earned.map(|copy| copy.access.clone()).unwrap_or_default()
        };
        let meter = earned.and_then(|copy| copy.meter.as_ref());
        // The panel stays put. When a look of another kind takes it over,
        // only what is inside fades in, so the panel never flashes; between
        // two of one kind only what differs changes, and the meter eases.
        let contents = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(material(look, 32., 9.))
            .child(
                widgets::title_and_description(
                    spoken(live, "setting-finish-details-title", title.clone()),
                    spoken(live, "setting-finish-details-line", line),
                )
                .debug_selector(|| "setting-finish-details-copy".to_string())
                .flex_1()
                .min_w(px(180.)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .when_some(meter, |actions, meter| {
                        actions.child(progress_meter(look, meter, grid.earned.width, live))
                    })
                    .when(previewing, |actions| {
                        actions.child(self.application_target(
                            || SettingsTarget::Appearance(AppearanceTarget::FinishUpgrade),
                            self.upgrade_button(live, cx),
                        ))
                    }),
            );
        let active = cx.theme();
        div()
            .id("setting-finish-details")
            .when(live, |details| {
                details.role(gpui::Role::Group).aria_label(title)
            })
            // Focus on Upgrade reveals the details it sits in, whole.
            .when(
                live && self.theme_focused == Some(UPGRADE_SLOT),
                |details| details.anchor_scroll(Some(self.theme_anchor.clone())),
            )
            .px(px(12.))
            .py(px(11.))
            .rounded(px(11.))
            .bg(gpui::rgb(active.colors.bg_input))
            .border_1()
            .border_color(gpui::rgb(active.colors.border_subtle))
            .child(motion::swap_in(
                contents,
                "setting-finish-details-swap",
                details_kind(look),
            ))
    }
}

/// What a render of the Theme grid shares across its tiles.
pub(super) struct GridState {
    holdings: Holdings,
    /// The saved choice as worn.
    shown: Preference,
    /// The look on screen, a preview included.
    worn: Preference,
    disclosed: Option<Preference>,
    /// The tile that is the grid's one Tab stop.
    pub(super) stop: Option<usize>,
    /// Whether the grid is open, rather than folding away.
    live: bool,
    /// The earned looks' copy, worked out once per reading.
    earned: Rc<EarnedFigures>,
}

/// What fills the details for `look`: a meter for an earned look, a
/// preview and an upgrade for a Max look (the only other looks that have
/// details). The details fade in when this changes. Between two looks of
/// one kind nothing fades: the name and line change in place and the meter
/// eases to its new goal.
fn details_kind(look: Preference) -> &'static str {
    match access(look) {
        Access::CreditsUsed { .. } => "earned",
        Access::Everyone | Access::Max => "plan",
    }
}

/// An earned look's progress: a bar, and the credits used of its goal,
/// beside the look's name and description. The bar fills as it appears.
/// When another earned look takes the details over, the meter stays where
/// it is: the bar eases to the new share as the goal counts to the new one,
/// inside `figures`, the width the longest goal needs. While the details
/// fold away it is only drawn.
fn progress_meter(
    look: Preference,
    meter: &Meter,
    figures: Pixels,
    live: bool,
) -> gpui::Stateful<Div> {
    let Meter {
        share,
        thousands,
        step,
        ..
    } = *meter;
    let used = meter.used.clone();
    let settled = meter.figures.clone();
    div()
        .id("setting-finish-progress")
        .debug_selector(|| "setting-finish-progress".to_string())
        .when(live, |progress| {
            progress
                .role(gpui::Role::Meter)
                .aria_label(general::theme_label(look))
                .aria_value(meter.value.clone())
        })
        .flex()
        .flex_none()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(140.))
                .h(px(4.))
                .rounded_full()
                .bg(gpui::rgb(theme::bg_sidebar_pill()))
                .child(
                    motion::animated(
                        "setting-finish-progress-fill",
                        share,
                        motion::PANEL,
                        |share| {
                            div()
                                .debug_selector(|| "setting-finish-progress-fill".to_string())
                                .h_full()
                                .w(gpui::relative(share))
                                .rounded_full()
                                // 3:1 on the track in every look.
                                .bg(gpui::rgb(theme::accent_ink()))
                                .into_any_element()
                        },
                    )
                    .entering_from(0.),
                ),
        )
        .child(
            motion::animated(
                "setting-finish-progress-goal",
                thousands,
                motion::PANEL,
                move |shown| {
                    // Settled, the figures were worked out with the reading;
                    // only the goal counting toward them is set per frame.
                    let text = if shown == thousands {
                        settled.clone()
                    } else {
                        let counted =
                            format_credits((f64::from(shown) * 1_000. / step).round() * step);
                        SharedString::from(format!("{used}{counted}"))
                    };
                    div()
                        .flex_none()
                        .w(figures)
                        .whitespace_nowrap()
                        .font_family(crate::assets::FONT_MONO)
                        .text_size(FIGURES)
                        .text_color(gpui::rgb(theme::text_muted()))
                        .child(spoken(live, "setting-finish-progress-figures", text))
                        .into_any_element()
                },
            )
            // The goal counts in thousands and lands within half a step of
            // the goal, where its rounded figures would read the goal anyway.
            .tolerance((step / 2_000.) as f32),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn christmas_has_one_seasonal_slot_and_the_same_access_as_titanium() {
        use Preference::*;
        use chrono::NaiveDate;
        let on = |y, m, d| tiles_for(NaiveDate::from_ymd_opt(y, m, d).unwrap());
        assert_eq!(on(2026, 11, 30), &TILES);
        assert_eq!(on(2026, 12, 1), &HOLIDAY_TILES);
        assert_eq!(on(2027, 1, 6), &HOLIDAY_TILES);
        assert_eq!(on(2027, 1, 7), &TILES);
        assert_eq!(on(2027, 12, 25), &HOLIDAY_TILES);
        assert_eq!(&HOLIDAY_TILES[..4], &[System, Christmas, Light, Dark]);
        assert_eq!(&HOLIDAY_TILES[8..], &TILES[8..]);
        assert_eq!(access(Christmas), Access::Everyone);
        for look in Preference::ALL {
            assert_eq!(
                HOLIDAY_TILES.iter().filter(|&&p| p == look).count(),
                usize::from(look != Titanium)
            );
            assert_eq!(
                TILES.iter().filter(|&&p| p == look).count(),
                usize::from(look != Christmas)
            );
        }
    }

    fn rate() -> Option<f64> {
        Some(1_000.)
    }

    /// Steel and Olive with Max, Enamel and Gilded earned, the rest on
    /// every plan.
    #[test]
    fn every_look_has_its_access() {
        for look in Preference::ALL {
            let expected = match look {
                Preference::Steel | Preference::Olive => Access::Max,
                Preference::Enamel => Access::CreditsUsed { usd: 10_000 },
                Preference::Gilded => Access::CreditsUsed { usd: 21_000 },
                _ => Access::Everyone,
            };
            assert_eq!(access(look), expected, "{look:?}");
        }
    }

    /// A Max look gives way to Auto only once the plan is known not to
    /// include it; other looks, earned ones and an unknown plan keep the
    /// saved choice.
    #[test]
    fn a_saved_look_is_worn_as_the_plan_allows() {
        let steel = Preference::Steel;
        assert_eq!(wearable(steel, Some(PlanTier::Pro)), Preference::System);
        assert_eq!(wearable(steel, Some(PlanTier::Max)), steel);
        assert_eq!(wearable(steel, Some(PlanTier::Team)), steel);
        assert_eq!(wearable(steel, None), steel, "an unknown plan keeps it");
        let gilded = Preference::Gilded;
        assert_eq!(wearable(gilded, Some(PlanTier::Free)), gilded);
        let dracula = Preference::Dracula;
        assert_eq!(wearable(dracula, Some(PlanTier::Free)), dracula);
        assert_eq!(
            wearable(Preference::Dark, Some(PlanTier::Free)),
            Preference::Dark
        );
    }

    /// Billing answering with a plan this build cannot name, or with no
    /// name at all, is no reading: a saved Steel stays worn rather than
    /// giving way to Auto as if the plan were Free.
    #[test]
    fn an_unnamed_plan_keeps_a_saved_max_look() {
        use crate::billing::{BillingStatus, BillingStatusExt as _};
        let steel = Preference::Steel;
        let unknown = BillingStatus {
            product_name: Some("Studio".into()),
            ..BillingStatus::default()
        };
        assert_eq!(wearable(steel, unknown.known_tier()), steel, "unknown name");
        assert_eq!(
            wearable(steel, BillingStatus::default().known_tier()),
            steel,
            "no name"
        );
        let free = BillingStatus {
            product_name: Some("Free".into()),
            ..BillingStatus::default()
        };
        assert_eq!(
            wearable(steel, free.known_tier()),
            Preference::System,
            "a named Free plan still gives way"
        );
    }

    #[test]
    fn plans_and_credits_decide_what_is_held() {
        let free = Holdings {
            tier: Some(PlanTier::Free),
            credits_used: Some(0.),
            credits_per_usd: rate(),
        };
        // Free holds every look on every plan, and nothing else.
        for look in TILES {
            assert_eq!(
                free.holds(look),
                access(look) == Access::Everyone,
                "{look:?}"
            );
        }

        let pro = Holdings {
            tier: Some(PlanTier::Pro),
            ..free
        };
        assert!(!pro.holds(Preference::Steel) && pro.holds(Preference::Titanium));

        let max = Holdings {
            tier: Some(PlanTier::Max),
            ..free
        };
        assert!(max.holds(Preference::Steel) && max.holds(Preference::Olive));
        // Earned looks are never part of a plan.
        assert!(!max.holds(Preference::Enamel) && !max.holds(Preference::Gilded));
        let team = Holdings {
            tier: Some(PlanTier::Team),
            ..free
        };
        assert!(team.holds(Preference::Steel));

        // $10,000 and $21,000 of credits at billing's rate.
        assert_eq!(free.goal(Preference::Enamel), Some(10_000_000.));
        assert_eq!(free.goal(Preference::Gilded), Some(21_000_000.));
        assert_eq!(free.goal(Preference::Steel), None);
        let at = |credits: f64| Holdings {
            credits_used: Some(credits),
            ..free
        };
        assert!(!at(9_999_999.).holds(Preference::Enamel));
        assert!(at(10_000_000.).holds(Preference::Enamel));
        assert!(!at(20_999_999.).holds(Preference::Gilded));
        assert!(at(21_000_000.).holds(Preference::Gilded));
        // The goal follows billing's rate rather than a fixed one.
        let doubled = Holdings {
            credits_per_usd: Some(2_000.),
            ..at(10_000_000.)
        };
        assert_eq!(doubled.goal(Preference::Enamel), Some(20_000_000.));
        assert!(!doubled.holds(Preference::Enamel));
        // Nothing loaded yet holds only what every plan has.
        assert!(
            TILES
                .into_iter()
                .filter(|&look| access(look) != Access::Everyone)
                .all(|look| !Holdings::default().holds(look))
        );
    }

    #[test]
    fn locks_wait_for_their_answer() {
        let loading = Holdings::default();
        // A look on every plan has nothing to wait for.
        assert!(loading.known(Preference::Dracula) && loading.holds(Preference::Dracula));
        assert!(loading.known(Preference::Mecha) && loading.holds(Preference::Mecha));
        assert!(
            TILES
                .into_iter()
                .filter(|&look| access(look) != Access::Everyone)
                .all(|look| !loading.known(look))
        );
        let billed = Holdings {
            tier: Some(PlanTier::Free),
            ..loading
        };
        assert!(billed.known(Preference::Steel) && !billed.known(Preference::Enamel));
        // Credits used mean nothing until the rate turns goals into credits.
        let used = Holdings {
            credits_used: Some(5.),
            ..billed
        };
        assert!(!used.known(Preference::Enamel));
        assert!(
            Holdings {
                credits_per_usd: rate(),
                ..used
            }
            .known(Preference::Enamel)
        );
    }

    #[test]
    fn overrides_win_field_by_field() {
        let account = Holdings {
            tier: Some(PlanTier::Max),
            credits_used: Some(12.),
            credits_per_usd: rate(),
        };
        let over = parse_override("plan=pro, credits=720000 ,unknown=1,junk");
        assert_eq!(
            over,
            Holdings {
                tier: Some(PlanTier::Pro),
                credits_used: Some(720_000.),
                credits_per_usd: None,
            }
        );
        assert_eq!(account.with(Holdings::default()), account);
        assert_eq!(
            account.with(parse_override("credits=100")),
            Holdings {
                credits_used: Some(100.),
                ..account
            }
        );
        assert_eq!(parse_override("plan=gold,credits=-4"), Holdings::default());
        assert_eq!(parse_override("credits=NaN"), Holdings::default());
    }

    /// Credits used are every month billing reports, across apps, API keys
    /// and pools, as the Usage page adds them up.
    #[test]
    fn credits_used_add_up_every_month() {
        let row =
            |month: &str, source: &str, pool: &str, credits: f64| crate::billing::UsageMonthRow {
                month: month.into(),
                source: source.into(),
                pool: pool.into(),
                counts: crate::billing::UsageCounts {
                    credits,
                    ..Default::default()
                },
                ..Default::default()
            };
        let summary = UsageSummary {
            months: vec![
                row("2025-12", "app", "plan", 120_000.5),
                row("2026-03", "api", "extra", 30_000.),
                row("2026-11", "app", "plan", 1_250.25),
                row("2026-11", "app", "plan", f64::NAN),
            ],
            ..Default::default()
        };
        assert_eq!(credits_used(&summary), 151_250.75);
        assert_eq!(credits_used(&UsageSummary::default()), 0.);
        assert_eq!(format_credits(999_999.9), "999,999");
        assert_eq!(usable_rate(0.), None);
        assert_eq!(usable_rate(f64::INFINITY), None);
        assert_eq!(usable_rate(1_000.), Some(1_000.));
    }

    /// The earned looks' figures are worked out with the reading, so a
    /// frame only reads them: the meter's settled figures and spoken value,
    /// the part that holds still while the goal counts, what the goal counts
    /// by, and one width for the longest. A look without a goal yet has
    /// none, and one without credits used has its requirement but no meter.
    #[gpui::test]
    fn earned_figures_are_worked_out_with_the_reading(cx: &mut gpui::TestAppContext) {
        let holdings = Holdings {
            tier: None,
            credits_used: Some(1_197_762.),
            credits_per_usd: rate(),
        };
        let figures = cx.update(|cx| EarnedFigures::new(&holdings, cx));
        let enamel = figures
            .of(Preference::Enamel)
            .and_then(|copy| copy.meter.as_ref())
            .expect("Enamel's meter");
        assert_eq!(&*enamel.figures, "1,197,762 / 10,000,000");
        assert_eq!(&*enamel.used, "1,197,762 / ");
        assert_eq!(enamel.step, 100_000.);
        assert_eq!(enamel.thousands, 10_000.);
        assert!((enamel.share - 0.119_776_2).abs() < 1e-6);
        assert_eq!(
            enamel.value,
            tr_args(
                "settings-finish-progress",
                [("used", "1,197,762".into()), ("goal", "10,000,000".into())],
            )
        );
        assert!(figures.of(Preference::Gilded).is_some());
        assert!(
            figures.of(Preference::Steel).is_none(),
            "a Max look has none"
        );
        assert!(figures.width > px(0.));

        let unpriced = cx.update(|cx| {
            EarnedFigures::new(
                &Holdings {
                    credits_per_usd: None,
                    ..holdings
                },
                cx,
            )
        });
        assert!(
            unpriced.of(Preference::Enamel).is_none(),
            "no goal before the rate"
        );
        let unread = cx.update(|cx| {
            EarnedFigures::new(
                &Holdings {
                    credits_used: None,
                    ..holdings
                },
                cx,
            )
        });
        let copy = unread.of(Preference::Enamel).expect("Enamel's goal");
        assert!(copy.meter.is_none(), "no meter before the credits used");
        assert!(!copy.requirement.is_empty() && !copy.access.is_empty());
    }

    /// No use draws no bar on a tile; any use at all draws at least a dot.
    #[test]
    fn a_meter_reads_its_share() {
        assert_eq!(Meter::new(0., 10_000_000.).share, 0.);
        assert!(Meter::new(1., 10_000_000.).share > 0.);
        assert_eq!(Meter::new(12_000_000., 10_000_000.).share, 1.);
        assert_eq!(
            &*Meter::new(12_000_000., 10_000_000.).figures,
            "10,000,000 / 10,000,000",
            "used past the goal reads the goal"
        );
    }

    /// What folds away is only drawn: the radio group, the meter, the lock
    /// and the words in them leave the accessibility tree while they fold,
    /// and are there, named, while open.
    #[test]
    fn folding_content_leaves_the_accessibility_tree() {
        use gpui::Element as _;
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let meter = Meter::new(1_197_762., 10_000_000.);
        let open = progress_meter(Preference::Enamel, &meter, px(200.), true);
        assert_eq!(open.a11y_role(), Some(gpui::Role::Meter));
        let mut node = gpui::accesskit::Node::new(gpui::Role::Meter);
        open.write_a11y_info(&mut node);
        assert_eq!(
            node.label(),
            Some(general::theme_label(Preference::Enamel).as_ref())
        );
        assert_eq!(node.value(), Some(meter.value.as_ref()));
        assert_eq!(
            progress_meter(Preference::Enamel, &meter, px(200.), false).a11y_role(),
            None
        );

        assert_eq!(radio_group(true).a11y_role(), Some(gpui::Role::RadioGroup));
        assert_eq!(radio_group(false).a11y_role(), None);

        let lock = lock_mark(true);
        assert_eq!(lock.a11y_role(), Some(gpui::Role::Image));
        let mut node = gpui::accesskit::Node::new(gpui::Role::Image);
        lock.write_a11y_info(&mut node);
        assert_eq!(node.label(), Some(tr("settings-finish-locked").as_ref()));
        assert_eq!(lock_mark(false).a11y_role(), None);

        let name = spoken(true, "name", "Steel".into());
        assert_eq!(name.a11y_role(), Some(gpui::Role::Label));
        let mut node = gpui::accesskit::Node::new(gpui::Role::Label);
        name.write_a11y_info(&mut node);
        assert_eq!(node.value(), Some("Steel"));
        assert_eq!(spoken(false, "name", "Steel".into()).a11y_role(), None);
    }

    /// Left and Right walk the reading order, Up and Down keep the column,
    /// and everything wraps.
    #[test]
    fn arrows_move_through_the_grid() {
        assert_eq!(grid_step(2, "right"), Some(3));
        assert_eq!(grid_step(3, "right"), Some(4), "on to the next row");
        assert_eq!(grid_step(11, "right"), Some(0));
        assert_eq!(grid_step(0, "left"), Some(11));
        assert_eq!(grid_step(1, "down"), Some(5));
        assert_eq!(grid_step(9, "down"), Some(1), "wraps within the column");
        assert_eq!(grid_step(1, "up"), Some(9));
        assert_eq!(grid_step(6, "home"), Some(0));
        assert_eq!(grid_step(6, "end"), Some(11));
        assert_eq!(grid_step(6, "space"), None);
    }
}
