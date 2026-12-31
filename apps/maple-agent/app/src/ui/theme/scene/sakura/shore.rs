//! The long view across the lake. Keep the structures in proportion as the
//! viewport changes, stretching only the distant hills and the boardwalk.
use gpui::{App, Window};
use std::f32::consts::TAU;

use super::{Frame, Rect, Sheet, artwork, glow, motion, rect};

const LAKE: &[u8] = include_bytes!("lake.svg");
const PAGODA: &[u8] = include_bytes!("pagoda.svg");
const GATE: &[u8] = include_bytes!("gate.svg");
const BRIDGE: &[u8] = include_bytes!("bridge.svg");
const GARDEN: &[u8] = include_bytes!("garden.svg");

pub(super) fn lake(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    let x = bounds.left().as_f32();
    let y = bounds.top().as_f32();
    let w = bounds.size.width.as_f32();
    let h = bounds.size.height.as_f32();
    let scale = h / 230.;
    artwork(LAKE, bounds, window, cx);
    let pagoda = (0.75 * scale).min(w / 940.);
    artwork(
        PAGODA,
        rect(
            x + w * 0.41 - 103. * pagoda,
            y + h * 0.535 - 134. * pagoda,
            206. * pagoda,
            134. * pagoda,
        ),
        window,
        cx,
    );
    artwork(
        BRIDGE,
        rect(x + w * 0.26, y + 102. * scale, w * 0.74, 128. * scale),
        window,
        cx,
    );
    let gate = scale.min(w / 760.);
    artwork(
        GATE,
        rect(
            x + 0.185 * w - 126. * gate,
            y + h * 0.79 - 169. * gate,
            252. * gate,
            211. * gate,
        ),
        window,
        cx,
    );
    if w >= 380. && h >= 76. {
        koi(
            rect(x + 0.116 * w, y + 0.847 * h, 0.18 * w, 0.121 * h),
            frame,
            window,
            cx,
        );
    }
    if let Some(garden) = Sheet::load(GARDEN, window, cx) {
        let u = (h / 248.).min(w / 930.);
        let right = x + w;
        let bottom = y + h;
        garden.draw(
            [0., 0., 324., 248.],
            rect(right - 324. * u, bottom - 248. * u, 324. * u, 248. * u),
            window,
        );
        garden.draw(
            [0., 252., 324., 136.],
            rect(x, bottom - 120. * u, 280. * u, 120. * u),
            window,
        );
        let breath = frame.seconds / motion::RUNNING_SHINE.as_secs_f32();
        glow(
            window,
            right - 113. * u,
            bottom - 93. * u,
            28. * u,
            0xffbb44,
            0.45 + 0.19 * (TAU * breath).sin(),
        );
    }
}

/// Two koi pass in opposite directions. They surface near the middle
/// of the pool and dip beneath the reflected gate at each end.
pub(super) fn koi(pool: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let Some(sheet) = Sheet::load(include_bytes!("water.svg"), window, cx) else {
        return;
    };
    let t = f.seconds / motion::SCENE_DRIFT.as_secs_f32();
    let width = pool.size.width.as_f32();
    let height = pool.size.height.as_f32();
    let unit = (width / 212.).min(height / 26.).min(1.);
    for (row, turn, size) in [(0., 1.84 * t + 0.63, 0.68), (36., 1.57 * t + 0.69, 0.51)] {
        let p = turn.fract();
        let s = size * unit * motion::smoothstep((p.min(1. - p) * 4.).min(1.));
        if s < 0.07 {
            continue;
        }
        let wave = (TAU * p * 3.).sin();
        let right = row == 0.;
        let x = pool.left().as_f32() + width * if right { p } else { 1. - p };
        let y = pool.top().as_f32()
            + height
                * if right {
                    0.71 + 0.13 * wave
                } else {
                    0.25 + 0.11 * wave
                };
        let pulse = (TAU * turn * 17.).sin();
        let tail = if right { x - 56. * s } else { x + 24. * s };
        sheet.draw(
            [68., row, 32., 32.],
            rect(
                tail,
                y - (10. + pulse * 3.) * s,
                32. * s,
                (20. + pulse * 6.) * s,
            ),
            window,
        );
        sheet.draw(
            [0., row, 64., 32.],
            rect(x - 32. * s, y - 10. * s, 64. * s, 20. * s),
            window,
        );
        let ring = (turn * 3. * TAU).sin() * 13. + 110.;
        sheet.draw(
            [0., 72., 128., 32.],
            rect(x - s * ring * 0.5, y - 10. * s, s * ring, 24. * s),
            window,
        );
    }
    for (x, y, delay) in [(0.14, 0.83, 0.7), (0.47, 0.05, 0.44), (0.88, 0.59, 0.22)] {
        let pulse = ((t * 5. + delay).fract() * 3.).min(1.);
        let d = unit * 16. * (std::f32::consts::PI * pulse).sin();
        if d > 1. {
            sheet.draw(
                [100., 0., 28., 32.],
                rect(
                    pool.left().as_f32() + width * x - 0.5 * d,
                    pool.top().as_f32() + height * y - 0.5 * d,
                    d,
                    d,
                ),
                window,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::assert_artwork;
    use super::*;

    #[gpui::test]
    fn lake_layers_render_at_design_scale(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for (bytes, width, height) in [
            (LAKE, 1080, 230),
            (PAGODA, 206, 134),
            (GATE, 252, 211),
            (BRIDGE, 798, 128),
            (GARDEN, 324, 388),
            (include_bytes!("water.svg"), 128, 104),
        ] {
            assert_artwork(&renderer, bytes, width, height);
        }
    }
}
