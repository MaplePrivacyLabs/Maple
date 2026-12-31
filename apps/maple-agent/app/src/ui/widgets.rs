//! Shared chrome for the gpui screens: popup panels, buttons, switches,
//! tooltips, card rows, input frames, and banners.
//!
//! Helpers preserve the div builder API and callers keep their ids, children,
//! and click handlers. Hover backgrounds share a short reversible transition.
//!
//! Shapes follow the brand kit: buttons are pills, small controls use
//! `theme::RADIUS_SM`, popups and inputs `theme::RADIUS_MD`, cards
//! `theme::RADIUS_LG`. Every clickable helper has a hover plate, a
//! pressed state, an accessible role, and a keyboard focus ring, so no
//! control is silent under the pointer, to a screen reader, or to Tab.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use gpui::{
    Action, Anchor, AnyElement, AnyView, App, BoxShadow, Div, ElementId, Hsla, Pixels, Point, Role,
    SharedString, Stateful, StyleRefinement, Window, anchored, div, prelude::*, px,
};

use super::icons::icon;
use super::motion::{self, HoverBackground, HoverBg as _};
use super::theme;

/// How long an icon-only control waits before showing its tooltip. Icons
/// are their own label, so the hint should come quickly.
pub const ICON_TOOLTIP_DELAY: Duration = Duration::from_millis(300);

fn accent() -> Hsla {
    gpui::rgb(theme::accent()).into()
}

/// The keyboard focus ring: a 2 px halo in the accent's ink, which holds
/// 3:1 where Cloud's bare coral does not, drawn as a spread shadow, so it
/// never changes the element's size. Applied through `focus_visible`, it
/// shows only while navigating with the keyboard.
pub fn focus_ring(style: StyleRefinement) -> StyleRefinement {
    let ink: Hsla = gpui::rgb(theme::accent_ink()).into();
    style.shadow(vec![
        BoxShadow::new(px(0.), px(0.), ink).spread_radius(px(2.)),
    ])
}

/// The focus ring for a labeled control with no opaque fill at rest. The
/// halo's shadow paints under the whole control, so without a fill its
/// label would sit on solid coral; the control takes `fill` while focused
/// and the coral shows only as the ring around it.
pub fn focus_ring_on(fill: impl Into<Hsla>) -> impl FnOnce(StyleRefinement) -> StyleRefinement {
    let fill = fill.into();
    move |style| focus_ring(style.bg(fill))
}

/// The pressed state's depth: a faint inset shadow along the top edge,
/// the brand's "physical" press without any motion.
fn press_depth(style: StyleRefinement) -> StyleRefinement {
    style.shadow(vec![
        BoxShadow::new(px(0.), px(1.), gpui::hsla(0., 0., 0., 0.18))
            .blur_radius(px(2.))
            .inset(),
    ])
}

/// A filled pill as the worn material's key, if it raises them: its relief
/// at rest, and a press that sinks it, in place of [`press_depth`].
/// `pressed_fill` is the pressed color either way.
fn pill_surface(pill: Stateful<Div>, pressed_fill: u32) -> Stateful<Div> {
    match theme::pill_keys() {
        Some(keys) => {
            let theme::WornKeys { rest, pressed, .. } = keys;
            pill.relative()
                .shadow(rest)
                .active(move |style| style.bg(gpui::rgb(pressed_fill)).shadow(pressed.clone()))
        }
        None => pill.active(move |style| press_depth(style.bg(gpui::rgb(pressed_fill)))),
    }
}

/// Floating panel behind a context menu or dropdown: an elevated surface
/// with a border and a shadow, stacked as a column. It blocks the pointer
/// from what lies beneath it.
///
/// Build menus with [`super::popup`], which places this panel and wires
/// its dismissal, keyboard, and rows.
pub fn popup_panel(id: impl Into<ElementId>, width: Pixels) -> Stateful<Div> {
    div()
        .id(id)
        .occlude()
        .role(Role::Menu)
        .w(width)
        .p_1()
        .rounded(theme::RADIUS_MD)
        .bg(gpui::rgb(theme::bg_elevated()))
        .border_1()
        .border_color(gpui::rgb(theme::border()))
        .shadow_md()
        .flex()
        .flex_col()
}

/// Shared pill shape for [`primary_button`], [`secondary_button`], and
/// [`ghost_button`]: the brand's button sizing (8 px vertical, 20 px
/// horizontal padding) with a medium-weight label, a button role, and
/// the focus ring for when the caller makes it a tab stop.
fn pill(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .flex()
        .items_center()
        .justify_center()
        .gap_1p5()
        .px(theme::SPACE_MD)
        .py_2()
        .map(theme::plate_pill)
        .text_sm()
        .font_weight(gpui::FontWeight::MEDIUM)
        .focus_visible(focus_ring)
}

/// The mark that says a control leaves the app for the browser. Goes after
/// the label inside any button or link that opens a URL, in that control's
/// text color.
pub fn external_mark(color: u32) -> gpui::Svg {
    icon("external-link", px(12.), color)
}

/// The mark for a control that navigates within the app (to another page or
/// section), as opposed to [`external_mark`].
pub fn navigate_mark(color: u32) -> gpui::Svg {
    icon("arrow-right", px(12.), color)
}

