//! What sits around the composer and the menus its controls open: a
//! conversation's frame and its strip (the integrations that are on, the
//! permission mode, the context bar and Compact), the permissions popover,
//! the integrations list, and `+`'s menu and attach popover.

use gpui::{Context, Div, IntoElement, SharedString, Window, div, prelude::*, px, relative};
use maple_agent::agent::AgentPermissionMode;

use super::composer::{
    ComposerControl, ContextLevel, composer_shadow, mode_chip_label, mode_icon, mode_label,
    mode_note, vim_mark, whole_percent,
};
use super::{ChatPopup, ChatScreen, OpenSettingsSection, Section};
use crate::ui::i18n::{MessageCache, tr, tr_args};
use crate::ui::icons::{icon, spinner_with_id};
use crate::ui::morph_text::morph_text;
use crate::ui::motion::{self, HoverBg as _};
use crate::ui::popup::{Menu, MenuItem, Placement};
use crate::ui::theme;
use crate::ui::typography;
use crate::ui::widgets;

/// The frame's top strip, which carries the task's state.
const STRIP_HEIGHT: gpui::Pixels = px(38.);
/// The frame's padding around the box, its 1 px line included: the box
/// keeps the transcript's width while the frame reaches past it.
const FRAME_INSET: gpui::Pixels = px(5.);
/// Concentric with the box: its radius plus the inset.
const FRAME_RADIUS: gpui::Pixels = px(29.);
/// A strip button: smaller than the box's chips, as quiet as text.
const STRIP_BUTTON_RADIUS: gpui::Pixels = px(9.);
/// The context bar's track.
const METER_WIDTH: f32 = 56.;

/// The permission modes, in the order the segmented control lays them out.
const MODES: [AgentPermissionMode; 3] = [
    AgentPermissionMode::ReadOnly,
    AgentPermissionMode::Auto,
    AgentPermissionMode::FullAccess,
];

/// The narrowest the menus holding the permissions switch get.
const PERMISSIONS_MENU_WIDTH: gpui::Pixels = px(340.);

/// What a mode's note says, its last two words held together, so a note
/// that has to wrap never leaves a word alone on its last line.
fn mode_note_text(messages: &MessageCache, mode: AgentPermissionMode) -> SharedString {
    messages.computed("chat-mode-note", mode.as_str(), || {
        typography::keep_last_words_together(&tr(mode_note(mode)))
    })
}

/// The notes of a change on its way, which say what mode holds meanwhile.
const PENDING_NOTES: [&str; 2] = ["chat-mode-changing-note", "chat-mode-changing-between-note"];

/// A note naming `mode`, such as one of [`PENDING_NOTES`], formatted once
/// per mode and language, not on every frame.
fn note_with_mode(
    messages: &MessageCache,
    key: &'static str,
    mode: AgentPermissionMode,
) -> SharedString {
    messages.computed(key, mode.as_str(), || {
        tr_args(key, [("mode", tr(mode_label(mode)).to_string().into())])
    })
}

/// The id of the permission modes' row in a menu.
const MODE_ROW: &str = "mode-control";

/// A segment of the permission modes' control.
fn mode_segment_id(mode: AgentPermissionMode) -> &'static str {
    match mode {
        AgentPermissionMode::ReadOnly => "mode-readOnly",
        AgentPermissionMode::Auto => "mode-auto",
        AgentPermissionMode::FullAccess => "mode-fullAccess",
    }
}

/// Wide enough that every mode's note sits on one line, in whatever
/// language, so picking a mode never re-wraps its note or resizes the
/// menu. The menu still never outgrows the window; only there does a note
/// wrap.
fn permissions_menu_width(
    window: &Window,
    messages: &MessageCache,
    cache: &PermissionsWidth,
) -> gpui::Pixels {
    // Measured once per locale and text size, not on every render.
    let key = (crate::ui::i18n::current_locale(), window.rem_size());
    if let Some((measured, width)) = &*cache.borrow()
        && *measured == key
    {
        return *width;
    }
    let width = measure_permissions_menu(window, messages);
    *cache.borrow_mut() = Some((key, width));
    width
}

/// The permissions menus' width with the locale and rem size it was
/// measured at.
pub(super) type PermissionsWidth = std::cell::RefCell<
    Option<(
        (fluent_templates::LanguageIdentifier, gpui::Pixels),
        gpui::Pixels,
    )>,
>;

/// A value worked out from `key`, kept until `key` changes, so a render
/// reads it rather than formatting it again.
pub(super) struct Remembered<K, V>(std::cell::RefCell<Option<(K, V)>>);

impl<K, V> Default for Remembered<K, V> {
    fn default() -> Self {
        Self(std::cell::RefCell::new(None))
    }
}

impl<K: PartialEq, V: Clone> Remembered<K, V> {
    fn get(&self, key: K, make: impl FnOnce() -> V) -> V {
        if let Some((known, value)) = &*self.0.borrow()
            && *known == key
        {
            return value.clone();
        }
        let value = make();
        *self.0.borrow_mut() = Some((key, value.clone()));
        value
    }
}

/// The strip's words, written again only when what they say changes (the
/// counts, the integrations on, or the language), not on every render.
#[derive(Default)]
pub(super) struct StripWords {
    context: Remembered<(Locale, u64, u64), ContextWords>,
    integrations: Remembered<IntegrationsShown, SharedString>,
    count: Remembered<usize, SharedString>,
}

type Locale = fluent_templates::LanguageIdentifier;

/// What the integrations' tooltip says it from: the language, how many are
/// on and their names, and whether any could be.
type IntegrationsShown = (Locale, usize, SharedString, bool);

/// How full the window is, in the bar's words.
#[derive(Clone)]
struct ContextWords {
    /// `48%`.
    percent: SharedString,
    /// The bar's name and tooltip, which say near the limit that it is.
    label: SharedString,
}

/// The permissions menus' width: the widest mode note on one line.
fn measure_permissions_menu(window: &Window, messages: &MessageCache) -> gpui::Pixels {
    // The note's `text_xs`, in the app's body face.
    let font_size = gpui::rems(0.75).to_pixels(window.rem_size());
    // A change on its way shows its own note there instead.
    let pending = PENDING_NOTES
        .iter()
        .flat_map(|key| MODES.map(|mode| note_with_mode(messages, key, mode)));
    let widest = MODES
        .iter()
        .map(|mode| mode_note_text(messages, *mode))
        .chain(pending)
        .map(|note| {
            typography::single_line_width(window, &note, crate::assets::FONT_BODY, font_size)
        })
        .fold(px(0.), |widest, width| widest.max(width));
    // Each side: the panel's 1 px border and 4 px padding, then the note's
    // 10 px. And a pixel spare, rounded up, so layout rounding never wraps
    // the note.
    (widest + px(2. * (1. + 4. + 10.) + 1.))
        .ceil()
        .max(PERMISSIONS_MENU_WIDTH)
}

