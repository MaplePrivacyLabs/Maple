//! The valley stretches with the window. The nearer illustrations keep their
//! proportions, leaving the snowman room to wave. Lights and smoke use the
//! coordinates of their underlying SVGs.

use std::f32::consts::TAU;

use gpui::{App, Window};

use super::{Frame, Layout, Rect, Region, artwork, dot, glow, rect};
use crate::ui::motion;

const VALLEY: &[u8] = include_bytes!("village/valley.svg");
const SHORE: &[u8] = include_bytes!("village/shore.svg");
const GROVE: &[u8] = include_bytes!("village/grove.svg");
const CHALET: &[u8] = include_bytes!("village/chalet.svg");
const TREE: &[u8] = include_bytes!("village/tree.svg");
const SPRIG: &[u8] = include_bytes!("village/sprig.svg");

/// A clear spot on the ice. Any companion painted here fits between the
/// lamp and the tree, including in a compact preview.
pub(super) const CLEARING: Region = Region::Companion {
    x: 0.65,
    baseline: 0.9,
    scale: 0.72,
};

/// A quiet still life for a corner without room for the full village.
pub(super) fn sprig(bounds: Rect, _frame: Frame, window: &mut Window, cx: &mut App) {
    let scale = (bounds.size.width.as_f32() / 300.)
        .min(bounds.size.height.as_f32() / 90.)
        .min(1.);
    let (w, h) = (300. * scale, 90. * scale);
    let corner = rect(
        bounds.right().as_f32() - w,
        bounds.bottom().as_f32() - h,
        w,
        h,
    );
    artwork(SPRIG, corner, window, cx);
}

pub(super) fn foreground(bounds: Rect) -> (Rect, Rect) {
    let x = bounds.left().as_f32();
    let y = bounds.top().as_f32();
    let w = bounds.size.width.as_f32();
    let h = bounds.size.height.as_f32();
    let scale = h / 220.;
    let chalet = rect(x + 0.24 * w - 190. * scale, y, 380. * scale, h);

    // The tree is centered between the companion and the edge. Its branches
    // and gifts occupy 164 of the 240 drawing units, its base is at y=193.
    let keeper = Layout {
        bounds,
        content: None,
    }
    .area(CLEARING);
    let space = (bounds.right() - keeper.right()).as_f32().max(0.);
    let tree_scale = scale.min(space / 164.);
    let tree = rect(
        bounds.right().as_f32() - space * 0.5 - 120. * tree_scale,
        y + 0.88 * h - 193. * tree_scale,
        240. * tree_scale,
        220. * tree_scale,
    );
    (chalet, tree)
}

pub(super) fn paint(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    let x = bounds.left().as_f32();
    let y = bounds.top().as_f32();
    let w = bounds.size.width.as_f32();
    let h = bounds.size.height.as_f32();
    artwork(VALLEY, bounds, window, cx);

    // Keep the distant village on the waterline and within a quarter of the view.
    let unit = h / 220.;
    let far = unit.min(w / (4. * 280.));
    let shore = rect(
        x + 0.445 * w + 0.18 * h - 140. * far,
        y + 0.616 * h - 89. * far,
        280. * far,
        120. * far,
    );
    artwork(SHORE, shore, window, cx);

    // Extra width gradually reveals opposite ends of a single grove sprite.
    let edge = (0.25 * w - 0.65 * h).min(122. * unit);
    if edge > 0. {
        let width = 300. * unit;
        for left in [x + edge - width, x + w - edge] {
            artwork(GROVE, rect(left, y, width, h), window, cx);
        }
    }

    let (chalet, tree) = foreground(bounds);
    let phase = frame.seconds / motion::RUNNING_SHINE.as_secs_f32();
    if artwork(CHALET, chalet, window, cx) {
        chimney_and_lantern(chalet, phase, window);
    }
    if artwork(TREE, tree, window, cx) {
        twinkle(tree, phase, window);
    }
}

fn chimney_and_lantern(chalet: Rect, phase: f32, window: &mut Window) {
    let x = chalet.left().as_f32();
    let y = chalet.top().as_f32();
    let unit = chalet.size.height.as_f32() / 220.;
    // The wisps spread and dissipate as they rise from the chimney cap.
    for i in 0..6 {
        let t = (phase + i as f32 / 6.).fract();
        let sway = 5. * (TAU * (phase - 0.75 * t)).sin() * t;
        glow(
            window,
            x + (149. - 23. * t * t + sway) * unit,
            y + (47. - 42. * t) * unit,
            (5. + 13. * t) * unit,
            0xc2e1e9,
            0.39 * (1. - t),
        );
    }
    glow(
        window,
        x + 310. * unit,
        y + 139. * unit,
        25. * unit,
        0xffb24b,
        0.18 + 0.06 * (phase * TAU).sin(),
    );
}

pub(super) fn twinkle(tree: Rect, phase: f32, window: &mut Window) {
    let unit = tree.size.height.as_f32() / 220.;
    let bulbs = [
        (120., 30.),
        (105., 56.),
        (126., 106.),
        (146., 75.),
        (91., 154.),
        (165., 119.),
    ];
    for (i, (x, y)) in bulbs.into_iter().enumerate() {
        let light = (phase * TAU + i as f32 * 2.4).cos().max(0.).powi(4);
        if light < 0.01 {
            continue;
        }
        let x = tree.left().as_f32() + x * unit;
        let y = tree.top().as_f32() + y * unit;
        let radius = if i == 0 { 25. } else { 11. } * unit;
        glow(window, x, y, radius, 0xffcf63, 0.55 * light);
        dot(window, x, y, 2.5 * unit, 0xfff7da, light);
    }
}

#[cfg(test)]
mod tests {
    use super::super::assert_artwork;
    use super::*;
    use gpui::px;

    #[test]
    fn the_lamp_and_tree_leave_room_for_the_companion() {
        for width in [120., 180., 300., 720., 1600., 3200.] {
            for height in [32., 74., 108., 220., 300.] {
                let layout = Layout {
                    bounds: rect(24., 91., width, height),
                    content: None,
                };
                let band = layout.area(Region::Landscape);
                let keeper = layout.area(CLEARING);
                let (chalet, tree) = foreground(band);
                let lamp_right = chalet.left() + chalet.size.width * (324. / 380.);
                assert!(lamp_right < keeper.left());
                let branch = tree.size.width * (80. / 240.);
                assert!(tree.center().x - branch > keeper.right());
                assert!(tree.center().x + branch < band.right());
                assert!(tree.top() >= band.top());
                assert!(tree.size.height > px(0.));
                assert!(tree.top() + tree.size.height * (204. / 220.) < band.bottom());
            }
        }
    }

    #[gpui::test]
    fn the_embedded_art_rasterizes_at_the_expected_scale(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for (bytes, width, height) in [
            (VALLEY, 1200, 220),
            (SHORE, 280, 120),
            (GROVE, 300, 220),
            (CHALET, 380, 220),
            (TREE, 240, 220),
            (SPRIG, 300, 90),
        ] {
            assert_artwork(&renderer, bytes, width, height);
        }
    }
}
