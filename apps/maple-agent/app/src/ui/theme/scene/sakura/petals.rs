//! A quiet flurry. Fixed distances between particles keep them on their
//! trajectories when the composer grows or the first transcript row moves.
use std::f32::consts::TAU;

use gpui::{App, Window};

use super::{Frame, Rect, Sheet, motion, rect, seed};

const PETALS: &[u8] = include_bytes!("petals.svg");

pub(super) fn air(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    drift::<0>(bounds, frame, 54., window, cx);
}

pub(super) fn water(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    drift::<84>(bounds, frame, 80., window, cx);
}

pub(super) fn side<const RIGHT: bool>(
    bounds: Rect,
    frame: Frame,
    window: &mut Window,
    cx: &mut App,
) {
    if RIGHT {
        drift::<201>(bounds, frame, 36., window, cx);
    } else {
        drift::<321>(bounds, frame, 36., window, cx);
    }
}

pub(super) fn drift<const OFFSET: usize>(
    bounds: Rect,
    frame: Frame,
    spacing: f32,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(sheet) = Sheet::load(PETALS, window, cx) else {
        return;
    };
    let width = bounds.size.width.as_f32();
    let height = bounds.size.height.as_f32();
    let cycle = frame.seconds / motion::SCENE_DRIFT.as_secs_f32();
    let gust = (cycle * TAU).sin();
    let lanes = (width / spacing).ceil().clamp(2., 34.) as usize;
    let bands = (height / 210.).ceil().clamp(1., 6.) as usize;
    for lane in OFFSET..OFFSET + lanes {
        let depth = seed(lane, 32);
        let progress = cycle * (1.35 + 3.2 * depth) + seed(lane, 6);
        for band in 0..=bands {
            let index = lane ^ ((band as i32 - progress.floor() as i32) as usize).wrapping_mul(137);
            let dy = 210. * (band as f32 + progress.fract() + seed(index, 11) - 1.);
            if !(0.0..height).contains(&dy) {
                continue;
            }
            let turn = TAU * (cycle * (4. + depth * 3.) + seed(index, 9));
            let size = (5. + 11. * depth * depth) * (dy.min(height - dy) / 15.).min(1.);
            if size < 1. {
                continue;
            }
            let dx = (seed(index, 25) * width
                + cycle * 122.
                + (9. + depth * 22.) * turn.sin()
                + 21. * gust)
                .rem_euclid(width);
            let x = bounds.left().as_f32() + dx;
            let y = bounds.top().as_f32() + dy;
            let tilt = size * (0.22 + 0.78 * (turn * 1.5).cos().abs());
            let tile = (index % 4) as f32 * 28.;
            sheet.draw(
                [tile, 0., 28., 28.],
                rect(x - size * 0.5, y - tilt * 0.5, size, tilt),
                window,
            );
        }
    }
}