/// A page of the new task's `+` menu beyond its first.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AddPage {
    Integrations,
}

/// The `+` menu's Integrations row while there are none to switch: it goes
/// to Settings, and says so in its tooltip and to a screen reader.
fn setup_hint(row: gpui::Stateful<Div>) -> gpui::Stateful<Div> {
    row.tooltip(widgets::tooltip(tr("chat-setup-integrations"), None))
        .aria_description(tr("chat-setup-integrations"))
}

/// The `+` menu's Attach row, which also takes files dropped on the box,
/// as its tooltip and a screen reader say.
fn attach_hint(row: gpui::Stateful<Div>) -> gpui::Stateful<Div> {
    row.tooltip(widgets::tooltip(tr("chat-attach-drop-hint"), None))
        .aria_description(tr("chat-attach-drop-hint"))
}

/// A conversation's attach well, which takes files dropped on it too, as
/// it says under its name and to a screen reader.
fn drop_hint(row: gpui::Stateful<Div>) -> gpui::Stateful<Div> {
    row.aria_description(tr("chat-attach-or-drop"))
}

/// The attach well's title: its name, shown and read aloud alike, so a
/// screen reader, Voice Control and Cua find the words on screen.
fn well_title() -> gpui::Text {
    gpui::text!(tr("chat-attach"))
}

/// `tokens` of a `limit`-token window as the bar writes it: whole percent
/// rounded down, and `<1%` for a sliver rather than a misleading zero.
pub(super) fn format_percent(tokens: u64, limit: u64) -> String {
    match whole_percent(tokens, limit) {
        0 if tokens > 0 && limit > 0 => "<1%".to_string(),
        percent => format!("{percent}%"),
    }
}

/// How much the strip's controls say in words: a narrow window drops the
/// integrations' word, then the context bar's percentage, then the mode's
/// name. Their tooltips and accessible names still say it all.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum StripFit {
    #[default]
    Full,
    /// The integrations' number alone.
    Count,
    /// The context bar without its percentage as well.
    Bare,
    /// The mode's icon alone as well.
    Icons,
}

/// The strip's padding either side, and the gap between its two groups.
const STRIP_PADDING: gpui::Pixels = px(3.);
const STRIP_GAP: gpui::Pixels = px(8.);

impl StripFit {
    const ALL: [StripFit; 4] = [
        StripFit::Full,
        StripFit::Count,
        StripFit::Bare,
        StripFit::Icons,
    ];

    /// The widest fit whose groups are known to fit a strip `width` wide,
    /// or the next to try while one of them is unmeasured.
    pub(super) fn choose(
        width: Option<gpui::Pixels>,
        left: [Option<gpui::Pixels>; 4],
        right: [Option<gpui::Pixels>; 4],
    ) -> Self {
        let Some(width) = width else {
            return StripFit::Full;
        };
        let room = width - STRIP_PADDING * 2. - STRIP_GAP;
        Self::ALL
            .into_iter()
            .zip(left.into_iter().zip(right))
            .find(|(_, (left, right))| match (left, right) {
                (Some(left), Some(right)) => *left + *right <= room + px(0.5),
                _ => true,
            })
            .map_or(StripFit::Icons, |(fit, _)| fit)
    }
}

/// What a strip measurement records.
#[derive(Clone, Copy)]
enum StripPart {
    /// The strip itself.
    Width,
    /// The integrations and mode, at their natural width.
    Left,
    /// The context bar and Compact, at their natural width.
    Right,
}