/// Accessible default/primary action button: high-contrast neutral inverted pill.
pub fn default_button(id: impl Into<ElementId>) -> HoverBackground {
    pill_surface(
        pill(id)
            .bg(gpui::rgb(theme::bg_default_button()))
            .text_color(gpui::rgb(theme::text_on_default_button()))
            .hover(|style| style.cursor_pointer()),
        theme::bg_default_button_active(),
    )
    .hover_bg(gpui::rgb(theme::bg_default_button_hover()))
}

/// Legacy accent-filled action button; new and Settings surfaces use
/// [`default_button`] for WCAG contrast until legacy callers migrate globally.
pub fn primary_button(id: impl Into<ElementId>) -> HoverBackground {
    pill_surface(
        pill(id)
            .bg(gpui::rgb(theme::accent_fill()))
            .text_color(gpui::rgb(theme::on_accent()))
            .hover(|style| style.cursor_pointer()),
        theme::shaded(theme::accent_fill(), theme::on_accent(), true),
    )
    .hover_bg(gpui::rgb(theme::accent_fill_hover()))
}
/// Neutral pill for the second action beside a [`primary_button`]
/// (Cancel, Back, alternate sign-in): a pebble fill that darkens on hover.
pub fn secondary_button(id: impl Into<ElementId>) -> HoverBackground {
    pill_surface(
        pill(id)
            .bg(gpui::rgb(theme::bg_sidebar_pill()))
            .text_color(gpui::rgb(theme::text_primary()))
            .hover(|style| style.cursor_pointer()),
        theme::border(),
    )
    .hover_bg(gpui::rgb(theme::bg_sidebar_row_selected()))
}

