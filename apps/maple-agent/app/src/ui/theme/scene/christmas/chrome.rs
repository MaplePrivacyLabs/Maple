//! Snow on the rim of a message and a gilt star between the language and
//! Copy. Both live in space that the text already leaves free.

use gpui::{
    App, Background, ColorSpace, Div, Window, canvas, div, linear_color_stop, linear_gradient,
    prelude::*, px, rgb,
};

use super::super::{Rect, artwork, rect};

const BUTTON: u32 = 0x762f40;
const BUTTON_HOVER: u32 = 0x934058;
const SNOWCAP: &[u8] = include_bytes!("snowcap.svg");
const WINTER_STAR: &[u8] = include_bytes!("winter-star.svg");
const MESSAGE: [u32; 2] = [0x0d332c, 0x202438];
const CODE_HEADER: [u32; 2] = [0x123332, 0x16283a];

fn enamel([start, end]: [u32; 2]) -> Background {
    linear_gradient(
        108.,
        linear_color_stop(rgb(start), 0.),
        linear_color_stop(rgb(end), 1.),
    )
    .color_space(ColorSpace::Oklab)
}

/// Airmail for New Task, with a route that disappears from left to
/// right as a translated button label takes more room.
pub(super) fn new_task(button: gpui::Stateful<Div>) -> crate::ui::motion::HoverBackground {
    use crate::ui::motion::HoverBg as _;
    button
        .bg(rgb(BUTTON))
        .border_color(rgb(0xbb8b59))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .self_stretch()
                .relative()
                .overflow_hidden()
                .child(canvas(|_, _, _| {}, airmail).absolute().inset_0()),
        )
        .hover_bg(rgb(BUTTON_HOVER))
}

fn airmail(bounds: Rect, _: (), window: &mut Window, cx: &mut App) {
    let scale = (bounds.size.height / px(34.)).min(1.);
    if scale < 0.45 || bounds.size.width < px(46.) * scale {
        return;
    }
    let x = bounds.right().as_f32() - 122. * scale;
    let y = bounds.center().y.as_f32() - 17. * scale;
    artwork(
        include_bytes!("airmail.svg"),
        rect(x, y, 122. * scale, 34. * scale),
        window,
        cx,
    );
    artwork(
        include_bytes!("envelope.svg"),
        rect(x + 80. * scale, y + 7. * scale, 28. * scale, 20. * scale),
        window,
        cx,
    );
}

pub(super) fn selected_task() -> Div {
    // The existing checkbox takes this same space on hover or selection.
    div()
        .absolute()
        .left(px(5.))
        .top_0()
        .bottom_0()
        .w(px(24.))
        .child(
            canvas(
                |_, _, _| {},
                |bounds, _, window, cx| {
                    let center = bounds.center();
                    let x = center.x.as_f32();
                    let y = center.y.as_f32();
                    let height = bounds.size.height.as_f32();
                    let d = 18.0_f32.min(height * 0.63);
                    let stem = (height * 0.5 - d * 0.5).max(0.);
                    if stem > 1. {
                        window.paint_quad(gpui::fill(
                            rect(x - 0.5, y - 0.5 * height, 1., stem + 1.),
                            rgb(0xe4c271).opacity(0.8),
                        ));
                    }
                    super::glow(window, x, y, 13., 0xffc24b, 0.38);
                    artwork(
                        include_bytes!("gold.svg"),
                        rect(x - d * 0.5, y - d * 0.6, d, d * 1.2),
                        window,
                        cx,
                    );
                },
            )
            .absolute()
            .inset_0(),
        )
}

pub(super) fn composer() -> Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(16.))
        .child(canvas(|_, _, _| {}, frost).absolute().inset_0())
}

fn frost(bounds: Rect, _: (), window: &mut Window, cx: &mut App) {
    // Use the clear strip above the tray's controls. A narrower editor
    // shortens the two banks but keeps their curved ends on the rim.
    let width = bounds.size.width.as_f32();
    if width < 228. {
        return;
    }
    let Some(ice) = super::super::asset(include_bytes!("frost.svg"), window, cx) else {
        return;
    };
    let top = bounds.top().as_f32() - 6.;
    for (row, x, clip_x, w) in [
        (
            0.,
            bounds.left().as_f32(),
            bounds.left().as_f32(),
            (width * 0.4).min(132.),
        ),
        (
            24.,
            bounds.right().as_f32() - 264.,
            bounds.right().as_f32() - (width * 0.57).min(264.),
            (width * 0.57).min(264.),
        ),
    ] {
        let _ = window.paint_image(
            rect(clip_x, top, w, 22.),
            rect(x, top - row, 264., 46.),
            Default::default(),
            ice.clone(),
            0,
            false,
        );
    }
}

