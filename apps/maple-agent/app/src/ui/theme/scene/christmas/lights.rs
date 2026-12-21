//! Swags hung from a fine cord. Lights and ornaments use the same quadratic
//! as the wire so they stay attached through arbitrary window resizes.
use gpui::{App, PathBuilder, Window, fill, point, px, rgb};
use std::f32::consts::TAU;

use super::{Frame, Rect, artwork, dot, glow, motion, rect};

const CRANBERRY: &[u8] = include_bytes!("cranberry.svg");
const GOLD: &[u8] = include_bytes!("gold.svg");

pub(super) fn garland(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    strand(bounds, frame, false, window, cx);
}

pub(super) fn trim(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    strand(bounds, frame, true, window, cx);
}

fn strand(bounds: Rect, frame: Frame, small: bool, window: &mut Window, cx: &mut App) {
    let w = bounds.size.width.as_f32();
    let h = bounds.size.height.as_f32();
    let n = (w / if small { 190. } else { 290. }).round().clamp(1., 10.) as usize;
    let span = w / n as f32;
    let drop = if small { h * 0.58 } else { (h * 0.2).min(44.) };
    let left = bounds.left().as_f32();
    let top = bounds.top().as_f32() + 1.;
    let mut cord = PathBuilder::stroke(px(if small { 1. } else { 1.4 }));
    cord.move_to(point(px(left), px(top)));
    for i in 0..n {
        cord.curve_to(
            point(px(left + span * (i + 1) as f32), px(top)),
            point(px(left + span * (i as f32 + 0.5)), px(top + 2. * drop)),
        );
    }
    if let Ok(path) = cord.build() {
        window.paint_path(path, rgb(0xb39259).opacity(0.7));
    }

    let palette = [0xffca61, 0xff6a5c, 0xffdf8e, 0x52daba, 0xffc05d, 0xfff0c1];
    let bulbs = (span / if small { 27. } else { 33. })
        .round()
        .clamp(1., 16.) as usize;
    let phase = frame.seconds / motion::RUNNING_SHINE.as_secs_f32();
    let wire = |index: f32| {
        let t = index / bulbs as f32;
        let u = t.fract();
        (left + span * t, top + 4. * drop * u * (1. - u))
    };
    // A halo overlaps the previous bulb. Give sockets, halos and lit
    // glass a layer each, preserving their order along the whole wire.
    let r = if small { 2.55 } else { 3.3 };
    window.paint_layer(|window| {
        for i in 0..n * bulbs {
            let (x, y) = wire(i as f32 + 0.5);
            window.paint_quad(fill(rect(x - r * 0.5, y, r, r * 1.4), rgb(0xb59760)));
        }
    });
    let glass = (0..n * bulbs).map(|i| {
        let (x, y) = wire(i as f32 + 0.5);
        let color = palette[i % palette.len()];
        let light = (phase * TAU + i as f32 * 2.08).cos() * 0.25 + 0.75;
        (x, y + 2. * r, color, light)
    });
    window.paint_layer(|window| {
        for (x, cy, color, light) in glass.clone() {
            glow(window, x, cy, r * 5., color, 0.7 * light);
        }
    });
    window.paint_layer(|window| {
        for (x, cy, color, light) in glass {
            dot(window, x, cy, r, color, 0.95);
            dot(window, x, cy - r * 0.18, r * 0.54, 0xfff8dd, light);
        }
    });
    if small || h < 96. || w < 320. {
        return;
    }

    // Choose a gap between bulbs. The shorter pendants swing a little
    // faster than the long one, on the same breeze as the snow.
    let count = (n * bulbs) as f32;
    let unit = (h / 220.).min(1.).min(w / 590.);
    let breeze = frame.seconds / motion::SCENE_DRIFT.as_secs_f32() * TAU;
    for (anchor, length, width, sprite) in [
        (0.068 * count, 66., 39., CRANBERRY),
        ((0.138 * count).max(2.), 32., 26., GOLD),
        (0.94 * count, 39., 31., CRANBERRY),
    ] {
        let (x, y) = wire(anchor.round());
        let angle = 0.062 * (breeze * (5. * (66.0_f32 / length).sqrt()) + anchor).sin();
        let hook_x = x + length * unit * angle.sin();
        let hook_y = y + length * unit * angle.cos();
        let width = unit * width;
        let bounds = rect(
            hook_x - width * 0.5,
            hook_y - 0.08 * width,
            width,
            width * 1.2,
        );
        if artwork(sprite, bounds, window, cx) {
            let mut thread = PathBuilder::stroke(px(0.85));
            thread.move_to(point(px(x), px(y)));
            thread.line_to(point(px(hook_x), px(hook_y)));
            if let Ok(path) = thread.build() {
                window.paint_path(path, rgb(0xf4ca78).opacity(0.82));
            }
            dot(window, x, y, 1.9 * unit, 0xffe4a4, 1.);
        }
    }
}

