//! What sits around the composer and the menus its controls open: the
//! frame and its strip (the integrations, the permission mode, and a
//! compaction while one runs), the permissions popover, the integrations
//! list, and `+`'s attach popover.

use gpui::{Context, Div, IntoElement, SharedString, Window, div, prelude::*, px, relative};
use maple_agent::agent::AgentPermissionMode;

use super::composer::{
    ComposerControl, composer_shadow, mode_chip_label, mode_icon, mode_label, mode_note, vim_mark,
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
        (unic_langid::LanguageIdentifier, gpui::Pixels),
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
/// count, the integrations on, or the language), not on every render.
#[derive(Default)]
pub(super) struct StripWords {
    integrations: Remembered<IntegrationsShown, SharedString>,
    count: Remembered<usize, SharedString>,
}

type Locale = unic_langid::LanguageIdentifier;

/// What the integrations' tooltip says it from: the language, how many are
/// on and their names, and what it says while none is.
type IntegrationsShown = (Locale, usize, SharedString, &'static str);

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

/// The attach well, which takes files dropped on it too, as it says under
/// its name and to a screen reader.
fn drop_hint(row: gpui::Stateful<Div>) -> gpui::Stateful<Div> {
    row.aria_description(tr("chat-attach-or-drop"))
}

/// The attach well's title: its name, shown and read aloud alike, so a
/// screen reader, Voice Control and Cua find the words on screen.
fn well_title() -> gpui::Text {
    gpui::text!(tr("chat-attach"))
}

/// How much the strip's controls say in words: a narrow window drops the
/// integrations' word, then the mode's name. Their tooltips and accessible
/// names still say it all.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum StripFit {
    #[default]
    Full,
    /// The integrations' number alone.
    Count,
    /// The mode's icon alone as well.
    Icons,
}

/// The strip's padding either side, and the gap between its two groups.
const STRIP_PADDING: gpui::Pixels = px(3.);
const STRIP_GAP: gpui::Pixels = px(8.);
/// Gap between the integrations button and the permission mode button.
const STRIP_BUTTON_GAP: gpui::Pixels = px(2.);

impl StripFit {
    /// Choose the widest fit whose precomputed group widths fit within `width`.
    /// Pure single-frame sizing: zero multi-frame layout feedback loops.
    pub(super) fn choose_for_widths(
        width: Option<gpui::Pixels>,
        full_left: gpui::Pixels,
        count_left: gpui::Pixels,
        right: gpui::Pixels,
    ) -> Self {
        let Some(width) = width else {
            return StripFit::Full;
        };
        let room = width - STRIP_PADDING * 2. - if right > px(0.) { STRIP_GAP } else { px(0.) };
        if full_left + right <= room + px(0.5) {
            StripFit::Full
        } else if count_left + right <= room + px(0.5) {
            StripFit::Count
        } else {
            StripFit::Icons
        }
    }
}

/// Precomputed strip group widths so `measure_strip_width` can determine
/// whether a measured outer width actually changes the chosen `StripFit`.
#[derive(Clone, Copy)]
struct StripMetrics {
    fit: StripFit,
    full_left: gpui::Pixels,
    count_left: gpui::Pixels,
    right: gpui::Pixels,
}

/// Compute the strip's exact fit tier in a single frame using weighted text
/// shaping (`single_line_width_weighted`), avoiding multi-frame `MorphText`
/// measurement oscillations and zoom/locale clipping.
fn choose_strip_fit(
    width: Option<gpui::Pixels>,
    window: &Window,
    integrations_full: &str,
    integrations_count: &str,
    mode_label: &str,
    compacting_label: Option<&str>,
) -> StripMetrics {
    let font_size = gpui::rems(0.75).to_pixels(window.rem_size());
    let measure = |text: &str| {
        typography::single_line_width_weighted(
            window,
            text,
            crate::assets::FONT_BODY,
            gpui::FontWeight::MEDIUM,
            font_size,
        )
    };
    // Strip button chrome: px_2 (16px) + 14px leading icon + gap_1p5 (6px) + text + 2px rounding buffer.
    let integrations_btn = |text: &str| px(16. + 14. + 6. + 2.) + measure(text);
    // Mode button chrome: px_2 (16px) + 14px icon + gap_1p5 (6px) + text + gap_1p5 (6px) + 12px chevron + 2px buffer.
    let mode_btn_named = px(16. + 14. + 6. + 6. + 12. + 2.) + measure(mode_label);

    let full_left = integrations_btn(integrations_full) + STRIP_BUTTON_GAP + mode_btn_named;
    let count_left = integrations_btn(integrations_count) + STRIP_BUTTON_GAP + mode_btn_named;
    let right = compacting_label.map_or(px(0.), |label| {
        // px_2 (16px) + 12px spinner + gap_1p5 (6px) + label + 2px buffer.
        px(16. + 12. + 6. + 2.)
            + typography::single_line_width(window, label, crate::assets::FONT_BODY, font_size)
    });
    let fit = StripFit::choose_for_widths(width, full_left, count_left, right);
    StripMetrics {
        fit,
        full_left,
        count_left,
        right,
    }
}

/// Records the strip's outer available width at prepaint. Only requests a
/// redraw when the new width actually changes the chosen `StripFit` tier.
fn measure_strip_width(
    frame: &std::rc::Rc<std::cell::Cell<super::composer::ComposerFrame>>,
    metrics: StripMetrics,
) -> impl IntoElement {
    let frame = frame.clone();
    gpui::canvas(
        move |bounds, window, _| {
            let mut measured = frame.get();
            let width = Some(bounds.size.width);
            if measured.strip_width != width {
                measured.strip_width = width;
                frame.set(measured);
                let next = StripFit::choose_for_widths(
                    width,
                    metrics.full_left,
                    metrics.count_left,
                    metrics.right,
                );
                if next != metrics.fit {
                    window.request_animation_frame();
                }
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
        .map(|button| theme::plate(button, STRIP_BUTTON_RADIUS))
        .text_xs()
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(gpui::rgb(theme::text_secondary()))
        .when(open, |el| el.bg(gpui::rgb(theme::bg_sidebar_pill())))
        .hover_bg(gpui::rgb(theme::bg_sidebar_pill()))
        .hover(|style| style.cursor_pointer())
        .active(|style| style.bg(gpui::rgb(theme::bg_sidebar_row_selected())))
}

impl ChatScreen {
    /// The composer in its frame, on a new task and in a conversation: a
    /// tray 4 px around the box whose top strip carries the task's
    /// settings. The frame's fill and line sit on a layer of their own.
    pub(super) fn render_composer_frame(
        &mut self,
        composer_box: gpui::Stateful<Div>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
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
            // A material that cuts the box as a plate cuts the frame to
            // match, so the box's cut corners stay inside it.
            .map(|frame| theme::plate(frame, FRAME_RADIUS))
            .when(fills, |frame| frame.flex_1().min_h_0())
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .map(|frame| theme::plate(frame, FRAME_RADIUS))
                    .bg(gpui::rgb(theme::bg_composer_tray()))
                    .border_1()
                    .border_color(gpui::rgb(theme::composer_frame_border()))
                    .shadow(composer_shadow()),
            )
            .when_some(
                theme::scene::active(cx)
                    .filter(|_| self.selected_session.is_some() && !fills)
                    .and_then(|scene| scene.composer),
                |frame, trim| frame.child(trim()),
            )
            .child(self.render_strip(selected, window, cx))
            .child(composer_box)
    }

    /// The strip: the task's integrations and permission mode, and, only
    /// while the task compacts, a quiet status saying so. Nothing else
    /// about the context window shows here.
    fn render_strip(
        &mut self,
        selected: Option<ComposerControl>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let chip = self.permission_chip_view();
        let integrations_full = self.integrations_count_label();
        let integrations_count = self
            .composer_view
            .strip_words
            .count
            .get(self.mcp_enabled_count, || {
                self.mcp_enabled_count.to_string().into()
            });
        let mode_text = tr(mode_label(chip.displayed_mode));
        let compacting_text = self.compacting().then(|| tr("chat-compacting"));
        let measured = self.composer_frame.get();
        let metrics = choose_strip_fit(
            measured.strip_width,
            window,
            &integrations_full,
            &integrations_count,
            &mode_text,
            compacting_text.as_deref(),
        );
        let fit = metrics.fit;
        let compacting = compacting_text.map(|status| {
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
        div()
            .debug_selector(|| "composer-strip".to_string())
            .relative()
            .h(STRIP_HEIGHT)
            .px(STRIP_PADDING)
            .flex()
            .items_center()
            .justify_between()
            .gap(STRIP_GAP)
            .child(measure_strip_width(&self.composer_frame, metrics))
            .child(
                // The room a compaction's status leaves; the controls keep to it.
                div().flex().flex_1().min_w_0().overflow_hidden().child(
                    div()
                        .relative()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(STRIP_BUTTON_GAP)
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
                    .debug_selector(|| "composer-strip-status".to_string())
                    .relative()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .flex_none()
                    .children(compacting),
            )
    }

    /// How many integrations are on, as the strip writes it, which is also
    /// their accessible name.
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

    /// What the integrations' tooltip says: the ones on, how to get some,
    /// or, for a new task whose list is not read yet, why it has none.
    pub(super) fn integrations_tooltip(&self) -> SharedString {
        let none_on = if self.usable_integrations().next().is_some() {
            "chat-integrations-turn-on"
        } else {
            self.integrations_unknown_text()
                .unwrap_or("chat-setup-integrations")
        };
        let key = (
            crate::ui::i18n::current_locale(),
            self.mcp_enabled_count,
            self.integrations_on_names.clone(),
            none_on,
        );
        self.composer_view.strip_words.integrations.get(key, || {
            if self.mcp_enabled_count > 0 {
                self.messages.get(
                    "chat-integrations-on-tooltip",
                    [("names", self.integrations_on_names.to_string().into())],
                )
            } else {
                tr(none_on)
            }
        })
    }

    /// Why a new task's integrations list has none yet: it is on its way,
    /// or could not be read. `None` once it has been read.
    pub(super) fn integrations_unknown_text(&self) -> Option<&'static str> {
        self.integrations_unknown()
            .then_some(if self.draft_mcp_failed {
                "chat-integrations-unavailable"
            } else {
                "chat-integrations-loading"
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
                StripFit::Count | StripFit::Icons => morph_text(
                    ("composer-integrations-count", 1usize),
                    self.composer_view
                        .strip_words
                        .count
                        .get(self.mcp_enabled_count, || {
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
    fn mode_chip_words(
        &self,
        chip: &super::settings_state::PermissionChipView,
        named: bool,
    ) -> (SharedString, SharedString) {
        let mode = chip.displayed_mode;
        let with_mode = |key: &'static str, mode: AgentPermissionMode| {
            note_with_mode(&self.messages, key, mode)
        };
        if chip.read_only_unsupported {
            return (
                tr(mode_chip_label(mode)),
                tr("runtime-error-remote-task-settings-unsupported"),
            );
        }
        if chip.is_pending {
            match chip.intermediate_mode {
                Some(may) => (
                    with_mode("chat-mode-changing-chip", mode),
                    with_mode("chat-mode-changing-between-note", may),
                ),
                None => (
                    with_mode("chat-mode-changing-chip", mode),
                    with_mode("chat-mode-changing-note", chip.confirmed_mode),
                ),
            }
        } else if named {
            (tr(mode_chip_label(mode)), tr("chat-mode"))
        } else {
            (tr(mode_chip_label(mode)), tr(mode_label(mode)))
        }
    }

    /// The mode chip's tooltip, its description but for one thing: a chip
    /// that shows a change on its way without its name, only its icon,
    /// names the mode picked there too.
    pub(super) fn mode_chip_tooltip(
        &self,
        chip: &super::settings_state::PermissionChipView,
        named: bool,
    ) -> SharedString {
        let (label, note) = self.mode_chip_words(chip, named);
        if named || !chip.is_pending {
            return note;
        }
        // One cache bucket per mode picked, keyed by the note.
        let bucket = match chip.displayed_mode {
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
        let chip = self.permission_chip_view();
        let note = if chip.read_only_unsupported {
            tr("runtime-error-remote-task-settings-unsupported")
        } else if chip.is_pending {
            self.mode_chip_words(&chip, true).1
        } else {
            mode_note_text(&self.messages, chip.displayed_mode)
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
        let chip = self.permission_chip_view();
        let mode = chip.displayed_mode;
        let open = self.popup.is_open(&ChatPopup::Mode);
        // Full access runs everything without asking, so it stays warm,
        // once the task has it: a change on its way or unsupported host stays muted.
        let ink = if chip.is_pending || chip.read_only_unsupported {
            theme::text_muted()
        } else if mode == AgentPermissionMode::FullAccess {
            theme::accent_ink_strong()
        } else {
            theme::text_secondary()
        };
        let index = MODES.iter().position(|each| *each == mode).unwrap_or(1);
        // Without its name, the mode's tooltip says it.
        let named = fit != StripFit::Icons;
        let (label, description) = self.mode_chip_words(&chip, named);
        let tooltip = self.mode_chip_tooltip(&chip, named);
        // A change that lands at once never flashes the spinner. Its muted
        // ink and words say it is on its way from the start, so the pick
        // never reads as settled before it is.
        let mark = if chip.is_pending && chip.spinner_due {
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
            .when(chip.is_pending || chip.read_only_unsupported, |el| {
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

    /// The permission mode, stepped by Left and Right in its popover.
    fn step_permission_mode(&mut self, delta: i32, cx: &mut Context<Self>) {
        let chip = self.permission_chip_view();
        if chip.read_only_unsupported {
            return;
        }
        let index = MODES
            .iter()
            .position(|mode| *mode == chip.displayed_mode)
            .unwrap_or(1) as i32;
        let next = (index + delta.signum()).clamp(0, MODES.len() as i32 - 1) as usize;
        self.set_permission_mode(MODES[next], cx);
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
        let chip = self.permission_chip_view();
        let mode = chip.displayed_mode;
        let read_only = chip.read_only_unsupported;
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
            let ink = if read_only {
                theme::text_muted()
            } else {
                match (current, each) {
                    (true, AgentPermissionMode::FullAccess) => theme::accent_ink_strong(),
                    (true, _) => theme::text_heading(),
                    (false, _) => theme::text_muted(),
                }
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
                .when(read_only, |el| el.aria_disabled(true))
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
                .when(!read_only && !current, |el| {
                    el.hover(|style| style.text_color(gpui::rgb(theme::text_secondary())))
                })
                .when(!read_only, |el| {
                    el.cursor_pointer()
                        .on_click(cx.listener(move |this, _event, _window, cx| {
                            // Always route through SettingsStore so bouncing back to the
                            // previous mode while a save is still in flight works cleanly.
                            cx.stop_propagation();
                            this.set_permission_mode(each, cx);
                        }))
                })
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
        let menu = menu.header(tr("chat-mode")).item(row).child(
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
        );
        if read_only {
            menu.pinned(
                MenuItem::new(
                    "mode-remote-update",
                    tr("chat-remote-update-action"),
                    |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                        cx.emit(OpenSettingsSection(Section::Remote));
                    },
                )
                .style(|row| row.text_color(gpui::rgb(theme::accent_ink_strong()))),
            )
        } else {
            menu
        }
    }

    /// The permissions popover from the strip. The modes' control is its
    /// only row, so Left and Right reach it from anywhere and show where
    /// they landed.
    pub(super) fn permissions_menu(&self, window: &Window, cx: &mut Context<Self>) -> Menu<Self> {
        let menu = Menu::new(
            "mode-menu",
            permissions_menu_width(
                window,
                &self.messages,
                &self.composer_view.permissions_width,
            ),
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
    ) -> MenuItem<Self> {
        let name = server.name.clone();
        let kind = server.kind;
        let enabled = server.enabled;
        let description = super::composer::composer_integration_description(server);
        let item = MenuItem::new(
            SharedString::from(format!("mcp-{kind:?}-{name}")),
            server.display_name.clone(),
            move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                this.toggle_session_mcp(name.clone(), kind, !enabled, cx);
            },
        )
        .switch(enabled)
        .style(move |row| {
            if description.is_empty() {
                row
            } else {
                row.tooltip(widgets::tooltip(description, None))
            }
        });
        // On but unable to run, such as computer use without its grants:
        // the row says so, and its switch can still turn it off.
        if server.available {
            item
        } else {
            item.note(tr("chat-setup-integrations"))
        }
    }

    fn manage_integrations_item(&self) -> MenuItem<Self> {
        MenuItem::new(
            "mcp-manage",
            tr("chat-manage-integrations"),
            |_: &mut Self, _: &mut Window, cx: &mut Context<Self>| {
                cx.emit(OpenSettingsSection(Section::Integrations));
            },
        )
        .style(|row| row.text_color(gpui::rgb(theme::accent_ink_strong())))
    }

    /// The task's integrations, each with a switch, in one compact list
    /// that keeps Manage in view under it however long it runs. A new
    /// task's list not read yet says why it has none, rather than that
    /// there are none.
    pub(super) fn integrations_menu(&self) -> Menu<Self> {
        let mut menu = Menu::new("integrations-menu", px(320.))
            .label(tr("chat-integrations"))
            .max_height(px(440.))
            .application_vim(self.application_vim_enabled)
            .header(tr("chat-integrations-for-task"));
        let mut any = false;
        for server in self.usable_integrations() {
            any = true;
            menu = menu.item(self.integration_item(server));
        }
        if !any {
            let empty = self
                .integrations_unknown_text()
                .unwrap_or("chat-no-integrations");
            menu = menu.child(
                div()
                    .debug_selector(move || format!("integrations-empty: {empty}"))
                    .px_3()
                    .py_2()
                    .text_sm()
                    .text_color(gpui::rgb(theme::text_muted()))
                    .child(gpui::text!(tr(empty))),
            );
        }
        menu.pinned(self.manage_integrations_item())
    }

    /// `+`: one well to click or drop files on, and how to paste an image.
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
            .composer_view
            .attach_paste_key
            .borrow_mut()
            .get_or_insert_with(|| {
                window
                    .highest_precedence_binding_for_action_in_context(
                        &crate::ui::text_input::Paste,
                        gpui::KeyContext::parse("AttachMenu").unwrap_or_default(),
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

    /// The strip keeps the widest fit whose precomputed group widths fit in one frame.
    #[test]
    fn the_strip_gives_up_words_only_as_it_must() {
        let width = Some(px(300.) + STRIP_PADDING * 2. + STRIP_GAP);
        assert_eq!(
            StripFit::choose_for_widths(None, px(180.), px(150.), px(120.)),
            StripFit::Full
        );
        assert_eq!(
            StripFit::choose_for_widths(width, px(180.), px(150.), px(120.)),
            StripFit::Full
        );
        assert_eq!(
            StripFit::choose_for_widths(width, px(260.), px(170.), px(120.)),
            StripFit::Count
        );
        assert_eq!(
            StripFit::choose_for_widths(width, px(260.), px(230.), px(120.)),
            StripFit::Icons
        );
        assert_eq!(
            StripFit::choose_for_widths(width, px(400.), px(400.), px(120.)),
            StripFit::Icons,
            "the last fit when nothing fits"
        );
    }

    /// The attach well's hint reaches a screen reader: files can be
    /// dropped on it.
    #[test]
    fn the_attach_wells_hint_is_a_description() {
        use gpui::Element as _;
        let _locale = crate::ui::i18n::TestLocalizationGuard::enable();
        let row = drop_hint(div().id("attach-well").role(gpui::Role::MenuItem));
        let mut node = gpui::accesskit::Node::new(gpui::Role::MenuItem);
        row.write_a11y_info(&mut node);
        assert_eq!(node.description(), Some(tr("chat-attach-or-drop").as_ref()));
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
