//! Three crops of one sheet of greenery. The artwork stays lit even while
//! motion is paused. When the host animates, a glint passes between ornaments.
use std::f32::consts::PI;

use gpui::{App, Window};

use super::super::{Frame, Rect, artwork, asset, glow, rect};
use crate::ui::motion;

const SHEET: &[u8] = include_bytes!("greenery.svg");

#[derive(Clone, Copy)]
enum Spray {
    Crown,
    Left,
    Right,
}

impl Spray {
    fn placement(self, bounds: Rect) -> (Rect, Rect, f32) {
        let (sx, sy, w, h) = match self {
            Self::Crown => (0., 0., 300., 65.),
            Self::Left => (0., 68., 148., 108.),
            Self::Right => (152., 68., 148., 108.),
        };
        let available = match self {
            Self::Crown => bounds.size.width.as_f32(),
            _ => bounds.size.width.as_f32().min(160.),
        };
        let scale = (available / w).min(bounds.size.height.as_f32() / h);
        let x = match self {
            Self::Left => bounds.left().as_f32(),
            _ => bounds.right().as_f32() - w * scale,
        };
        let y = match self {
            Self::Crown => bounds.top().as_f32(),
            _ => bounds.bottom().as_f32() - h * scale,
        };
        let crop = rect(x, y, w * scale, h * scale);
        let sheet = rect(x - sx * scale, y - sy * scale, 300. * scale, 176. * scale);
        (crop, sheet, scale)
    }

    fn paint(self, bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
        let (crop, sheet, scale) = self.placement(bounds);
        if crop.intersect(&window.content_mask().bounds).is_empty() {
            return;
        }
        let Some(image) = asset(SHEET, window, cx) else {
            return;
        };
        let _ = window.paint_image(crop, sheet, Default::default(), image, 0, false);
        if !frame.moving {
            return;
        }

        // Local coordinates on glass, metal or a bulb. Offset the three
        // glints by a third of a cycle so only one shines at a time.
        let (offset, points) = match self {
            Self::Crown => (0., [(258., 33.), (181., 40.), (234., 38.), (282., 46.)]),
            Self::Left => (2., [(33., 55.), (84., 75.), (58., 22.), (111., 92.)]),
            Self::Right => (1., [(58., 16.), (91., 70.), (102., 20.), (41., 89.)]),
        };
        let phase = frame.seconds / motion::RUNNING_SHINE.as_secs_f32() + offset / 3.;
        let light = (PI * (3. * phase.fract()).min(1.)).sin().powi(2);
        let side = 17. * scale * light;
        if side >= 1. {
            let (x, y) = points[phase as usize % points.len()];
            let x = crop.left().as_f32() + x * scale;
            let y = crop.top().as_f32() + y * scale;
            glow(window, x, y, 11. * scale, 0xffd373, 0.55 * light);
            artwork(
                include_bytes!("north-star.svg"),
                rect(x - side * 0.5, y - side * 0.5, side, side),
                window,
                cx,
            );
        }
    }
}

pub(super) fn crown(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    Spray::Crown.paint(bounds, frame, window, cx);
}

pub(super) fn corner(bounds: Rect, right: bool, frame: Frame, window: &mut Window, cx: &mut App) {
    if bounds.size.width < gpui::px(36.) {
        return;
    }
    if right {
        Spray::Right.paint(bounds, frame, window, cx);
    } else {
        // Tuck this sprig into the space beside Settings, below the ice.
        let mut foot = bounds;
        let height = bounds.size.height.min(gpui::px(52.));
        foot.origin.y = bounds.bottom() - height;
        foot.size.height = height;
        Spray::Left.paint(foot, frame, window, cx);
    }
}

/// The bird's toes curl around the top of the candy cane.
pub(super) fn perch(bounds: Rect) -> (Rect, f32, f32) {
    let (spray, _, scale) = Spray::Right.placement(bounds);
    (
        spray,
        spray.left().as_f32() + 70.6 * scale,
        spray.top().as_f32() + 9.6 * scale,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn the_crown_leaves_the_titlebar_and_wordmark_clear(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        let svg = renderer.parse_svg(SHEET).unwrap();
        let image = renderer.render_parsed(&svg, 1.).unwrap();
        let size = image.size(0);
        assert_eq!((size.width.0, size.height.0), (600, 352));
        let (pixels, _) = image.as_bytes(0).unwrap().as_chunks::<4>();
        let alpha = |x: usize, y: usize| pixels[y * 600 + x][3];
        assert!((16..130).all(|y| (24..290).all(|x| alpha(x, y) == 0)));
        assert!((130..136).all(|y| (0..600).all(|x| alpha(x, y) == 0)));
        for (x, y) in [(249, 16), (47, 137), (250, 148)] {
            assert!(alpha(2 * x, 2 * y) > 0, "missing ornament at ({x}, {y})");
        }
    }
}