/// A key named beside the control it works: one fixed height, so a row of
/// them shares a baseline with its labels whatever each one holds. A key
/// that is part of the message itself takes a `gpui::text!` label.
pub fn keycap(label: impl IntoElement) -> Div {
    div()
        .flex_none()
        .h(px(18.))
        .min_w(px(18.))
        .px(px(5.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .border_1()
        .border_color(gpui::rgb(theme::border()))
        .bg(gpui::rgb(theme::bg_input()))
        .font_family(crate::assets::FONT_MONO)
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_size(px(10.5))
        .line_height(px(16.))
        .text_color(gpui::rgb(theme::text_muted()))
        .child(label)
}

/// Text-only button for low-emphasis actions: no fill, no border, and
/// the label brightens on hover.
pub fn ghost_button(id: impl Into<ElementId>) -> HoverBackground {
    pill(id)
        .text_color(gpui::rgb(theme::text_secondary()))
        .hover(|style| {
            style
                .text_color(gpui::rgb(theme::text_primary()))
                .cursor_pointer()
        })
        .active(|style| style.bg(gpui::rgb(theme::bg_sidebar_pill())))
        .hover_bg(theme::overlay_hover())
}

/// Destructive pill (Remove, Deny): error fill with a contrasting label.
/// Raised like the other filled pills where the worn material raises its
/// keys.
/// Hovered and pressed, the fill shades away from the label, which stays
/// opaque.
pub fn danger_button(id: impl Into<ElementId>) -> HoverBackground {
    let (error, label) = (theme::status_error(), theme::on_error());
    pill_surface(
        pill(id)
            .bg(gpui::rgb(error))
            .text_color(gpui::rgb(label))
            .hover(|style| style.cursor_pointer()),
        theme::shaded(error, label, true),
    )
    .hover_bg(gpui::rgb(theme::shaded(error, label, false)))
}

/// A destructive action at rest: outlined in the error color, filled only
/// on hover. For the row that *starts* a destructive flow; the filled
/// [`danger_button`] is for the step that commits it.
pub fn danger_outline_button(id: impl Into<ElementId>) -> Stateful<Div> {
    let error = theme::status_error();
    pill(id)
        .border_1()
        .border_color(gpui::rgb(error))
        .text_color(gpui::rgb(error))
        .hover(move |style| style.bg(tint(error, 0.12)).cursor_pointer())
        .active(move |style| press_depth(style.bg(tint(error, 0.20))))
}

/// Square icon-only button with a hover plate, used in list rows and
/// toolbars. `label` is what the icon means: it names the control for
/// screen readers and shows as a quick tooltip, since the icon is the
/// only visible label.
pub fn icon_button(
    id: impl Into<ElementId>,
    name: &'static str,
    label: impl Into<SharedString>,
    size: Pixels,
    color: u32,
) -> HoverBackground {
    let label = label.into();
    icon_button_base(id, name, label.clone(), size, color).tooltip(tooltip(label, None))
}

/// [`icon_button`] for a control that fires `action`: its tooltip also
/// names the shortcut bound to it. gpui allows one tooltip per element,
/// so this is the way to add the hint, not a second `.tooltip`.
pub fn icon_button_for_action(
    id: impl Into<ElementId>,
    name: &'static str,
    label: impl Into<SharedString>,
    size: Pixels,
    color: u32,
    action: &dyn Action,
) -> HoverBackground {
    let label = label.into();
    icon_button_base(id, name, label.clone(), size, color)
        .tooltip(tooltip_for_action(label, action))
}

fn icon_button_base(
    id: impl Into<ElementId>,
    name: &'static str,
    label: impl Into<SharedString>,
    size: Pixels,
    color: u32,
) -> HoverBackground {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex_none()
        .size_7()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .focus_visible(focus_ring)
        .hover(|style| style.cursor_pointer())
        .active(|style| style.bg(gpui::rgb(theme::bg_sidebar_row_selected())))
        .tooltip_show_delay(ICON_TOOLTIP_DELAY)
        .child(icon(name, size, color))
        .hover_bg(gpui::rgb(theme::bg_sidebar_row_hover()))
}

/// On/off switch: a pill track with a knob that sits right when `on`.
/// The caller attaches `on_click`. The track is the brand accent when on
/// and the hairline colour when off, so state reads without a label.
pub fn switch(id: impl Into<ElementId>, on: bool) -> Stateful<Div> {
    switch_track(on)
        .id(id)
        .role(Role::Switch)
        .aria_toggled(if on {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
        .focus_visible(focus_ring)
        .hover(|style| style.cursor_pointer().opacity(0.9))
        .active(|style| style.opacity(0.8))
}

/// A labeled checkbox row. The caller supplies its tab index and click/key
/// handlers, so mouse and keyboard activation share the same state change.
/// The box's fill cross-fades and the check scales in over
/// [`motion::TOGGLE`].
pub fn checkbox(
    id: impl Into<ElementId>,
    checked: bool,
    label: impl Into<SharedString>,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .role(Role::CheckBox)
        .aria_label(label.clone())
        .aria_toggled(if checked {
            gpui::Toggled::True
        } else {
            gpui::Toggled::False
        })
        .flex()
        .items_center()
        .gap_2()
        .py_1()
        .rounded(theme::RADIUS_SM)
        .text_sm()
        .text_color(gpui::rgb(theme::text_primary()))
        .focus_visible(focus_ring)
        .hover(|style| style.cursor_pointer())
        .active(|style| style.opacity(0.85))
        .child(checkbox_mark(checked))
        .child(label)
}

/// The visual mark alone, for a compact selection control whose hit area is
/// larger than the mark. The enclosing element owns the role and input handling.
/// Its fill cross-fades and the check scales in over [`motion::TOGGLE`].
pub fn checkbox_mark(checked: bool) -> AnyElement {
    let unchecked_border: Hsla = gpui::rgb(theme::text_muted()).into();
    let unchecked_fill: Hsla = gpui::rgb(theme::bg_input()).into();
    let accent = accent();
    motion::animated(
        "checkbox-mark",
        if checked { 1. } else { 0. },
        motion::TOGGLE,
        move |checked| {
            let scale = 0.6 + 0.4 * checked;
            div()
                .flex_none()
                .size(px(18.))
                .rounded(px(4.))
                .border_1()
                .border_color(motion::mix(unchecked_border, accent, checked))
                .bg(motion::mix(unchecked_fill, accent, checked))
                .flex()
                .items_center()
                .justify_center()
                .when(checked > 0., |square| {
                    square.child(div().flex().opacity(checked).child(
                        icon("check", px(14.), theme::on_accent()).with_transformation(
                            gpui::Transformation::scale(gpui::size(scale, scale)),
                        ),
                    ))
                })
                .into_any_element()
        },
    )
    .into_any_element()
}

/// How far a [`switch`] knob travels: the track's width, less its padding
/// and the knob.
const KNOB_TRAVEL: Pixels = px(34. - 2. * 3. - 14.);

/// The look of a [`switch`] without its role or input, for a row that is
/// itself the control, such as a switch item in a popup menu. Its knob
/// slides and its track cross-fades over [`motion::TOGGLE`], reversing
/// from wherever it is; it is still when it first appears. The enclosing
/// element's id keys the motion.
pub fn switch_track(on: bool) -> Div {
    let off_track: Hsla = gpui::rgb(theme::bg_sidebar_row_selected()).into();
    let on_track = accent();
    let knob_off: Hsla = gpui::rgb(theme::switch_knob_off()).into();
    let knob_on: Hsla = gpui::rgb(theme::on_accent()).into();
    div()
        .flex_none()
        .w(px(34.))
        .h(px(20.))
        .rounded_full()
        .child(motion::animated(
            "switch-knob",
            if on { 1. } else { 0. },
            motion::TOGGLE,
            move |on| {
                div()
                    .size_full()
                    .p(px(3.))
                    .rounded_full()
                    .bg(motion::mix(off_track, on_track, on))
                    .flex()
                    .items_center()
                    .child(
                        motion::shifted(
                            div()
                                .debug_selector(|| "switch-knob".into())
                                .size(px(14.))
                                .rounded_full()
                                .bg(motion::mix(knob_off, knob_on, on))
                                .shadow_2xs(),
                        )
                        .offset(gpui::point(KNOB_TRAVEL * on, px(0.))),
                    )
                    .into_any_element()
            },
        ))
}

/// Small status pill beside a card's title (an integration's availability,
/// a paired computer's update state). `color` tints only the label.
pub fn status_badge(label: impl Into<SharedString>, color: u32) -> Div {
    let label = label.into();
    div()
        .flex_none()
        .px_2()
        .py_0p5()
        .rounded_full()
        .bg(gpui::rgb(theme::bg_sidebar_pill()))
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(gpui::rgb(color))
        .child(label)
}

/// Space between a title and the line of description under it.
pub const TITLE_GAP: Pixels = px(2.);

/// A title with a line of description under it, as Settings rows and cards
/// set them: 14 px semibold over 12 px muted, each at a tighter leading
/// than gpui's default so the pair reads as one label.
pub fn title_and_description(title: impl IntoElement, description: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(TITLE_GAP)
        .min_w_0()
        .child(card_title(title))
        .child(card_description(description))
}

/// The title of [`title_and_description`], for a card that stacks the two
/// itself.
pub fn card_title(title: impl IntoElement) -> Div {
    div()
        .text_sm()
        .line_height(gpui::relative(1.3))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(gpui::rgb(theme::text_primary()))
        .child(title)
}

/// The description of [`title_and_description`].
pub fn card_description(description: impl IntoElement) -> Div {
    div()
        .text_xs()
        .line_height(gpui::relative(1.35))
        .text_color(gpui::rgb(theme::text_muted()))
        .child(description)
}

/// Card chrome for a settings-style row: padded elevated surface with a
/// subtle border.
pub fn card_row() -> Div {
    div()
        .p_4()
        .rounded(theme::RADIUS_LG)
        .bg(gpui::rgb(theme::bg_elevated()))
        .border_1()
        .border_color(gpui::rgb(theme::border_subtle()))
}

/// One card holding rows that belong together, split by hairlines: a
/// setting and its details, or a list. Each row brings its own layout; the
/// card supplies the padding and the lines.
pub fn card_stack(rows: impl IntoIterator<Item = AnyElement>) -> Div {
    let mut card = div()
        .flex()
        .flex_col()
        .rounded(theme::RADIUS_LG)
        .bg(gpui::rgb(theme::bg_elevated()))
        .border_1()
        .border_color(gpui::rgb(theme::border_subtle()));
    for (index, row) in rows.into_iter().enumerate() {
        card = card.child(
            div()
                .px_4()
                .py_3()
                .when(index > 0, |row| {
                    row.border_t_1().border_color(gpui::rgb(theme::border()))
                })
                .child(row),
        );
    }
    card
}

/// Frame around a [`super::text_input::TextInput`]. The explicit text
/// color matters: the input inherits the ambient color, which renders
/// near-black on the dark field without it. The border takes the accent
/// while the input inside has keyboard focus.
pub fn input_frame() -> Div {
    div()
        .px_3()
        .py_2()
        .rounded(theme::RADIUS_MD)
        .bg(gpui::rgb(theme::bg_input()))
        .border_1()
        .border_color(gpui::rgb(theme::border()))
        .in_focus(|style| style.border_color(gpui::rgb(theme::accent())))
        .text_color(gpui::rgb(theme::text_primary()))
}

/// What a [`banner`] reports. The tone picks the icon and the hue of its
/// tile; the card itself stays neutral.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// Something failed or is blocked.
    Error,
    /// Something needs attention before it fails.
    Warning,
    /// Feedback without a severity of its own, such as a page that opened.
    Info,
}

impl Tone {
    fn icon(self) -> &'static str {
        match self {
            Tone::Error => "circle-alert",
            Tone::Warning => "triangle-alert",
            Tone::Info => "info",
        }
    }

    fn hue(self) -> u32 {
        match self {
            Tone::Error => theme::status_error(),
            Tone::Warning => theme::status_warning(),
            Tone::Info => theme::text_muted(),
        }
    }
}

/// Full-width status message: a neutral card with the tone's icon on a
/// tinted tile, then the message. Callers add any actions as further
/// children; they line up at the end. Status colors stay on the tile, so
/// the message keeps the body contrast of the surface it sits on.
pub fn banner(tone: Tone, message: impl IntoElement) -> Div {
    div()
        .debug_selector(|| "banner".into())
        .flex()
        .items_center()
        .gap_2p5()
        .px_3()
        .py_2p5()
        .rounded(theme::RADIUS_LG)
        .bg(gpui::rgb(theme::bg_elevated()))
        .border_1()
        .border_color(gpui::rgb(theme::border()))
        .text_sm()
        .text_color(gpui::rgb(theme::text_primary()))
        .child(tone_tile(tone))
        .child(div().flex_1().min_w_0().child(message))
}

/// The tone's icon on a small tile tinted with its hue, lighter at the
/// top on dark and deeper at the bottom on light, so it reads as lit
/// from above in both themes. Info stays a whisper.
fn tone_tile(tone: Tone) -> Div {
    let hue = tone.hue();
    let (top, bottom, edge) = match (tone, theme::is_light()) {
        (Tone::Info, false) => (0.14, 0.05, 0.22),
        (Tone::Info, true) => (0.06, 0.12, 0.2),
        (_, false) => (0.24, 0.08, 0.3),
        (_, true) => (0.07, 0.14, 0.26),
    };
    div()
        .flex_none()
        .size_7()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::RADIUS_SM)
        .bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(tint(hue, top), 0.),
            gpui::linear_color_stop(tint(hue, bottom), 1.),
        ))
        .border_1()
        .border_color(tint(hue, edge))
        .child(icon(tone.icon(), px(15.), hue))
}