/// Glass and cut metal hang down along both sides of the transcript.
/// Leave a clear channel on the inside edge next to text and scrollbars.
pub(super) fn pendants(bounds: Rect, right: bool, frame: Frame, window: &mut Window, cx: &mut App) {
    let width = bounds.size.width.as_f32();
    if width < 32. || bounds.size.height < px(130.) {
        return;
    }
    let u = ((width - 12.) / 82.)
        .min(1.)
        .min(bounds.size.height.as_f32() / 290.);
    let top = bounds.top().as_f32();
    let edge_tint = rgb(0x225775);
    let mut veil = bounds;
    veil.size.width = veil.size.width.min(px(166.));
    if right {
        veil.origin.x = bounds.right() - veil.size.width;
    }
    window.paint_quad(fill(
        veil,
        gpui::linear_gradient(
            if right { 270. } else { 90. },
            gpui::linear_color_stop(edge_tint.opacity(0.20), 0.),
            gpui::linear_color_stop(edge_tint.opacity(0.), 1.),
        ),
    ));
    let pace = frame.seconds / motion::SCENE_DRIFT.as_secs_f32() * TAU;
    let edge = if right {
        bounds.right().as_f32() - 10.
    } else {
        bounds.left().as_f32() + 5.
    };
    let direction = if right { -1. } else { 1. };
    let drops = if right {
        [(24., 100., 36., CRANBERRY), (62., 48., 26., GOLD)]
    } else {
        [(27., 69., 39., CRANBERRY), (63., 128., 25., GOLD)]
    };
    for (i, (x, length, size, sprite)) in drops.into_iter().enumerate() {
        let pivot = edge + direction * x * u;
        let angle = 0.052 * (pace * (5. + i as f32) + direction * 0.87).sin();
        let dest = pivot + angle.sin() * length * u;
        let end = top + length * u * angle.cos();
        let side = size * u;
        let mut line = PathBuilder::stroke(px(0.87));
        line.move_to(point(px(pivot), px(top)));
        line.line_to(point(px(dest), px(end)));
        if let Ok(path) = line.build() {
            window.paint_path(path, rgb(0xd5b065).opacity(0.8));
        }
        glow(window, pivot, top + 1., 11. * u, 0xffae40, 0.49);
        dot(window, pivot, top + 1., 3.3 * u, 0xd49b44, 1.);
        dot(window, pivot - 0.4, top + 1., 1.6 * u, 0xffffdd, 1.);
        for n in [0.28, 0.72] {
            let hook = pivot + (dest - pivot) * n;
            let y = top + (end - top) * n;
            dot(window, hook, y, 1.94 * u, 0xffdd8e, 0.95);
            dot(window, hook, y - 0.4, 0.91 * u, 0xffffe5, 1.);
        }
        glow(
            window,
            dest,
            end + side * 0.55,
            side * 0.82,
            if i == 0 { 0xf78452 } else { 0xffbd4c },
            0.28,
        );
        artwork(
            sprite,
            rect(dest - side * 0.5, end - 0.07 * side, side, side * 1.2),
            window,
            cx,
        );
    }
    bough(bounds, u, right, window, cx);
    answer(bounds, right, u, frame, window, cx);
}

/// Small, asymmetric clusters tie the pendant threads into the ceiling.
fn bough(bounds: Rect, u: f32, right: bool, window: &mut Window, cx: &mut App) {
    if let Some(sheet) = super::super::asset(include_bytes!("bough.svg"), window, cx) {
        let x = if right {
            bounds.right().as_f32() - 104. * u
        } else {
            bounds.left().as_f32()
        };
        let top = bounds.top().as_f32();
        let slot = rect(x, top, 104. * u, 32. * u);
        let atlas = rect(
            x,
            if right { top - 36. * u } else { top },
            104. * u,
            68. * u,
        );
        let _ = window.paint_image(slot, atlas, Default::default(), sheet, 0, false);
    }
}

/// An answering glint runs up each edge, from the skating star and the
/// robin's perch to the two ornaments. Its short trail follows the same path.
fn answer(bounds: Rect, right: bool, u: f32, frame: Frame, window: &mut Window, cx: &mut App) {
    let start = if right { 0.43 } else { 0.29 };
    let progress = (frame.celebration - start) / 0.50;
    if !(0.0..1.14).contains(&progress) || bounds.size.height < px(420.) {
        return;
    }
    let width = bounds.size.width.as_f32().min(128.);
    let edge = if right {
        bounds.right().as_f32()
    } else {
        bounds.left().as_f32()
    };
    let direction = if right { -1. } else { 1. };
    let bottom = bounds.bottom().as_f32() - if right { 123. } else { 215. };
    let top = bounds.top().as_f32() + u * if right { 120. } else { 92. };
    let path = |t: f32| {
        let drift = (t * TAU * 1.25).sin() * (t * TAU * 0.5).sin();
        let x = edge + direction * width * (0.42 + 0.26 * drift);
        let y = bottom + (top - bottom) * motion::smoothstep(t);
        (x, y)
    };
    for i in 1..=22 {
        let age = i as f32 / 22.;
        let t = progress - age * 0.14;
        if !(0.0..1.).contains(&t) {
            continue;
        }
        let (x, y) = path(t);
        let bright = (1. - age) * (t * TAU * 0.5).sin();
        dot(
            window,
            x + (i as f32 * 47.).sin() * 8. * age,
            y,
            1.9 * u * (1. - age),
            0xffce6e,
            bright,
        );
    }
    if progress < 1. {
        let (x, y) = path(progress);
        let light = (progress * TAU * 0.5).sin().sqrt();
        let side = light * u * 33.;
        if side >= 1. {
            glow(window, x, y, 24. * u, 0xffc85b, 0.78 * light);
            artwork(
                include_bytes!("north-star.svg"),
                rect(x - side * 0.5, y - side * 0.5, side, side),
                window,
                cx,
            );
        }
    }
}
