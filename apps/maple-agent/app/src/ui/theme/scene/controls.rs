//! Fixed places where artwork can meet the controls. The host owns each
//! button, label, focus ring and hit target. A recipe supplies colors and
//! small paintings in the space that remains after text layout.

use gpui::{
    App, Background, ColorSpace, Div, Stateful, Window, canvas, div, linear_color_stop,
    linear_gradient, prelude::*, px, rgb,
};

use super::{Rect, Scene, rect, sprites::Sheet};
use crate::ui::motion::{HoverBackground, HoverBg as _};

type Detail = fn(Rect, &mut Window, &mut App);

#[derive(Debug)]
pub(super) struct Button {
    pub(super) base: u32,
    pub(super) hover: u32,
    pub(super) border: u32,
    pub(super) paint: Detail,
}

#[derive(Debug)]
pub(super) struct Rim {
    pub(super) height: f32,
    pub(super) welcome: bool,
    pub(super) paint: Detail,
}

#[derive(Debug)]
pub(super) struct Finish {
    pub(super) stops: [u32; 2],
    pub(super) angle: f32,
    pub(super) border: u32,
}

pub(super) fn gradient(angle: f32, [a, b]: [u32; 2]) -> Background {
    linear_gradient(
        angle,
        linear_color_stop(rgb(a), 0.),
        linear_color_stop(rgb(b), 1.),
    )
    .color_space(ColorSpace::Oklab)
}

impl Finish {
    fn apply(&self, control: Div) -> Div {
        control
            .bg(gradient(self.angle, self.stops))
            .border_color(rgb(self.border))
    }
}

/// A transparent corner on the user bubble. The inset is common to pending,
/// main and side-thread messages, even though their outer padding differs.
#[derive(Debug)]
pub(super) struct Corner {
    pub(super) sheet: &'static [u8],
    pub(super) tile: [f32; 4],
}

impl Corner {
    fn draw(&self, b: Rect, window: &mut Window, cx: &mut App) {
        let rem = window.rem_size();
        let [_, _, w, h] = self.tile;
        let u = (rem / px(16.))
            .min((b.size.width + rem * 2.) / px(w + 16.))
            .min((b.size.height + rem) / px(h + 4.))
            .min(1.);
        if u >= 0.45
            && let Some(sheet) = Sheet::load(self.sheet, window, cx)
        {
            let r = rect(
                (b.right() + rem).as_f32() - w * u,
                (b.top() - rem * 0.5).as_f32(),
                w * u,
                h * u,
            );
            sheet.draw(self.tile, r, window);
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Controls {
    pub(super) new_task: Option<Button>,
    pub(super) selected_task: Option<Detail>,
    pub(super) composer: Option<Rim>,
    pub(super) message: Option<(Finish, Corner)>,
    pub(super) code_header: Option<(Finish, Detail)>,
}

// A zero-basis child yields to the real label and its controls, even in
// translation. Only the artwork is clipped when the row is narrow.
fn spare_space(paint: Detail) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .self_stretch()
        .relative()
        .overflow_hidden()
        .child(
            canvas(|_, _, _| {}, move |b, _, w, cx| paint(b, w, cx))
                .absolute()
                .inset_0(),
        )
}

impl Scene {
    pub(crate) fn new_task(&self, button: Stateful<Div>) -> HoverBackground {
        let Some(finish) = &self.controls.new_task else {
            return button.hover_bg(rgb(super::super::bg_sidebar_row_hover()));
        };
        button
            .bg(rgb(finish.base))
            .border_color(rgb(finish.border))
            .child(spare_space(finish.paint))
            .hover_bg(rgb(finish.hover))
    }

    pub(crate) fn selected_task(&self) -> Option<Div> {
        let paint = self.controls.selected_task?;
        Some(
            div()
                .absolute()
                .left(px(5.))
                .top_0()
                .bottom_0()
                .w(px(24.))
                .child(
                    canvas(|_, _, _| {}, move |b, _, w, cx| paint(b, w, cx))
                        .absolute()
                        .inset_0(),
                ),
        )
    }

    pub(crate) fn composer(&self, welcome: bool) -> Option<Div> {
        let rim = self
            .controls
            .composer
            .as_ref()
            .filter(|rim| !welcome || rim.welcome)?;
        let paint = rim.paint;
        Some(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(rim.height))
                .child(
                    canvas(|_, _, _| {}, move |b, _, w, cx| paint(b, w, cx))
                        .absolute()
                        .inset_0(),
                ),
        )
    }

    pub(crate) fn message(&'static self, bubble: Div) -> Div {
        let Some((finish, corner)) = &self.controls.message else {
            return bubble;
        };
        // Absolute children count toward GPUI's scroll extents. Lay this
        // canvas inside the padding and paint out to the rim.
        finish.apply(bubble.relative()).child(
            canvas(|_, _, _| {}, move |b, _, w, cx| corner.draw(b, w, cx))
                .absolute()
                .top_2()
                .bottom_2()
                .left_4()
                .right_4(),
        )
    }

    pub(crate) fn code_header(&self, header: Div) -> Div {
        let Some((finish, paint)) = &self.controls.code_header else {
            return header;
        };
        finish.apply(header).child(spare_space(*paint))
    }
}

#[cfg(test)]
mod tests {
    use crate::ui::theme::{PaletteId, contrast};

    #[test]
    fn every_control_finish_keeps_its_text_legible() {
        for theme in PaletteId::ALL.map(PaletteId::theme) {
            let Some(scene) = theme.scene() else { continue };
            let p = theme.colors;
            let controls = &scene.controls;
            let readable = |ink, fill| {
                let ratio = contrast(ink, fill);
                assert!(
                    ratio >= 4.5,
                    "{} {ink:06x} on {fill:06x} is {ratio:.2}:1",
                    theme.id
                );
            };
            if let Some(button) = &controls.new_task {
                for fill in [button.base, button.hover] {
                    readable(p.text_primary, fill);
                }
            }
            if let Some((finish, _)) = &controls.message {
                for fill in finish.stops {
                    let selected = gpui::rgb(fill).blend(theme.transcript_selection().to_rgb());
                    readable(p.text_primary, fill);
                    readable(p.text_primary, u32::from(selected) >> 8);
                }
            }
            if let Some((finish, _)) = &controls.code_header {
                for fill in finish.stops {
                    for ink in [p.text_muted, p.text_secondary, p.status_success] {
                        readable(ink, fill);
                    }
                }
            }
        }
    }

    #[gpui::test]
    fn every_message_corner_stays_in_the_smallest_padding(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for theme in PaletteId::ALL.map(PaletteId::theme) {
            let Some((_, corner)) = theme.scene().and_then(|s| s.controls.message.as_ref()) else {
                continue;
            };
            let svg = renderer.parse_svg(corner.sheet).unwrap();
            let image = renderer.render_parsed(&svg, 1.).unwrap();
            let [x, y, width, height] = corner.tile.map(|v| (v * 2.) as usize);
            let stride = image.size(0).width.0 as usize * 4;
            let rows = image.as_bytes(0).unwrap();
            // Even partially opaque pixels must stay inside the side thread's
            // 6pt top or 12pt right padding at a 16pt rem.
            for row in rows[y * stride..(y + height) * stride]
                .chunks_exact(stride)
                .skip(12)
            {
                let text = &row[x * 4..(x + width - 24) * 4];
                assert!(
                    text.as_chunks::<4>().0.iter().all(|p| p[3] == 0),
                    "{}",
                    theme.id
                );
            }
        }
    }
}