/// `color` at `alpha` opacity.
fn tint(color: u32, alpha: f32) -> Hsla {
    let mut color: Hsla = gpui::rgb(color).into();
    color.a = alpha;
    color
}

/// Transient notice: a soft surface with a leading icon and a close
/// button, for news the user can dismiss. A [`banner`] stays until its
/// cause is resolved.
pub fn notice(
    id: impl Into<ElementId>,
    text: SharedString,
    on_close: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    notice_frame(
        id,
        div().flex_1().min_w_0().line_clamp(2).child(text),
        on_close,
    )
}

/// Tallest an opened [`expandable_notice`] grows before its message scrolls.
const NOTICE_OPEN_HEIGHT: Pixels = px(240.);

/// A [`notice`] whose message may run long, such as a failure followed by
/// a server's error output. Folded, it shows the message's first line, at
/// most two lines tall, with a chevron when more follows; pressing the
/// message opens all of it, scrolling past [`NOTICE_OPEN_HEIGHT`], and
/// folds it again. A one-line message folded looks like any other notice.
///
/// gpui clamps each line of a text separately, so the folded state keeps
/// to the first line itself: a server's output would otherwise show every
/// line and grow the notice without bound.
pub fn expandable_notice(
    id: impl Into<ElementId>,
    message_id: impl Into<ElementId>,
    text: SharedString,
    expanded: bool,
    on_toggle: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    on_close: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    let full = text.trim_end();
    let first_line = full.split('\n').next().unwrap_or_default();
    let has_more = first_line.len() < full.len();
    let shown = if expanded || !has_more {
        text.clone()
    } else {
        SharedString::from(first_line.to_owned())
    };
    let message = div()
        .id(message_id)
        .debug_selector(|| "notice-message".into())
        .role(Role::Button)
        .aria_label(text)
        .aria_expanded(expanded)
        .flex_1()
        .min_w_0()
        .flex()
        .items_start()
        .gap_1p5()
        .rounded(theme::RADIUS_SM)
        .focus_visible(focus_ring)
        .hover(|style| style.cursor_pointer())
        .on_click(on_toggle)
        .child(
            div()
                .id("notice-text")
                .flex_1()
                .min_w_0()
                .map(|body| {
                    if expanded {
                        body.max_h(NOTICE_OPEN_HEIGHT).overflow_y_scroll()
                    } else {
                        body.line_clamp(2)
                    }
                })
                .child(shown),
        )
        .when(has_more, |message| {
            message.child(
                div()
                    .debug_selector(|| "notice-more".into())
                    .flex_none()
                    .mt(px(3.))
                    .child(motion::chevron(
                        "notice-more-chevron",
                        expanded,
                        px(12.),
                        theme::text_muted(),
                    )),
            )
        });
    notice_frame(id, message, on_close)
        // Opened, the icon and close button stay at the top, and the
        // message keeps its own wheel: the transcript behind it must not
        // scroll as well.
        .when(expanded, |notice| {
            notice
                .items_start()
                .on_scroll(|_, _, cx| cx.stop_propagation())
        })
}

