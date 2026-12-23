//! Custom window title bar, drawn only when the system draws none (see
//! `super::decorations`). That is the case on GNOME, whose compositor
//! leaves every window undecorated: a drag region with a centered title
//! plus round minimize, maximize, and close controls.

use crate::ui::motion::HoverBg as _;
use gpui::{Context, Div, Pixels, SharedString, Window, div, prelude::*, px};

use super::decorations::system_draws_titlebar;
use super::theme;

/// Window title. The system bar and the app's own bar show the same text,
/// and only one of them is ever on screen (see `super::decorations`).
pub const WINDOW_TITLE: &str = crate::profile::DISPLAY_NAME;

/// On macOS the system title bar is transparent and the app's own top
/// row sits under it, so the window controls float over the content.
pub const TRANSPARENT_TITLEBAR: bool = cfg!(target_os = "macos");

/// Where the traffic lights sit when the bar is transparent.
pub const TRAFFIC_LIGHT_POSITION: gpui::Point<Pixels> = gpui::point(px(12.), px(12.));

/// Vertical room the traffic lights take at the top of a column, for a
/// row that sits under them instead of beside them.
const TRAFFIC_LIGHT_ROW: Pixels = px(36.);

/// Where the first toolbar button starts beside the traffic lights: past
/// their 78 px, after an 8 px gap. The task header's toolbar and Settings'
/// Back both start here.
pub const TRAFFIC_LIGHT_TOOLBAR_LEFT: Pixels = px(86.);

/// Height of the title bar row at the top of each screen's canvas, as tall
/// as the traffic lights' row. The task header and Settings share it, so
/// their content starts on one line on both screens.
pub const TITLE_BAR_HEIGHT: Pixels = px(36.);

/// Height of the first row of a sidebar column: the task sidebar's
/// wordmark, Settings' title.
pub const SIDEBAR_ROW_HEIGHT: Pixels = px(28.);

/// Top of a `SIDEBAR_ROW_HEIGHT` row centered in the title bar: the task
/// header's toolbar and Settings' Back, and without traffic lights each
/// sidebar's first row.
pub fn title_bar_row_top() -> Pixels {
    (TITLE_BAR_HEIGHT - SIDEBAR_ROW_HEIGHT) / 2.
}

/// Top of a sidebar column's first row. Under traffic lights it starts
/// below them; without them it is centered in the title bar.
pub fn sidebar_row_top() -> Pixels {
    if TRANSPARENT_TITLEBAR {
        TRAFFIC_LIGHT_ROW
    } else {
        title_bar_row_top()
    }
}

/// A screen's title: the task's in the task header, "Settings" at the top
/// of its sidebar. One style, so a title reads the same on every screen.
pub fn title(text: impl Into<SharedString>) -> Div {
    div()
        .truncate()
        .text_lg()
        .line_height(px(24.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(gpui::rgb(theme::text_primary()))
        .child(text.into())
}

/// Make an element behave like the title bar it is standing in for: a
/// press on its empty area drags the window and a double press zooms it,
/// the way AppKit's bar does. Interactive children stop the press with
/// `cx.stop_propagation()` so a click on them does not start a drag.
pub fn drag_region<E>(element: E) -> E
where
    E: gpui::InteractiveElement + gpui::StatefulInteractiveElement,
{
    if !TRANSPARENT_TITLEBAR {
        return element;
    }
    element
        .window_control_area(gpui::WindowControlArea::Drag)
        .on_mouse_down(gpui::MouseButton::Left, |event, window, _cx| {
            if event.click_count >= 2 {
                #[cfg(target_os = "macos")]
                window.titlebar_double_click();
            } else {
                window.start_window_move();
            }
        })
}

/// An invisible strip along the top edge for screens with no top row of
/// their own (login, the restoring placeholder), so the window still
/// drags there.
pub fn drag_strip() -> gpui::Stateful<gpui::Div> {
    drag_region(
        div()
            .id("titlebar-drag-strip")
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .h(BAR_HEIGHT),
    )
}

const BAR_HEIGHT: Pixels = px(40.);
const CONTROL_SIZE: Pixels = px(24.);

/// The height of the page under the app's own bar: the window's, less the
/// bar when it is drawn. Sidebars fill it, so a sheet behind one lines up
/// with the pieces its parts draw only when every part measures from here.
pub fn page_height(window: &Window, cx: &gpui::App) -> Pixels {
    let height = window.viewport_size().height;
    if system_draws_titlebar(window, cx) {
        height
    } else {
        height - BAR_HEIGHT
    }
}

pub struct TitleBar {
    title: SharedString,
}

impl TitleBar {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
        }
    }

    /// App version for display, from the workspace manifest.
    pub fn version() -> &'static str {
        env!("CARGO_PKG_VERSION")
    }
}

impl Render for TitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if system_draws_titlebar(window, cx) {
            // The window already has a title bar. A second one is the bug
            // this check exists to prevent.
            return div().into_any_element();
        }

        let controls = window.window_controls();
        div()
            .id("title-bar")
            .relative()
            .flex()
            .items_center()
            .justify_end()
            .w_full()
            .h(BAR_HEIGHT)
            .pr_3()
            .bg(gpui::rgb(theme::bg_sidebar()))
            // Any press in the bar that is not on a control starts a window
            // drag, which is the standard title-bar behavior. A double
            // press toggles maximize instead.
            .on_mouse_down(gpui::MouseButton::Left, |event, window, _| {
                if event.click_count >= 2 {
                    window.zoom_window();
                } else {
                    window.start_window_move();
                }
            })
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_sm()
                    .font_weight(gpui::FontWeight::BOLD)
                    .text_color(gpui::rgb(theme::text_primary()))
                    .child(self.title.clone()),
            )
            .child(
                div()
                    .relative()
                    .flex()
                    .items_center()
                    .gap_2()
                    .children(controls.minimize.then(|| {
                        control("title-minimize", "—", |window, _cx| {
                            window.minimize_window();
                        })
                    }))
                    .children(controls.maximize.then(|| {
                        control("title-maximize", "▢", |window, _cx| {
                            window.zoom_window();
                        })
                    }))
                    .child(control("title-close", "✕", |window, cx| {
                        crate::desktop::close_window(window, cx);
                    })),
            )
            .into_any_element()
    }
}

fn control(
    id: &'static str,
    label: &'static str,
    action: impl Fn(&mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    div()
        .id(id)
        .role(gpui::Role::Button)
        .aria_label(super::i18n::tr(match id {
            "title-minimize" => "native-minimize",
            "title-maximize" => "native-maximize",
            _ => "native-close",
        }))
        .flex()
        .items_center()
        .justify_center()
        .size(CONTROL_SIZE)
        .rounded_full()
        .bg(gpui::rgb(theme::bg_title_control()))
        .text_xs()
        .text_color(gpui::rgb(theme::text_primary()))
        .hover_bg(gpui::rgb(theme::bg_title_control_hover()))
        .hover(|style| style.cursor_pointer())
        .on_mouse_down(gpui::MouseButton::Left, {
            let action = std::rc::Rc::new(action);
            move |_event, window, cx| {
                // Stop the press from also starting a window drag.
                cx.stop_propagation();
                action(window, cx);
            }
        })
        .child(label.to_string())
}
