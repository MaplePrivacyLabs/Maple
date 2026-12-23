//! An early spring sunrise, framed with two branches and paper lanterns.
use std::f32::consts::TAU;

use gpui::{App, PathBuilder, Window, fill, linear_color_stop, linear_gradient, point, px, rgb};

use super::{Frame, Rect, Sheet, artwork, glow, motion, rect};

pub(super) const BRANCHES: &[u8] = include_bytes!("canopy.svg");
pub(super) const LANTERN: &[u8] = include_bytes!("lantern.svg");
const BELL: &[u8] = include_bytes!("bell.svg");

pub(super) fn dawn(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    let width = bounds.size.width.as_f32();
    let height = bounds.size.height.as_f32().min(340.);
    let x = bounds.left().as_f32();
    let y = bounds.top().as_f32();
    let breeze = frame.seconds / motion::SCENE_DRIFT.as_secs_f32() * TAU;
    artwork(
        include_bytes!("dawn.svg"),
        rect(x, y, width, height),
        window,
        cx,
    );
    let scale = (width / 950.).min(height / 245.).min(1.3);
    let sun = 150. * scale;
    artwork(
        include_bytes!("sun.svg"),
        rect(
            x + 0.60 * width - 0.5 * sun,
            y + height * 0.28 - 0.5 * sun,
            sun,
            sun,
        ),
        window,
        cx,
    );
    let u = (width / 850.).min(height / 238.).min(1.4);
    artwork(
        include_bytes!("fuji.svg"),
        rect(
            x + 0.51 * width - 362. * u,
            y + 0.81 * height - 146. * u,
            724. * u,
            192. * u,
        ),
        window,
        cx,
    );
    // The watercolor wash dissolves into the paper. A final fade covers
    // the texture's last row on displays with a fractional scale factor.
    let fade = rect(x, y + height * 0.84, width, height * 0.16 + 1.);
    let paper = rgb(crate::ui::theme::bg_app());
    window.paint_quad(fill(
        fade,
        linear_gradient(
            180.,
            linear_color_stop(paper.opacity(0.), 0.),
            linear_color_stop(paper, 0.86),
        ),
    ));
    if height >= 94. {
        cranes(bounds, u, breeze, window);
    }
}

pub(super) fn conversation(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    // Changing the transcript reveals more of the same view.
    let mut sky = bounds;
    sky.size.height = (bounds.size.width * 0.18).clamp(px(141.), px(224.));
    dawn(sky, frame, window, cx);
    if bounds.size.height < sky.size.height {
        super::super::fade_horizon(bounds, px(26.), window);
    }
}

pub(super) fn canopy(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    let Some(sheet) = Sheet::load(BRANCHES, window, cx) else {
        return;
    };
    let w = bounds.size.width.as_f32();
    let h = bounds.size.height.as_f32();
    let y = bounds.top().as_f32();
    let x = bounds.left().as_f32();
    let wind = frame.seconds / motion::SCENE_DRIFT.as_secs_f32() * TAU;
    let scale = (w / 960.).min(h / 257.).min(1.28);
    let u = scale.max((w / 1480.).min(h / 131.)).min(1.38);
    if scale >= 0.45 {
        for (anchor, length, width, bell, phase) in [
            (x + 157. * u, 121., 58., false, 0.09),
            (x + 247. * u, 153., 31., true, 0.42),
            (x + w - 124. * u, 146., 49., false, 0.21),
            (x + w - 220. * u, 104., 31., false, 0.66),
        ] {
            pendant(
                [
                    anchor,
                    y + 31. * scale,
                    (length - 31.) * scale,
                    width * scale,
                ],
                bell,
                wind + phase,
                window,
                cx,
            );
        }
    }
    let sway = (wind * 2.).sin() * 2.;
    sheet.draw(
        [0., 0., 464., 228.],
        rect(x - 4., y - 4., (424. + sway) * u, 208. * u),
        window,
    );
    sheet.draw(
        [0., 232., 464., 188.],
        rect(
            x + w - (380. - sway) * u,
            y - 4.,
            (384. - sway) * u,
            156. * u,
        ),
        window,
    );
}