fn notice_frame(
    id: impl Into<ElementId>,
    message: impl IntoElement,
    on_close: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
) -> Div {
    div()
        .debug_selector(|| "notice".into())
        .flex()
        .items_center()
        .gap_2()
        .pl_3()
        .pr_1p5()
        .py_1p5()
        .rounded(theme::RADIUS_MD)
        .bg(gpui::rgb(theme::bg_elevated()))
        .border_1()
        .border_color(gpui::rgb(theme::border()))
        .shadow_sm()
        .text_sm()
        .text_color(gpui::rgb(theme::text_primary()))
        .child(icon("zap", ROW_ICON, theme::status_warning()))
        .child(message)
        .child(
            icon_button(
                id,
                "x",
                super::i18n::tr("native-dismiss"),
                px(12.),
                theme::text_muted(),
            )
            .on_click(on_close),
        )
}

/// Icon size in a popup menu row or an [`icon_button`] in a list row.
pub const ROW_ICON: Pixels = px(14.);

// ---- Dialogs --------------------------------------------------------------

/// How far a dialog card rises as it opens.
const DIALOG_RISE: Pixels = px(8.);

/// The dimmed layer behind a modal card. Put it first inside the dialog's
/// full-window backdrop, which keeps the pointer handling and centers the
/// card: the scrim fades in over [`motion::ENTER`] on its own, so the
/// card's fade is not multiplied by it. A dialog closes at once.
pub fn dialog_scrim() -> impl IntoElement {
    use gpui::AnimationExt as _;
    div()
        .absolute()
        .inset_0()
        .bg(theme::scrim())
        .with_animation("dialog-scrim", motion::ENTER.animation(), |scrim, shown| {
            scrim.opacity(shown)
        })
}

/// A modal card arriving: it fades in and rises from 8 px below over
/// [`motion::ENTER`]. Layout uses its resting place throughout, and it
/// takes keys and focus from its first frame.
pub fn dialog_card<E: IntoElement + Styled + 'static>(card: E) -> impl IntoElement {
    motion::slide_in(
        card,
        "dialog-card",
        motion::ENTER,
        gpui::point(px(0.), DIALOG_RISE),
    )
}

// ---- Tooltips -------------------------------------------------------------

/// Small label shown above the pointer after gpui's hover delay, with an
/// optional fixed shortcut hint. It fades in over [`motion::REVEAL`] and
/// goes at once. Attach with `.tooltip(widgets::tooltip(..))`.
/// Prefer [`tooltip_for_action`] when the control fires an action: that
/// reads the live keymap instead of a literal that a rebind would outdate.
pub fn tooltip(
    label: impl Into<SharedString>,
    shortcut: Option<&'static str>,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    move |window, cx| {
        let label = label.clone();
        cx.new(|_| Tooltip {
            label,
            shortcut: shortcut.map(SharedString::from),
            pointer: window.mouse_position(),
        })
        .into()
    }
}

