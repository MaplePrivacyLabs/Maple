//! An open stretch of ice beside the editor. On New Task the keeper
//! skates on the lake and a letter finds its way to the village postbox.
use super::{Frame, Rect, artwork, dot, glow, motion, rect, village};
use gpui::{App, ContentMask, Window};
use std::f32::consts::{PI, TAU};

const RINK: &[u8] = include_bytes!("park.svg");
const POSTBOX: &[u8] = include_bytes!("postbox.svg");
const LETTER: &[u8] = include_bytes!("envelope.svg");
const SPARKLE: &[u8] = include_bytes!("north-star.svg");

pub(super) fn post_office(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    ice(bounds, frame, window, cx);
    let (w, h) = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
    let u = (h / 186.).min(w / 270.);
    let x = bounds.left().as_f32() + 0.6 * w;
    let y = bounds.top().as_f32() + h * 0.93 - u * 144.;
    let box_rect = rect(x - 52. * u, y, 104. * u, 152. * u);
    if artwork(POSTBOX, box_rect, window, cx) && frame.moving {
        let t = (frame.seconds / motion::SCENE_DRIFT.as_secs_f32() * 1.5).fract();
        delivery(x, y + 53. * u, u, t, window, cx);
    }
    // A single bough along the foot of the box.
    village::sprig(
        rect(
            bounds.right().as_f32() - 126. * u,
            bounds.bottom().as_f32() - 38. * u,
            126. * u,
            38. * u,
        ),
        frame,
        window,
        cx,
    );
}

/// The envelope makes two swoops, slides into the slot and leaves
/// a small glint on the seal. It stays out of the task list throughout.
fn delivery(x: f32, slot: f32, u: f32, phase: f32, window: &mut Window, cx: &mut App) {
    let t = ((phase - 0.10) * 3.).clamp(0., 1.);
    if t > 0. && t < 1. {
        let path = |t: f32| {
            let v = motion::smoothstep((t / 0.78).min(1.));
            let fall = motion::smoothstep(((t - 0.78) / 0.22).clamp(0., 1.));
            let x = x + u * (-151. * (1. - v) + 18. * (v * TAU).sin());
            let y = slot + u * (-47. + 14. * (v * TAU * 1.6).sin() + 12. * v + 53. * fall);
            (x, y)
        };
        for j in 1..15 {
            let age = j as f32 / 15.;
            let (sx, sy) = path((t - age * 0.13).max(0.));
            let light = (1. - age) * (t * PI).sin();
            if sy < slot {
                dot(window, sx, sy, 1.4 * u, 0xffde86, light);
            }
        }
        let (cx0, cy) = path(t);
        let s = u * motion::smoothstep((t * 6.).min(1.));
        if s > 0.04 {
            let envelope = rect(cx0 - 21. * s, cy - 15. * s, 42. * s, 30. * s);
            let clip = rect(
                cx0 - 21. * s,
                cy - 15. * s,
                42. * s,
                (slot + u - cy + 15. * s).max(0.),
            );
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                artwork(LETTER, envelope, window, cx);
            });
        }
    }
    let shine = (((phase - 0.414) * 19.).clamp(0., 1.) * PI).sin();
    if shine > 0.01 {
        let d = 32. * shine * u;
        glow(window, x, slot, 18. * u, 0xffbd45, 0.9 * shine);
        artwork(SPARKLE, rect(x - d * 0.5, slot - d * 0.5, d, d), window, cx);
    }
}

pub(super) fn ice(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    let h = bounds.size.height.as_f32();
    let w = bounds.size.width.as_f32();
    let unit = (h / 220.).min(w / 382.);
    let phase = frame.seconds / motion::RUNNING_SHINE.as_secs_f32();
    let tree = rect(
        bounds.left().as_f32() + 0.18 * w - 120. * unit,
        bounds.top().as_f32() + 0.90 * h - 193. * unit,
        240. * unit,
        220. * unit,
    );
    if artwork(RINK, bounds, window, cx) {
        let warmth = 0.17 + 0.09 * (phase * TAU).sin();
        glow(
            window,
            bounds.left().as_f32() + w * 361. / 456.,
            bounds.top().as_f32() + h * 79. / 228.,
            27. * unit,
            0xffb94b,
            warmth,
        );
    }
    if artwork(include_bytes!("../village/tree.svg"), tree, window, cx) {
        village::twinkle(tree, phase, window);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[gpui::test]
    fn the_post_office_and_park_have_transparent_edges(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for (svg, w, h) in [(RINK, 456, 228), (POSTBOX, 104, 152), (LETTER, 42, 30)] {
            super::super::super::assert_artwork(&renderer, svg, w, h);
        }
    }
}