/// The cord, eyelet and lantern meet even as the breeze reverses.
pub(super) fn pendant(
    [x, y, length, width]: [f32; 4],
    bell: bool,
    wind: f32,
    window: &mut Window,
    cx: &mut App,
) {
    // Phase belongs to a placement. A resize may change the cord length
    // and lamp width without moving the pendulum forward in time.
    let angle = 0.067 * (wind * if bell { 7. } else { 5. }).sin();
    let end = x + length * angle.sin();
    let top = y + length * angle.cos();
    let (sprite, ratio) = if bell {
        (BELL, 142. / 72.)
    } else {
        (LANTERN, 142. / 92.)
    };
    if artwork(
        sprite,
        rect(end - width * 0.5, top, width, width * ratio),
        window,
        cx,
    ) {
        let mut thread = PathBuilder::stroke(px(0.94));
        thread.move_to(point(px(x), px(y)));
        thread.line_to(point(px(end), px(top + 1.)));
        if let Ok(path) = thread.build() {
            window.paint_path(path, rgb(0x93435c));
        }
        if !bell {
            glow(
                window,
                end,
                top + 0.54 * width,
                width * 0.65,
                0xffb852,
                0.22 + 0.08 * (wind * 6.).sin(),
            );
        }
    }
}

fn cranes(b: Rect, scale: f32, wind: f32, window: &mut Window) {
    let width = b.size.width.as_f32();
    let t = (wind / TAU + 0.37).fract();
    let x = b.left().as_f32() + width * (t * 1.22 - 0.11);
    let y = b.top().as_f32() + 0.32 * b.size.height.as_f32().min(340.) + scale * 16. * wind.sin();
    for (i, (dx, dy, size)) in [
        (0., 0., 1.),
        (-19., -14., 0.78),
        (-33., 6., 0.68),
        (-50., -20., 0.54),
    ]
    .into_iter()
    .enumerate()
    {
        let u = size * scale;
        let at = |a: f32, c: f32| point(px(x + scale * dx + u * a), px(y + scale * dy + u * c));
        let spread = 7. * (wind * 21. + i as f32 * 2.3).sin();
        let mut bird = PathBuilder::fill();
        bird.move_to(at(-11., spread));
        bird.curve_to(at(0., 0.), at(-4., spread - 4.));
        bird.curve_to(at(11., spread - 1.), at(5., spread - 5.));
        bird.curve_to(at(2., 1.), at(5., spread - 2.));
        bird.line_to(at(7., 0.));
        bird.line_to(at(5., 1.5));
        bird.line_to(at(-3., 2.));
        bird.curve_to(at(-11., spread), at(-4., spread - 2.));
        bird.close();
        if let Ok(path) = bird.build() {
            window.paint_path(path, rgb(0x61354d).opacity(0.81));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::assert_artwork;
    use super::*;

    #[gpui::test]
    fn sky_layers_render_at_design_scale(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for (bytes, width, height) in [
            (BRANCHES, 464, 656),
            (LANTERN, 92, 142),
            (BELL, 72, 142),
            (include_bytes!("sun.svg"), 168, 168),
            (include_bytes!("fuji.svg"), 724, 192),
            (include_bytes!("dawn.svg"), 840, 216),
            (include_bytes!("petals.svg"), 112, 28),
        ] {
            assert_artwork(&renderer, bytes, width, height);
        }
    }

    #[gpui::test]
    fn chat_branches_taper_before_the_edge_of_each_tile(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        let image = renderer
            .render_parsed(&renderer.parse_svg(BRANCHES).unwrap(), 1.)
            .unwrap();
        let pixels = image.as_bytes(0).unwrap().as_chunks::<4>().0;
        for row in &pixels.as_chunks::<928>().0[424 * 2..536 * 2] {
            assert!(row[223 * 2..233 * 2].iter().all(|p| p[3] == 0));
        }
    }
}