/// A tooltip whose shortcut hint is whatever `action` is bound to right
/// now, resolved when the tooltip shows. No hint when it is unbound.
pub fn tooltip_for_action(
    label: impl Into<SharedString>,
    action: &dyn Action,
) -> impl Fn(&mut Window, &mut App) -> AnyView + 'static {
    let label = label.into();
    let action = action.boxed_clone();
    move |window, cx| {
        let label = label.clone();
        let shortcut = window
            .highest_precedence_binding_for_action(&*action)
            .map(|binding| SharedString::from(format_keystrokes(binding.keystrokes())));
        let pointer = window.mouse_position();
        cx.new(|_| Tooltip {
            label,
            shortcut,
            pointer,
        })
        .into()
    }
}

/// Render a chord the way the platform writes it: symbols on macOS
/// (`⌘⇧N`), words elsewhere (`Ctrl+Shift+N`). Multi-stroke chords are
/// separated by a space.
pub fn format_keystrokes(keystrokes: &[gpui::KeybindingKeystroke]) -> String {
    keystrokes
        .iter()
        .map(format_keystroke)
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_keystroke(keystroke: &gpui::KeybindingKeystroke) -> String {
    format_key(keystroke.modifiers(), keystroke.key())
}

/// Render a stored portable sequence with the same labels as live tooltips.
pub(super) fn shortcut_label(sequence: &str) -> String {
    match crate::shortcuts::parse_sequence(sequence) {
        Ok(keys) => keys
            .iter()
            .map(|k| format_key(&k.modifiers, &k.key))
            .collect::<Vec<_>>()
            .join(" "),
        Err(_) => sequence.to_owned(),
    }
}

fn format_key(modifiers: &gpui::Modifiers, key: &str) -> String {
    let mut out = String::new();
    if cfg!(target_os = "macos") {
        if modifiers.control {
            out.push('⌃');
        }
        if modifiers.alt {
            out.push('⌥');
        }
        if modifiers.shift {
            out.push('⇧');
        }
        if modifiers.platform {
            out.push('⌘');
        }
        out.push_str(&key_glyph(key));
    } else {
        let mut parts = Vec::new();
        if modifiers.control {
            parts.push(super::i18n::tr("native-key-control").to_string());
        }
        if modifiers.alt {
            parts.push(super::i18n::tr("native-key-alt").to_string());
        }
        if modifiers.shift {
            parts.push(super::i18n::tr("native-key-shift").to_string());
        }
        if modifiers.platform {
            parts.push(super::i18n::tr("native-key-platform").to_string());
        }
        parts.push(key_glyph(key));
        out = parts.join("+");
    }
    out
}

fn key_glyph(key: &str) -> String {
    match key {
        "escape" => super::i18n::tr("native-key-escape").to_string(),
        "enter" => "↵".to_string(),
        "backspace" => "⌫".to_string(),
        "delete" => "⌦".to_string(),
        "tab" => "⇥".to_string(),
        "space" => super::i18n::tr("native-key-space").to_string(),
        "up" => "↑".to_string(),
        "down" => "↓".to_string(),
        "left" => "←".to_string(),
        "right" => "→".to_string(),
        "pageup" => super::i18n::tr("native-key-pageup").to_string(),
        "pagedown" => super::i18n::tr("native-key-pagedown").to_string(),
        "home" => super::i18n::tr("native-key-home").to_string(),
        "end" => super::i18n::tr("native-key-end").to_string(),
        key if key.chars().count() == 1 => key.to_uppercase(),
        key => key.to_string(),
    }
}

struct Tooltip {
    label: SharedString,
    shortcut: Option<SharedString>,
    /// Where the pointer was when the tooltip showed, in window coordinates.
    pointer: Point<Pixels>,
}

/// Space between the pointer and a tooltip above it.
const TOOLTIP_GAP: Pixels = px(16.);
/// Space below the pointer when a tooltip flips under it, enough to clear
/// the cursor's arrow.
const TOOLTIP_CURSOR_CLEARANCE: Pixels = px(20.);

impl Render for Tooltip {
    fn render(&mut self, _window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        // gpui puts a tooltip's corner just past the pointer, where the
        // cursor covers it. The view stays zero-sized there and anchors the
        // label at the pointer itself: centered, 16 px above it.
        // The transparent padding holds both gaps, and `anchored` fits the
        // padded box, so it flips below (`TOOLTIP_CURSOR_CLEARANCE` under
        // the pointer) when the whole box has no room above, and slides
        // inside the window at the sides. A hoverable tooltip must not
        // reuse this root: gpui keeps one shown while its root is hovered.
        let label = div()
            .debug_selector(|| "tooltip".into())
            .flex()
            .items_center()
            .gap_2()
            .px_2()
            .py_1()
            .rounded(theme::RADIUS_SM)
            .bg(gpui::rgb(theme::bg_elevated()))
            .border_1()
            .border_color(gpui::rgb(theme::border()))
            .shadow_md()
            .text_xs()
            .text_color(gpui::rgb(theme::text_primary()))
            .child(self.label.clone())
            .children(self.shortcut.clone().map(|keys| {
                div()
                    .px_1()
                    .rounded(px(4.))
                    .bg(gpui::rgb(theme::bg_sidebar_pill()))
                    .font_family(crate::assets::FONT_MONO)
                    .text_color(gpui::rgb(theme::text_secondary()))
                    .child(keys)
            }));
        div().child(
            anchored()
                .position(self.pointer)
                .anchor(Anchor::BottomCenter)
                .child(
                    div()
                        .pt(TOOLTIP_CURSOR_CLEARANCE)
                        .pb(TOOLTIP_GAP)
                        .child(motion::fade_in(
                            label,
                            ElementId::NamedInteger("tooltip".into(), cx.entity_id().as_u64()),
                        )),
                ),
        )
    }
}

// ---- Copy feedback --------------------------------------------------------

/// Redraw `view`, or the whole window when the button has no view.
fn repaint(view: Option<gpui::EntityId>, window: &mut Window, cx: &mut App) {
    match view {
        Some(view) => cx.notify(view),
        None => window.refresh(),
    }
}

/// How long a copy button reads "Copied".
const COPIED_FOR: Duration = Duration::from_millis(1400);

thread_local! {
    /// The copy button pressed most recently and when. One slot is enough:
    /// a second copy replaces the first, which is what the eye expects.
    static COPIED: RefCell<Option<(ElementId, Instant)>> = const { RefCell::new(None) };
}

fn copied_recently(id: &ElementId) -> bool {
    COPIED.with(|slot| {
        slot.borrow()
            .as_ref()
            .is_some_and(|(copied, at)| copied == id && at.elapsed() < COPIED_FOR)
    })
}

/// Small "Copy" button that writes `text` to the clipboard and reads
/// "Copied" with a check for a moment afterwards. The swap keeps the same
/// height, so a transcript row does not need re-measuring. The button
/// paints itself hidden until its `group` is hovered when `reveal` is set.
pub fn copy_button(
    id: impl Into<ElementId>,
    text: SharedString,
    reveal: Option<&SharedString>,
    view: Option<gpui::EntityId>,
) -> super::motion::HoverBackground {
    let id = id.into();
    let copied = copied_recently(&id);
    let click_id = id.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(super::i18n::tr("common-copy"))
        .flex()
        .items_center()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded(theme::RADIUS_SM)
        .text_xs()
        .text_color(gpui::rgb(if copied {
            theme::status_success()
        } else {
            theme::text_muted()
        }))
        .when_some(reveal, |button, group| {
            button
                .opacity(if copied { 1. } else { 0. })
                .group_hover(group.clone(), |style| style.opacity(1.))
        })
        .focus_visible(focus_ring)
        .hover(|style| {
            style
                .text_color(gpui::rgb(theme::text_secondary()))
                .cursor_pointer()
        })
        .active(|style| style.bg(gpui::rgb(theme::bg_sidebar_pill())))
        .on_click(move |_event, window, cx: &mut App| {
            cx.stop_propagation();
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.to_string()));
            COPIED.with(|slot| *slot.borrow_mut() = Some((click_id.clone(), Instant::now())));
            // Repaint the view that owns the button; a whole-window refresh
            // would throw away every cached view in it.
            repaint(view, window, cx);
            // One more paint after the label reverts; no polling between.
            window
                .spawn(cx, async move |cx| {
                    cx.background_executor().timer(COPIED_FOR).await;
                    cx.update(|window, cx| repaint(view, window, cx)).ok();
                })
                .detach();
        })
        .child(icon(
            if copied { "check" } else { "copy" },
            px(12.),
            if copied {
                theme::status_success()
            } else {
                theme::text_secondary()
            },
        ))
        .child(super::i18n::tr(if copied {
            "common-copied"
        } else {
            "common-copy"
        }))
        .hover_bg(theme::overlay_hover())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Bounds, Modifiers, TestAppContext, VisualTestContext, size};

    const WINDOW: gpui::Size<Pixels> = size(px(400.), px(300.));

    /// Buttons against the top, left, and right edges of the window, one
    /// well inside it, and one with a two-line label and a shortcut.
    struct Host;

    impl Render for Host {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let button = |id: &'static str, label: &'static str, shortcut| {
                div()
                    .id(id)
                    .debug_selector(move || id.into())
                    .absolute()
                    .size_6()
                    .tooltip(tooltip(label, shortcut))
            };
            div()
                .size_full()
                .child(button("top", "Settings", None).top_0().left(px(100.)))
                .child(
                    button("middle", "Settings", None)
                        .top(px(200.))
                        .left(px(100.)),
                )
                .child(
                    button("left", "Toggle sidebar", None)
                        .top(px(200.))
                        .left_0(),
                )
                .child(
                    button("right", "Toggle sidebar", None)
                        .top(px(200.))
                        .right_0(),
                )
                .child(
                    button("multiline", "Queue message\nafter this run", Some("↵"))
                        .top(px(200.))
                        .left(px(200.)),
                )
        }
    }

    fn setup(cx: &mut TestAppContext) -> &mut VisualTestContext {
        let (_, cx) = cx.add_window_view(|_, _| Host);
        cx.simulate_resize(WINDOW);
        cx.run_until_parked();
        cx
    }

    /// Hover the middle of `selector` until its tooltip shows. Returns the
    /// tooltip's bounds and the pointer, after checking that the tooltip
    /// lies inside the window.
    fn hover(
        cx: &mut VisualTestContext,
        selector: &'static str,
    ) -> (Bounds<Pixels>, Point<Pixels>) {
        let pointer = cx.debug_bounds(selector).expect("button").center();
        cx.simulate_mouse_move(pointer, None, Modifiers::default());
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        let tooltip = cx.debug_bounds("tooltip").expect("tooltip");
        assert!(
            tooltip.left() >= px(0.)
                && tooltip.top() >= px(0.)
                && tooltip.right() <= WINDOW.width
                && tooltip.bottom() <= WINDOW.height,
            "the tooltip {tooltip:?} lies inside the window"
        );
        (tooltip, pointer)
    }

    /// Whether two positions match to within gpui's whole-pixel rounding.
    fn near(a: Pixels, b: Pixels) -> bool {
        (a - b).abs() <= px(0.5)
    }

    #[gpui::test]
    fn a_tooltip_sits_centered_above_the_pointer(cx: &mut TestAppContext) {
        let cx = setup(cx);
        for selector in ["middle", "multiline"] {
            let (tooltip, pointer) = hover(cx, selector);
            assert!(
                near(tooltip.bottom(), pointer.y - px(16.)),
                "{selector}: the tooltip {tooltip:?} is the gap above the pointer {pointer:?}"
            );
            assert!(
                near(tooltip.center().x, pointer.x),
                "{selector}: the tooltip {tooltip:?} is centered on the pointer {pointer:?}"
            );
        }
    }

    #[gpui::test]
    fn without_room_above_a_tooltip_flips_below_the_cursor(cx: &mut TestAppContext) {
        let cx = setup(cx);
        let (tooltip, pointer) = hover(cx, "top");
        assert!(
            near(tooltip.top(), pointer.y + TOOLTIP_CURSOR_CLEARANCE),
            "the tooltip {tooltip:?} is the clearance below the pointer {pointer:?}"
        );
    }

    #[gpui::test]
    fn at_the_sides_a_tooltip_stays_above_the_pointer_inside_the_window(cx: &mut TestAppContext) {
        let cx = setup(cx);
        for selector in ["left", "right"] {
            let (tooltip, pointer) = hover(cx, selector);
            assert!(
                near(tooltip.bottom(), pointer.y - px(16.)),
                "{selector}: the tooltip {tooltip:?} is the gap above the pointer {pointer:?}"
            );
        }
    }

    /// A lone switch and checkbox the test turns on and off.
    struct Toggles {
        on: bool,
    }

    impl Render for Toggles {
        fn render(
            &mut self,
            _window: &mut Window,
            _cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            div()
                .size_full()
                .p(px(20.))
                .child(switch("test-switch", self.on))
                .child(checkbox("test-checkbox", self.on, "Check"))
        }
    }

    /// A switch turned back mid-flight reverses from where its knob is
    /// instead of jumping to an end, settles, and then asks for no more
    /// frames. It is still when it first appears, and reduced motion moves
    /// it at once.
    #[gpui::test]
    fn a_switch_reversed_mid_flight_turns_back_from_its_knob(cx: &mut TestAppContext) {
        let start = Instant::now();
        motion::set_test_now(Some(start));
        cx.update(|cx| cx.set_reduce_motion(false));
        let (host, cx) = cx.add_window_view(|_, _| Toggles { on: false });
        cx.run_until_parked();
        let knob =
            |cx: &mut VisualTestContext| cx.debug_bounds("switch-knob").expect("knob").left();
        let frames =
            |cx: &mut VisualTestContext| cx.update(|window, cx| window.simulate_next_frame(cx));
        let frame_at = |at: Instant, cx: &mut VisualTestContext| {
            motion::set_test_now(Some(at));
            cx.update(|window, cx| {
                window.simulate_next_frame(cx);
            });
            cx.run_until_parked();
        };
        let turn = |on: bool, cx: &mut VisualTestContext| {
            host.update(cx, |host, cx| {
                host.on = on;
                cx.notify();
            });
            cx.run_until_parked();
        };
        let off = knob(cx);
        assert_eq!(frames(cx), 0, "a switch is still when it first appears");

        turn(true, cx);
        assert_eq!(knob(cx), off, "the knob sets out from where it is");
        frame_at(start + motion::TOGGLE.settle / 3, cx);
        let partway = knob(cx);
        assert!(
            off < partway && partway < off + KNOB_TRAVEL,
            "the knob {partway:?} is on its way from {off:?}"
        );

        turn(false, cx);
        assert_eq!(knob(cx), partway, "turning back starts from the knob");
        frame_at(
            start + motion::TOGGLE.settle / 3 + motion::TOGGLE.settle / 4,
            cx,
        );
        let returning = knob(cx);
        assert!(
            off < returning && returning < partway,
            "the knob {returning:?} heads back from {partway:?}"
        );
        frame_at(start + motion::TOGGLE.settle * 2, cx);
        assert_eq!(knob(cx), off);
        assert_eq!(frames(cx), 0, "a settled switch asks for no frames");

        cx.update(|_, cx| cx.set_reduce_motion(true));
        turn(true, cx);
        assert_eq!(knob(cx), off + KNOB_TRAVEL, "reduced motion moves at once");
        assert_eq!(frames(cx), 0);
        motion::set_test_now(None);
    }
}