/// Records one of the strip's widths at prepaint, for the fit drawn, and
/// asks for the next frame when that changes the fit to draw.
fn measure_strip(
    frame: &std::rc::Rc<std::cell::Cell<super::composer::ComposerFrame>>,
    fit: StripFit,
    part: StripPart,
) -> impl IntoElement {
    let frame = frame.clone();
    gpui::canvas(
        move |bounds, window, _| {
            let mut measured = frame.get();
            let width = Some(bounds.size.width);
            match part {
                StripPart::Width => measured.strip_width = width,
                StripPart::Left => measured.strip_left[fit as usize] = width,
                StripPart::Right => measured.strip_right[fit as usize] = width,
            }
            frame.set(measured);
            let next = StripFit::choose(
                measured.strip_width,
                measured.strip_left,
                measured.strip_right,
            );
            // A refresh is ignored while the window draws; the next frame
            // renders the strip again.
            if next != fit {
                window.request_animation_frame();
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .inset_0()
}

/// A strip button: a 26 px capsule of 12 px text that only fills under
/// the pointer or while its menu is open. It is a tab stop, so the
/// keyboard reaches it without application Vim.
fn strip_button(id: &'static str, open: bool) -> motion::HoverBackground {
    div()
        .id(id)
        .debug_selector(|| id.to_string())
        .role(gpui::Role::Button)
        .tab_index(0)
        .focus_visible(widgets::focus_ring_on(gpui::rgb(theme::bg_sidebar_pill())))
        .on_key_down(ChatScreen::sidebar_button_key_down)
        .flex_none()
        .h(px(26.))
        .px_2()
        .flex()
        .items_center()
        .gap_1p5()
        .rounded(STRIP_BUTTON_RADIUS)
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(gpui::rgb(theme::text_secondary()))
        .when(open, |el| el.bg(gpui::rgb(theme::bg_sidebar_pill())))
        .hover_bg(gpui::rgb(theme::bg_sidebar_pill()))
        .hover(|style| style.cursor_pointer())
        .active(|style| style.bg(gpui::rgb(theme::bg_sidebar_row_selected())))
}

impl ChatScreen {
    /// A conversation's composer in its frame: a tray 4 px around the box
    /// whose top strip carries the task's state. The frame's fill and line
    /// sit on a layer of their own, so the frame can fade in around a box
    /// that just landed from a new task.
    pub(super) fn render_composer_frame(
        &mut self,
        composer_box: gpui::Stateful<Div>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let (tray, strip) = self.frame_arrival(window, cx);
        let selected = self.application_vim_selected_control(window);
        let fills = self.composer_fills();
        div()
            .debug_selector(|| "composer-frame".to_string())
            .relative()
            .flex()
            .flex_col()
            .mx(-FRAME_INSET)
            .px(FRAME_INSET)
            .pb(FRAME_INSET)
            .rounded(FRAME_RADIUS)
            .when(fills, |frame| frame.flex_1().min_h_0())
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .rounded(FRAME_RADIUS)
                    .bg(gpui::rgb(theme::bg_composer_tray()))
                    .border_1()
                    .border_color(gpui::rgb(theme::composer_frame_border()))
                    .shadow(composer_shadow())
                    .opacity(tray),
            )
            .child(self.render_strip(selected, strip, window, cx))
            .child(composer_box)
    }

    /// For a box that just left a new task: how far the frame's tray and
    /// strip have faded in around it. They arrive together.
    fn frame_arrival(&mut self, window: &mut Window, cx: &mut Context<Self>) -> (f32, f32) {
        // From the frame that first draws it, however long its task took.
        if std::mem::take(&mut self.frame_on_landing) && !cx.reduce_motion() {
            self.frame_arrived = Some(motion::now());
        }
        let Some(landed) = self.frame_arrived else {
            return (1., 1.);
        };
        let shown = motion::ease_out_cubic(motion::progress(
            landed,
            motion::PANEL,
            motion::now(),
            cx.reduce_motion(),
        ));
        let (tray, strip) = (shown, shown);
        if strip < 1. {
            window.request_animation_frame();
        } else {
            self.frame_arrived = None;
        }
        (tray, strip)
    }

    fn render_strip(
        &mut self,
        selected: Option<ComposerControl>,
        opacity: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        // The words the fits were measured with; new ones measure afresh.
        let words = {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            self.integrations_count_label().hash(&mut hasher);
            tr(mode_label(self.permission_mode)).hash(&mut hasher);
            (
                self.context_shown(),
                self.compact_offered(),
                self.compacting(),
            )
                .hash(&mut hasher);
            // The percentage's width, without writing it out: "<1%", or
            // its number of digits.
            let (tokens, limit) = self.context_counts();
            let percent = whole_percent(tokens, limit);
            (
                percent == 0 && tokens > 0 && limit > 0,
                percent.max(1).ilog10(),
            )
                .hash(&mut hasher);
            hasher.finish()
        };
        let mut measured = self.composer_frame.get();
        if measured.strip_words != words {
            measured.strip_words = words;
            measured.strip_left = [None; 4];
            measured.strip_right = [None; 4];
            self.composer_frame.set(measured);
        }
        let fit = StripFit::choose(
            measured.strip_width,
            measured.strip_left,
            measured.strip_right,
        );
        let compacting = self.compacting().then(|| {
            let status = tr("chat-compacting");
            div()
                .id("composer-compacting")
                .debug_selector(|| "composer-compacting".to_string())
                .role(gpui::Role::Status)
                .flex()
                .items_center()
                .gap_1p5()
                .h(px(26.))
                .px_2()
                .text_xs()
                .text_color(gpui::rgb(theme::text_muted()))
                .child(spinner_with_id(
                    SharedString::new_static("spinner-composer-compacting"),
                    px(12.),
                    theme::text_muted(),
                ))
                .child(gpui::text!(status))
        });
        let meter = self.render_context_bar(fit, window, cx);
        let compact = self.render_compact_button(selected == Some(ComposerControl::Compact), cx);
        div()
            .debug_selector(|| "composer-strip".to_string())
            .relative()
            .h(STRIP_HEIGHT)
            .px(STRIP_PADDING)
            .flex()
            .items_center()
            .justify_between()
            .gap(STRIP_GAP)
            .opacity(opacity)
            .child(measure_strip(&self.composer_frame, fit, StripPart::Width))
            .child(
                // The room the bar and Compact leave; the controls keep to it.
                div().flex().flex_1().min_w_0().overflow_hidden().child(
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .child(measure_strip(&self.composer_frame, fit, StripPart::Left))
                        .child(self.render_integrations_button(
                            selected == Some(ComposerControl::Integrations),
                            fit,
                            window,
                            cx,
                        ))
                        .child(self.render_mode_button(
                            selected == Some(ComposerControl::Mode),
                            fit,
                            window,
                            cx,
                        )),
                ),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .flex_none()
                    .child(measure_strip(&self.composer_frame, fit, StripPart::Right))
                    .children(compacting)
                    .children(meter)
                    .children(compact),
            )
    }

    /// How many integrations are on, as the strip and the new task's token
    /// write it, which is also their accessible name.
    pub(super) fn integrations_count_label(&self) -> SharedString {
        self.messages.get(
            "chat-integrations-on",
            [("count", self.mcp_enabled_count.into())],
        )
    }

    /// The count, drawn: only the number morphs as one turns on or off; the
    /// word stays put, its plural easing in or out.
    pub(super) fn integrations_count_text(&self) -> crate::ui::morph_text::MorphText {
        morph_text(
            ("composer-integrations-count", 0usize),
            self.integrations_count_label(),
        )
    }

    /// What the integrations' tooltip says: the ones on, or how to get some.
    pub(super) fn integrations_tooltip(&self) -> SharedString {
        let usable = self.usable_integrations().next().is_some();
        let key = (
            crate::ui::i18n::current_locale(),
            self.mcp_enabled_count,
            self.integrations_on_names.clone(),
            usable,
        );
        self.strip_words.integrations.get(key, || {
            if self.mcp_enabled_count > 0 {
                self.messages.get(
                    "chat-integrations-on-tooltip",
                    [("names", self.integrations_on_names.to_string().into())],
                )
            } else if usable {
                tr("chat-integrations-turn-on")
            } else {
                tr("chat-setup-integrations")
            }
        })
    }

    /// The integrations set up for this task's use: on, or ready to turn
    /// on. One that still needs setting up is Settings' business.
    fn usable_integrations(
        &self,
    ) -> impl Iterator<Item = &maple_agent::agent::AgentSessionMcpServer> {
        self.session_mcp
            .iter()
            .filter(|server| server.available || server.enabled)
    }

    fn render_integrations_button(
        &self,
        selected: bool,
        fit: StripFit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.popup.is_open(&ChatPopup::Integrations);
        let any_on = self.mcp_enabled_count > 0;
        let ink = if any_on {
            theme::text_secondary()
        } else {
            theme::text_muted()
        };
        let tooltip = self.integrations_tooltip();
        let button = strip_button("mcp-menu", open)
            .aria_label(self.integrations_count_label())
            .text_color(gpui::rgb(ink))
            .when(!open, |el| el.tooltip(widgets::tooltip(tooltip, None)))
            .child(icon("puzzle", px(14.), ink))
            .child(match fit {
                StripFit::Full => self.integrations_count_text().color(gpui::rgb(ink)),
                // The narrow fits' own id: changing fit shows the new label
                // at its width at once, so it is measured true, rather
                // than morphing from the full one's width.
                StripFit::Count | StripFit::Bare | StripFit::Icons => morph_text(
                    ("composer-integrations-count", 1usize),
                    self.strip_words.count.get(self.mcp_enabled_count, || {
                        self.mcp_enabled_count.to_string().into()
                    }),
                )
                .color(gpui::rgb(ink)),
            });
        vim_mark(
            self.with_menu(
                ChatPopup::Integrations,
                button,
                Placement::AboveStart,
                window,
                cx,
                |this, _, _| this.integrations_menu(),
            ),
            selected,
        )
    }

    /// The mode chip's accessible name and its tooltip. While a change is
    /// on its way, the name says which mode it is for, and the tooltip,
    /// also the chip's description, what holds meanwhile, or what a step
    /// on its way ahead of it may bring.
    fn mode_chip_words(&self, chip: super::ModeChip, named: bool) -> (SharedString, SharedString) {
        let mode = chip.mode;
        let with_mode = |key: &'static str, mode: AgentPermissionMode| {
            note_with_mode(&self.messages, key, mode)
        };
        match (chip.still_applies, chip.may_apply) {
            (Some(_), Some(may)) => (
                with_mode("chat-mode-changing-chip", mode),
                with_mode("chat-mode-changing-between-note", may),
            ),
            (Some(still), None) => (
                with_mode("chat-mode-changing-chip", mode),
                with_mode("chat-mode-changing-note", still),
            ),
            (None, _) if named => (tr(mode_chip_label(mode)), tr("chat-mode")),
            (None, _) => (tr(mode_chip_label(mode)), tr(mode_label(mode))),
        }
    }

    /// The mode chip's tooltip, its description but for one thing: a chip
    /// that shows a change on its way without its name, only its icon,
    /// names the mode picked there too.
    pub(super) fn mode_chip_tooltip(&self, chip: super::ModeChip, named: bool) -> SharedString {
        let (label, note) = self.mode_chip_words(chip, named);
        if named || chip.still_applies.is_none() {
            return note;
        }
        // One cache bucket per mode picked, keyed by the note.
        let bucket = match chip.mode {
            AgentPermissionMode::ReadOnly => "chat-mode-changing-tooltip-read-only",
            AgentPermissionMode::Auto => "chat-mode-changing-tooltip-auto",
            AgentPermissionMode::FullAccess => "chat-mode-changing-tooltip-full-access",
        };
        self.messages
            .computed(bucket, &note, || format!("{label}\n{note}").into())
    }

    /// The note under the permissions menu's modes, as `with_permissions`
    /// draws it: what the mode picked means, or while a change to it is on
    /// its way, what holds meanwhile, as the chip's tooltip says.
    pub(super) fn permissions_note(&self) -> gpui::Text {
        let chip = self.mode_chip();
        let note = if chip.still_applies.is_some() {
            self.mode_chip_words(chip, true).1
        } else {
            mode_note_text(&self.messages, chip.mode)
        };
        gpui::text!(note)
    }

    fn render_mode_button(
        &self,
        selected: bool,
        fit: StripFit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        vim_mark(
            self.with_menu(
                ChatPopup::Mode,
                self.mode_button(fit),
                Placement::AboveStart,
                window,
                cx,
                |this, window, cx| this.permissions_menu(window, cx),
            ),
            selected,
        )
    }

    /// The mode chip's button, as `render_mode_button` draws it.
    pub(super) fn mode_button(&self, fit: StripFit) -> motion::HoverBackground {
        let chip = self.mode_chip();
        let mode = chip.mode;
        let open = self.popup.is_open(&ChatPopup::Mode);
        // Full access runs everything without asking, so it stays warm,
        // once the task has it: a change on its way stays muted.
        let ink = if chip.still_applies.is_some() {
            theme::text_muted()
        } else if mode == AgentPermissionMode::FullAccess {
            theme::accent_ink()
        } else {
            theme::text_secondary()
        };
        let index = MODES.iter().position(|each| *each == mode).unwrap_or(1);
        // Without its name, the mode's tooltip says it.
        let named = fit != StripFit::Icons;
        let (label, description) = self.mode_chip_words(chip, named);
        let tooltip = self.mode_chip_tooltip(chip, named);
        // A change that lands at once never flashes the spinner. Its muted
        // ink and words say it is on its way from the start, so the pick
        // never reads as settled before it is.
        let mark = if chip.still_applies.is_some() && self.mode_spinner_due() {
            div()
                .debug_selector(|| "composer-mode-spinner".to_string())
                .flex_none()
                .size(px(14.))
                .child(spinner_with_id(
                    SharedString::new_static("spinner-composer-mode"),
                    px(14.),
                    ink,
                ))
        } else {
            motion::icon_cycle(
                "composer-mode-icon",
                index,
                &MODES.map(mode_icon),
                px(14.),
                ink,
            )
        };
        strip_button("permission-mode-menu", open)
            .aria_label(label)
            .when(chip.still_applies.is_some(), |el| {
                el.aria_description(description)
            })
            .text_color(gpui::rgb(ink))
            .when(!open, |el| el.tooltip(widgets::tooltip(tooltip, None)))
            .child(mark)
            .when(named, |button| {
                button.child(div().whitespace_nowrap().child(morph_text(
                    ("composer-mode-label", 0usize),
                    tr(mode_label(mode)),
                )))
            })
            .child(icon("chevron-down", px(12.), theme::text_muted()))
    }

    /// The context bar shows once the task has used some of its window
    /// and is not compacting.
    pub(super) fn context_shown(&self) -> bool {
        self.context_limit > 0 && self.ledger_context_tokens > 0 && !self.compacting()
    }

    /// The share of the window in use, for drawing the bar; what it writes
    /// and the levels it turns at come from the counts themselves.
    pub(super) fn context_used(&self) -> f32 {
        if self.context_limit <= 0 {
            return 0.;
        }
        (self.ledger_context_tokens as f32 / self.context_limit as f32).clamp(0., 1.)
    }

    /// The tokens in use and the window's size, as whole counts.
    pub(super) fn context_counts(&self) -> (u64, u64) {
        (
            self.ledger_context_tokens.max(0) as u64,
            self.context_limit.max(0) as u64,
        )
    }

    /// How full the window is, as the bar writes it.
    fn context_words(&self) -> ContextWords {
        let (tokens, limit) = self.context_counts();
        let key = (crate::ui::i18n::current_locale(), tokens, limit);
        self.strip_words.context.get(key, || {
            let percent: SharedString = format_percent(tokens, limit).into();
            let label = if self.context_level() == ContextLevel::Room {
                self.messages.get(
                    "chat-context-used",
                    [("percent", percent.to_string().into())],
                )
            } else {
                self.messages.get(
                    "chat-context-near-limit",
                    [("percent", percent.to_string().into())],
                )
            };
            ContextWords { percent, label }
        })
    }

    /// How full the window is, as the bar colors it.
    pub(super) fn context_level(&self) -> ContextLevel {
        let (tokens, limit) = self.context_counts();
        ContextLevel::of(whole_percent(tokens, limit))
    }

    /// Compact sits beside the bar once the window nears its limit, while
    /// no turn is running.
    pub(super) fn compact_offered(&self) -> bool {
        self.context_shown() && self.context_level() != ContextLevel::Room && !self.is_run_active()
    }

    /// The bar is quiet grey while the window has room, amber from 75% and
    /// red from 90%. Its label is the percentage alone; its tooltip and
    /// accessible name say what it measures. It shows a state and opens
    /// nothing, so it is no tab stop.
    fn render_context_bar(
        &mut self,
        fit: StripFit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        if !self.context_shown() {
            return None;
        }
        let used = self.context_used();
        let level = self.context_level();
        let (fill, moving) =
            self.context_fill
                .step(used, motion::PANEL, motion::now(), cx.reduce_motion());
        if moving {
            window.request_animation_frame();
        }
        let ContextWords { percent, label } = self.context_words();
        let worded = matches!(fit, StripFit::Full | StripFit::Count);
        Some(
            div()
                .id("context-bar")
                .debug_selector(|| "context-bar".to_string())
                .role(gpui::Role::Status)
                .aria_label(label.clone())
                .tooltip(widgets::tooltip(label, None))
                .flex_none()
                .h(px(26.))
                .px_2()
                .flex()
                .items_center()
                .gap_2()
                .text_xs()
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(
                    div()
                        .flex_none()
                        .w(px(METER_WIDTH))
                        .h(px(6.))
                        .rounded(px(3.))
                        .bg(gpui::rgb(theme::meter_track()))
                        .overflow_hidden()
                        .child(
                            div()
                                .h_full()
                                .w(px(METER_WIDTH * fill))
                                .rounded(px(3.))
                                .bg(gpui::rgb(level.color())),
                        ),
                )
                .when(worded, |bar| {
                    bar.child(
                        div()
                            .min_w(px(28.))
                            .flex()
                            .justify_end()
                            .text_color(gpui::rgb(level.ink()))
                            .child(percent),
                    )
                }),
        )
    }

    fn render_compact_button(&self, selected: bool, cx: &mut Context<Self>) -> Option<Div> {
        if !self.compact_offered() {
            return None;
        }
        let level = self.context_level();
        // It waits, disabled, while another task opens or the task's mode
        // change is on its way, as `/compact` does.
        let available = self.compact_available();
        let button = div()
            .id("compact-now")
            .debug_selector(|| "compact-now".to_string())
            .role(gpui::Role::Button)
            .tab_index(0)
            .focus_visible(widgets::focus_ring_on(gpui::rgb(theme::bg_sidebar_pill())))
            .on_key_down(ChatScreen::sidebar_button_key_down)
            .h(px(26.))
            .px_2()
            .flex()
            .items_center()
            .rounded(STRIP_BUTTON_RADIUS)
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(gpui::rgb(level.ink()))
            .hover_bg(gpui::rgb(theme::bg_sidebar_pill()))
            .tooltip(widgets::tooltip(tr("chat-slash-compact"), None))
            .when(!available, |button| {
                button
                    .opacity(0.5)
                    .a11y_synthetic_children(|tree| tree.parent_node().set_disabled())
            })
            .when(available, |button| {
                button
                    .hover(|style| style.cursor_pointer())
                    .active(|style| style.bg(gpui::rgb(theme::bg_sidebar_row_selected())))
            })
            .on_click(cx.listener(|this, _event, _window, cx| {
                this.compact_now(cx);
            }))
            .child(gpui::text!(tr("chat-compact")));
        Some(vim_mark(div().child(button), selected))
    }

    /// The permission mode, stepped by Left and Right in its popover.
    fn step_permission_mode(&mut self, delta: i32, cx: &mut Context<Self>) {
        let index = MODES
            .iter()
            .position(|mode| *mode == self.permission_mode)
            .unwrap_or(1) as i32;
        let next = (index + delta.signum()).clamp(0, MODES.len() as i32 - 1) as usize;
        if MODES[next] != self.permission_mode {
            self.set_permission_mode(MODES[next], cx);
        }
    }

    /// The permission modes on top of `menu`: a caption, the modes as one
    /// segmented control with a knob sliding behind the current one, and a
    /// line under it saying what that mode means. The control is one of the
    /// menu's rows: the keyboard stops on it, where Left and Right step the
    /// mode and a ring shows it, and the pointer picks a segment.
    fn with_permissions(
        &self,
        menu: Menu<Self>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Menu<Self> {
        let mode = self.permission_mode;
        let index = MODES.iter().position(|each| *each == mode).unwrap_or(1);
        // A plate behind a segmented control would read as a pick, so the
        // keyboard's place shows as the app's focus ring instead.
        let ringed = window.last_input_was_keyboard()
            && self
                .popup
                .highlighted()
                .is_some_and(|id| *id == gpui::ElementId::from(MODE_ROW));
        let knob = motion::animated("composer-mode-knob", index as f32, motion::TOGGLE, |at| {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(relative(at / MODES.len() as f32))
                .w(relative(1. / MODES.len() as f32))
                .p(px(1.))
                .child(
                    div()
                        .size_full()
                        .rounded(STRIP_BUTTON_RADIUS)
                        .bg(gpui::rgb(theme::bg_sidebar_pill())),
                )
                .into_any_element()
        });
        let segments = MODES.map(|each| {
            let current = each == mode;
            let ink = match (current, each) {
                (true, AgentPermissionMode::FullAccess) => theme::accent_ink(),
                (true, _) => theme::text_heading(),
                (false, _) => theme::text_muted(),
            };
            div()
                .id(mode_segment_id(each))
                .debug_selector(move || mode_segment_id(each).to_string())
                .role(gpui::Role::RadioButton)
                .aria_label(tr(mode_label(each)))
                .aria_toggled(if current {
                    gpui::accesskit::Toggled::True
                } else {
                    gpui::accesskit::Toggled::False
                })
                .relative()
                .flex_1()
                .min_w_0()
                .h(px(30.))
                .flex()
                .items_center()
                .justify_center()
                .gap_1p5()
                .rounded(STRIP_BUTTON_RADIUS)
                .text_xs()
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::rgb(ink))
                .when(!current, |el| {
                    el.hover(|style| style.text_color(gpui::rgb(theme::text_secondary())))
                })
                .cursor_pointer()
                .on_click(cx.listener(move |this, _event, _window, cx| {
                    // The segment's alone: the row's own pick closes the menu.
                    cx.stop_propagation();
                    if this.permission_mode != each {
                        this.set_permission_mode(each, cx);
                    }
                }))
                .child(icon(mode_icon(each), px(13.), ink))
                .child(div().truncate().child(tr(mode_label(each))))
        });
        let mut track = div()
            .id("mode-track")
            // Its own padding is not the row: a press there keeps the menu.
            .on_click(|_, _, cx| cx.stop_propagation())
            // Nor is a press on it, which the row would otherwise hold and
            // click on a release off the control (see `MenuItem::trailing`).
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .p(px(2.))
            .rounded(theme::RADIUS_MD)
            .bg(gpui::rgb(theme::bg_app()))
            .border_1()
            .border_color(gpui::rgb(theme::border_subtle()));
        if ringed {
            let style = track.style();
            *style = widgets::focus_ring(std::mem::take(style));
        }
        let control = track.child(
            div()
                .id("mode-segments")
                .relative()
                .flex()
                .role(gpui::Role::RadioGroup)
                .aria_label(tr("chat-mode"))
                .child(knob)
                .children(segments),
        );
        // Enter leaves the mode as it is and closes the menu, as a native
        // popup button's does.
        let row = MenuItem::new(
            MODE_ROW,
            tr(mode_chip_label(mode)),
            |_: &mut Self, _: &mut Window, _: &mut Context<Self>| {},
        )
        .plain()
        .content(control)
        .style(|row| row.px(px(6.)).py(px(2.)));
        menu.header(tr("chat-mode")).item(row).child(
            div()
                .px_2p5()
                .pt_1p5()
                .pb_1()
                .min_h(px(26.))
                // The face and size `permissions_menu_width` measures.
                .font_family(crate::assets::FONT_BODY)
                .text_xs()
                .text_color(gpui::rgb(theme::text_muted()))
                .child(
                    div()
                        .debug_selector(|| "mode-note".to_string())
                        .child(self.permissions_note()),
                ),
        )
    }

    /// The permissions popover from a conversation's strip, or from a new
    /// task's mode token. The modes' control is its only row, so Left and
    /// Right reach it from anywhere and show where they landed.
    pub(super) fn permissions_menu(&self, window: &Window, cx: &mut Context<Self>) -> Menu<Self> {
        let menu = Menu::new(
            "mode-menu",
            permissions_menu_width(window, &self.messages, &self.permissions_width),
        )
        .label(tr("chat-mode"))
        .application_vim(self.application_vim_enabled)
        .on_adjust(
            |this: &mut Self, delta: i32, _: &mut Window, cx: &mut Context<Self>| {
                this.popup.highlight(Some(MODE_ROW.into()), cx);
                this.step_permission_mode(delta, cx)
            },
        );
        self.with_permissions(menu, window, cx)
    }

    /// Open the permissions popover; from the keyboard, on its control.
    pub(super) fn open_permissions(&mut self, keyboard: bool, cx: &mut Context<Self>) {
        if keyboard {
            self.popup.open_highlighted(ChatPopup::Mode, MODE_ROW, cx);
        } else {
            self.popup.open(ChatPopup::Mode, cx);
        }
    }

    /// One integration's row: its name and a switch. The description is
    /// the row's tooltip, so a dozen integrations still fit in view.
    fn integration_item(
        &self,
        server: &maple_agent::agent::AgentSessionMcpServer,
        arrive: impl FnOnce(gpui::Stateful<Div>) -> gpui::Stateful<Div> + 'static,
    ) -> MenuItem<Self> {
        let name = server.name.clone();
        let kind = server.kind;
        let enabled = server.enabled;
        let description = if server.kind == maple_agent::agent::AgentSessionIntegrationKind::Mcp
            && server.name == "cua-driver"
        {
            tr("settings-integration-cua-description")
        } else {
            crate::ui::settings::saved_description(&server.display_name, &server.description)
        };
        MenuItem::new(
            SharedString::from(format!("mcp-{kind:?}-{name}")),
            server.display_name.clone(),
            move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.toggle_session_mcp(name.clone(), kind, !enabled, cx);
            },
        )
        .switch(enabled)
        .style(move |row| {
            let row = arrive(row);
            if description.is_empty() {
                row
            } else {
                row.tooltip(widgets::tooltip(description, None))
            }
        })
    }

    fn manage_integrations_item(&self) -> MenuItem<Self> {
        MenuItem::new(
            "mcp-manage",
            tr("chat-manage-integrations"),
            |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                cx.emit(OpenSettingsSection(Section::Integrations));
            },
        )
        .style(|row| row.text_color(gpui::rgb(theme::accent_ink())))
    }

    /// The task's integrations, each with a switch, in one compact list
    /// that keeps Manage in view under it however long it runs.
    pub(super) fn integrations_menu(&self) -> Menu<Self> {
        let mut menu = Menu::new("integrations-menu", px(320.))
            .label(tr("chat-integrations"))
            .max_height(px(440.))
            .application_vim(self.application_vim_enabled)
            .header(tr("chat-integrations-for-task"));
        let mut any = false;
        for server in self.usable_integrations() {
            any = true;
            menu = menu.item(self.integration_item(server, |row| row));
        }
        if !any {
            menu = menu.child(
                div()
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(gpui::text!(tr("chat-no-integrations"))),
            );
        }
        menu.pinned(self.manage_integrations_item())
    }

    /// A new task's `+`: permissions on top, then integrations and attach.
    /// It opens upward, so Attach, the most common pick, sits nearest the
    /// button. Integrations turns the menu to a page of their switches;
    /// turned by the pointer, the menu eases to the page's height and the
    /// page's rows fade in together; by the keyboard, it all shows at once.
    pub(super) fn add_menu(&self, window: &mut Window, cx: &mut Context<Self>) -> Menu<Self> {
        let turned = self.add_page_turned;
        let now = motion::now();
        let reduced = cx.reduce_motion();
        let shown = turned.map(|turned| {
            motion::ease_out_quint(motion::progress(turned, motion::REVEAL, now, reduced))
        });
        if shown.is_some_and(|shown| shown < 1.) {
            window.request_animation_frame();
        }
        let arrive = move |row: gpui::Stateful<Div>| match shown {
            Some(shown) => row.opacity(shown),
            None => row,
        };
        let menu = Menu::new(
            "add-menu",
            permissions_menu_width(window, &self.messages, &self.permissions_width),
        )
        .label(tr("chat-add"))
        .max_height(px(460.))
        .ease_height()
        .height_at_once(turned.is_none())
        .application_vim(self.application_vim_enabled);
        match self.add_page {
            Some(AddPage::Integrations) => {
                let mut menu = menu
                    .on_adjust(
                        |this: &mut Self, delta: i32, _: &mut Window, cx: &mut Context<Self>| {
                            if delta < 0 {
                                this.turn_add_page(None, true, cx);
                            }
                        },
                    )
                    .item(
                        MenuItem::new(
                            "add-back",
                            tr("chat-integrations"),
                            |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                                this.turn_add_page(None, window.last_input_was_keyboard(), cx);
                            },
                        )
                        .icon("chevron-left")
                        .keep_open()
                        .style(|row| row.font_weight(gpui::FontWeight::MEDIUM)),
                    )
                    .separator();
                let mut any = false;
                for server in self.usable_integrations() {
                    any = true;
                    menu = menu.item(self.integration_item(server, arrive));
                }
                if !any {
                    // None to switch only once the list says so; until then
                    // it is on its way, or could not be read.
                    let (id, empty) = match (self.integrations_unknown(), self.draft_mcp_failed) {
                        (false, _) => ("add-integrations-none", "chat-no-integrations"),
                        (true, false) => ("add-integrations-loading", "chat-integrations-loading"),
                        (true, true) => (
                            "add-integrations-unavailable",
                            "chat-integrations-unavailable",
                        ),
                    };
                    menu = menu.child(
                        div()
                            .debug_selector(move || id.to_string())
                            .px_3()
                            .py_2()
                            .text_sm()
                            .text_color(gpui::rgb(theme::text_muted()))
                            .child(gpui::text!(tr(empty))),
                    );
                }
                menu.pinned(self.manage_integrations_item())
            }
            None => {
                let usable = self.usable_integrations().next().is_some();
                // Integrations not listed yet may still have some to switch,
                // so the row turns to their page, which reads them again,
                // rather than send the user to set some up.
                let unknown = !usable && self.integrations_unknown();
                let integrations = if usable || unknown {
                    let summary = if unknown {
                        SharedString::default()
                    } else if self.mcp_enabled_count == 0 {
                        tr("chat-integrations-summary-none")
                    } else {
                        self.messages.get(
                            "chat-integrations-summary-on",
                            [("count", self.mcp_enabled_count.into())],
                        )
                    };
                    // The count shows beside the name, and is read after it;
                    // a list not read yet says why it has none.
                    let description = match (unknown, self.draft_mcp_failed) {
                        (false, _) => summary.clone(),
                        (true, false) => tr("chat-integrations-loading"),
                        (true, true) => tr("chat-integrations-unavailable"),
                    };
                    MenuItem::new(
                        "add-integrations",
                        tr("chat-integrations"),
                        |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                            let keyboard = window.last_input_was_keyboard();
                            this.turn_add_page(Some(AddPage::Integrations), keyboard, cx);
                            this.refresh_session_mcp(cx);
                        },
                    )
                    .icon("puzzle")
                    .keep_open()
                    // The count and chevron are the row's: a press on them
                    // turns the page too.
                    .aside(
                        div()
                            .debug_selector(|| "add-integrations-summary".to_string())
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_xs()
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(gpui::rgb(theme::text_muted()))
                            .child(summary)
                            .child(icon(
                                "chevron-right",
                                widgets::ROW_ICON,
                                theme::text_muted(),
                            )),
                    )
                    .style(move |row| arrive(row).aria_description(description))
                } else {
                    MenuItem::new(
                        "add-integrations",
                        tr("chat-integrations"),
                        |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                            cx.emit(OpenSettingsSection(Section::Integrations));
                        },
                    )
                    .icon("puzzle")
                    .aside(widgets::navigate_mark(theme::text_muted()))
                    // One style for the row, so its entrance keeps the hint.
                    .style(move |row| setup_hint(arrive(row)))
                };
                // Left and Right work the row they are on: they step the mode
                // on its control, Right turns to the Integrations page from
                // its row, and elsewhere they do nothing. A stray press must
                // never change the permissions every new task starts with.
                let menu = menu.on_adjust(
                    |this: &mut Self, delta: i32, _: &mut Window, cx: &mut Context<Self>| {
                        let highlighted = this.popup.highlighted().cloned();
                        if highlighted == Some(gpui::ElementId::from(MODE_ROW)) {
                            this.step_permission_mode(delta, cx);
                        } else if delta > 0
                            && highlighted == Some(gpui::ElementId::from("add-integrations"))
                            // With none to switch, the row opens Settings instead.
                            && (this.usable_integrations().next().is_some()
                                || this.integrations_unknown())
                        {
                            this.turn_add_page(Some(AddPage::Integrations), true, cx);
                            this.refresh_session_mcp(cx);
                        }
                    },
                );
                self.with_permissions(menu, window, cx)
                    .separator()
                    .item(integrations)
                    .item(
                        MenuItem::new(
                            "add-attach",
                            tr("chat-attach"),
                            |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                                this.pick_attachments(cx);
                            },
                        )
                        .icon("paperclip")
                        .style(move |row| attach_hint(arrive(row))),
                    )
            }
        }
    }

    /// Turn the `+` menu to `page`, from where it is. A turn the keyboard
    /// made shows at once.
    fn turn_add_page(&mut self, page: Option<AddPage>, keyboard: bool, cx: &mut Context<Self>) {
        if self.add_page == page {
            return;
        }
        self.add_page = page;
        self.add_page_turned = (!keyboard && !cx.reduce_motion()).then(motion::now);
        // Back on the first page the Integrations row stays highlighted,
        // so Right goes straight back in.
        let highlight = match page {
            Some(AddPage::Integrations) => gpui::ElementId::from("add-back"),
            None => gpui::ElementId::from("add-integrations"),
        };
        self.popup.highlight(Some(highlight), cx);
        cx.notify();
    }

    /// A conversation's `+`: one well to click or drop files on, and how
    /// to paste an image.
    pub(super) fn attach_menu(&self, window: &Window, cx: &mut Context<Self>) -> Menu<Self> {
        let hovered = self
            .popup
            .highlighted()
            .is_some_and(|id| *id == gpui::ElementId::from("attach-well"));
        let tile = motion::animated(
            "attach-well-tile",
            if hovered { 1. } else { 0. },
            motion::REVEAL,
            |lift| {
                div()
                    .size(px(40.))
                    .mb_3()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(theme::RADIUS_MD)
                    .bg(motion::mix(
                        gpui::rgb(theme::bg_sidebar_pill()).into(),
                        gpui::rgb(theme::bg_sidebar_row_selected()).into(),
                        lift,
                    ))
                    .group_drag_over::<gpui::ExternalPaths>("attach-well", |style| {
                        style.bg(gpui::rgb(theme::accent_container()))
                    })
                    .child(
                        icon("paperclip", px(18.), theme::text_secondary()).with_transformation(
                            gpui::Transformation::rotate(gpui::radians(-0.21 * lift)),
                        ),
                    )
                    .into_any_element()
            },
        );
        let dropped = cx.listener(|this, paths: &gpui::ExternalPaths, _window, cx| {
            this.popup.close(cx);
            this.add_attachment_paths(paths.paths().to_vec(), cx);
        });
        let well = MenuItem::new(
            "attach-well",
            tr("chat-attach"),
            |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.pick_attachments(cx);
            },
        )
        .content(
            div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .child(tile)
                .child(
                    div()
                        .relative()
                        .text_sm()
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(gpui::rgb(theme::text_primary()))
                        .child(
                            div()
                                .group_drag_over::<gpui::ExternalPaths>("attach-well", |style| {
                                    style.opacity(0.)
                                })
                                .child(well_title()),
                        )
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .justify_center()
                                .opacity(0.)
                                .text_color(gpui::rgb(theme::accent_ink()))
                                .group_drag_over::<gpui::ExternalPaths>("attach-well", |style| {
                                    style.opacity(1.)
                                })
                                // Not `text!`: it shows only while files are
                                // over the well, and would be read at any time.
                                .child(tr("chat-attach-drop")),
                        ),
                )
                .child(
                    div()
                        .mt(px(3.))
                        .text_xs()
                        .text_color(gpui::rgb(theme::text_muted()))
                        .group_drag_over::<gpui::ExternalPaths>("attach-well", |style| {
                            style.opacity(0.)
                        })
                        .child(gpui::text!(tr("chat-attach-or-drop"))),
                ),
        )
        .style(move |row| {
            drop_hint(row)
                .group("attach-well")
                .h(px(132.))
                .justify_center()
                .rounded(theme::RADIUS_MD)
                .bg(gpui::rgb(theme::bg_composer_tray()))
                .border_1()
                .border_color(gpui::rgb(theme::border_subtle()))
                // gpui's own hover, like the drag-over colour below: a row's
                // style keeps no motion state, and the tile eases instead.
                .hover(|style| style.border_color(gpui::rgb(theme::border_strong())))
                .can_drop(|dragged, _window, _cx| {
                    dragged.downcast_ref::<gpui::ExternalPaths>().is_some()
                })
                .drag_over::<gpui::ExternalPaths>(|style, _paths, _window, _cx| {
                    style
                        .bg(gpui::rgb(theme::accent_container()))
                        .border_color(gpui::rgb(theme::accent_hover()))
                })
                .on_drop(dropped)
        });
        // The key that pastes into the box, as bound when the popover
        // opened and written the way the app writes keys; nothing, if paste
        // is unbound.
        let paste = self
            .attach_paste_key
            .borrow_mut()
            .get_or_insert_with(|| {
                window
                    .highest_precedence_binding_for_action_in_context(
                        &crate::ui::text_input::Paste,
                        gpui::KeyContext::parse("TextInput").unwrap_or_default(),
                    )
                    .map(|binding| widgets::format_keystrokes(binding.keystrokes()).into())
            })
            .clone();
        let menu = Menu::new("attach-menu", px(300.))
            .label(tr("chat-attach"))
            .application_vim(self.application_vim_enabled)
            .item(well);
        match paste {
            Some(paste) => menu.child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_1p5()
                    .pt_2p5()
                    .pb_1()
                    .text_xs()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(gpui::text!(tr("chat-attach-paste")))
                    // The shortcut finishes the sentence, so it is read too.
                    .child(widgets::keycap(gpui::text!(id = "attach-paste-key", paste))),
            ),
            None => menu,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sliver_of_the_window_is_not_zero() {
        assert_eq!(format_percent(0, 1_000), "0%");
        assert_eq!(format_percent(4, 1_000), "<1%");
        assert_eq!(format_percent(486, 1_000), "48%");
        assert_eq!(format_percent(29, 100), "29%", "not 28% from f32's 0.2899…");
        assert_eq!(format_percent(996, 1_000), "99%", "100% only once full");
        assert_eq!(
            format_percent(199_999, 200_000),
            "99%",
            "a token short of full is not full"
        );
        assert_eq!(format_percent(1_000, 1_000), "100%");
        assert_eq!(format_percent(5, 0), "0%", "no window, no share");
    }

    /// Each mode's icon is embedded; a name with no file draws nothing.
    #[test]
    fn every_mode_has_its_icon() {
        use gpui::AssetSource as _;
        for mode in MODES {
            let path = format!("icons/{}.svg", mode_icon(mode));
            assert!(
                crate::assets::Assets.load(&path).unwrap().is_some(),
                "{path} is not in the asset list"
            );
        }
    }

    /// The bar's colours change at 75% and 90%, where Compact is offered
    /// and where the window is nearly full, as the percentage reads.
    #[test]
    fn the_context_level_turns_at_75_and_90_percent() {
        for (tokens, written, level) in [
            (0, "0%", ContextLevel::Room),
            (749, "74%", ContextLevel::Room),
            (750, "75%", ContextLevel::Near),
            (899, "89%", ContextLevel::Near),
            (900, "90%", ContextLevel::Full),
            (1_000, "100%", ContextLevel::Full),
        ] {
            assert_eq!(format_percent(tokens, 1_000), written, "{tokens}");
            assert_eq!(
                ContextLevel::of(whole_percent(tokens, 1_000)),
                level,
                "{tokens}"
            );
        }
        // Compact waits for 75% itself, not a token before it.
        for (tokens, level) in [
            (149_999, ContextLevel::Room),
            (150_000, ContextLevel::Near),
            (179_999, ContextLevel::Near),
            (180_000, ContextLevel::Full),
        ] {
            assert_eq!(
                ContextLevel::of(whole_percent(tokens, 200_000)),
                level,
                "{tokens} of 200,000"
            );
        }
    }

    /// The strip keeps the widest fit that fits, trying an unmeasured one
    /// before giving up words.
    #[test]
    fn the_strip_gives_up_words_only_as_it_must() {
        let width = Some(px(300.) + STRIP_PADDING * 2. + STRIP_GAP);
        let known = |px_each: [f32; 4]| px_each.map(|each| Some(px(each)));
        assert_eq!(StripFit::choose(None, [None; 4], [None; 4]), StripFit::Full);
        assert_eq!(
            StripFit::choose(width, [None; 4], [None; 4]),
            StripFit::Full
        );
        let right = known([120., 120., 80., 80.]);
        assert_eq!(
            StripFit::choose(width, known([180., 150., 150., 100.]), right),
            StripFit::Full
        );
        assert_eq!(
            StripFit::choose(width, [Some(px(200.)), None, None, None], right),
            StripFit::Count
        );
        assert_eq!(
            StripFit::choose(width, known([260., 230., 240., 100.]), right),
            StripFit::Icons
        );
        assert_eq!(
            StripFit::choose(width, known([260., 230., 210., 100.]), right),
            StripFit::Bare
        );
        assert_eq!(
            StripFit::choose(width, known([400., 400., 400., 400.]), right),
            StripFit::Icons,
            "the last fit when nothing fits"
        );
    }

    /// The attach rows' hints reach a screen reader: the Integrations row
    /// says it goes to Settings, and Attach and the well that files can be
    /// dropped.
    #[test]
    fn the_add_menus_hints_are_descriptions() {
        use gpui::Element as _;
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        for (row, hint) in [
            (
                setup_hint(div().id("add-integrations").role(gpui::Role::MenuItem)),
                "chat-setup-integrations",
            ),
            (
                attach_hint(div().id("add-attach").role(gpui::Role::MenuItem)),
                "chat-attach-drop-hint",
            ),
            (
                drop_hint(div().id("attach-well").role(gpui::Role::MenuItem)),
                "chat-attach-or-drop",
            ),
        ] {
            let mut node = gpui::accesskit::Node::new(gpui::Role::MenuItem);
            row.write_a11y_info(&mut node);
            assert_eq!(node.description(), Some(tr(hint).as_ref()), "{hint}");
        }
    }

    /// The attach well's title is the name a screen reader says for it,
    /// and is read aloud as shown, so Voice Control and Cua find the words
    /// on screen.
    #[test]
    fn the_attach_wells_title_is_its_name() {
        use gpui::Element as _;
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let title = well_title();
        assert_eq!(title.a11y_role(), Some(gpui::Role::Label));
        let mut node = gpui::accesskit::Node::new(gpui::Role::Label);
        title.write_a11y_info(&mut node);
        assert_eq!(node.value(), Some(tr("chat-attach").as_ref()));
    }
}