pub(super) fn message(bubble: Div) -> Div {
    bubble
        .relative()
        .bg(enamel(MESSAGE))
        .border_color(rgb(0xa28b58))
        // GPUI includes absolute children in scroll extents. Lay out
        // inside the pending-send bubble's padding, then paint on its rim.
        .child(
            canvas(|_, _, _| {}, snowcap)
                .absolute()
                .top_2()
                .bottom_2()
                .left_4()
                .right_4(),
        )
}

fn snowcap(bounds: Rect, _: (), window: &mut Window, cx: &mut App) {
    // Even the smaller side-thread bubble has .px_3() and .py_1p5().
    // Keep the crest within those insets, including at smaller rem sizes.
    let rem = window.rem_size();
    let scale = (rem / px(16.))
        .min((bounds.size.width + rem * 2.) / px(148.))
        .min((bounds.size.height + rem) / px(30.))
        .min(1.);
    if scale >= 0.45 {
        let corner = rect(
            (bounds.right() + rem).as_f32() - 132. * scale,
            (bounds.top() - rem * 0.5).as_f32(),
            132. * scale,
            26. * scale,
        );
        artwork(SNOWCAP, corner, window, cx);
    }
}

pub(super) fn code_header(header: Div) -> Div {
    header
        .bg(enamel(CODE_HEADER))
        .border_color(rgb(0x546356))
        // A zero-basis flex child occupies only the remaining width.
        // The button and label determine the height and never move.
        .child(
            div()
                .flex_1()
                .min_w_0()
                .self_stretch()
                .relative()
                .overflow_hidden()
                .child(canvas(|_, _, _| {}, winter_star).absolute().inset_0()),
        )
}

fn winter_star(bounds: Rect, _: (), window: &mut Window, cx: &mut App) {
    let scale = (bounds.size.height / px(26.)).min(1.);
    if scale < 0.5 || bounds.size.width < px(112.) * scale {
        return;
    }
    // A narrow code block crops the tapering threads, never the holly.
    let center = bounds.center();
    let ornament = rect(
        center.x.as_f32() - 148. * scale,
        center.y.as_f32() - 13. * scale,
        296. * scale,
        26. * scale,
    );
    artwork(WINTER_STAR, ornament, window, cx);
}

#[cfg(test)]
mod tests {
    use super::super::super::assert_artwork;
    use super::*;
    use crate::ui::theme::{PaletteId, contrast, contrast_tests};

    #[test]
    fn enamel_keeps_selected_text_and_code_controls_legible() {
        let christmas = PaletteId::WinterVillage.theme();
        contrast_tests::assert_chat_surfaces(christmas, MESSAGE, CODE_HEADER);
        for bg in [BUTTON, BUTTON_HOVER] {
            assert!(contrast(christmas.colors.text_primary, bg) >= 4.5);
        }
    }

    #[gpui::test]
    fn the_snowcap_keeps_the_message_text_clear(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        assert_artwork(&renderer, WINTER_STAR, 296, 26);
        assert_artwork(&renderer, include_bytes!("airmail.svg"), 122, 34);
        assert_artwork(&renderer, include_bytes!("frost.svg"), 264, 46);
        assert_artwork(&renderer, SNOWCAP, 132, 26);

        // The cap is pinned to the top right. At 2× its opaque pixels
        // must stay in the 6pt top and 12pt right padding of a 16pt rem.
        let svg = renderer.parse_svg(SNOWCAP).unwrap();
        let image = renderer.render_parsed(&svg, 1.).unwrap();
        for row in image
            .as_bytes(0)
            .unwrap()
            .as_chunks::<{ 132 * 2 * 4 }>()
            .0
            .iter()
            .skip(6 * 2)
        {
            assert!(
                row[..(132 - 12) * 2 * 4]
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[3] == 0)
            );
        }
    }
}
