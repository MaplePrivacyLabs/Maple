//! A veil of northern lights, a winter moon and a shooting star.
use std::f32::consts::TAU;

use gpui::{App, PathBuilder, Window, linear_color_stop, linear_gradient, point, px, rgb};

use super::{Frame, Rect, artwork, dot, glow, motion, rect, seed};

const STAR: &[u8] = include_bytes!("north-star.svg");

/// Chat can grow by several lines in a single update. Keep the sky at
/// a fixed scale behind it and feather the newly exposed horizon.
pub(super) fn conversation(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    let mut sky = bounds;
    sky.size.height = (bounds.size.width * 0.17).clamp(px(157.), px(203.));
    // Sit the moon high enough for a short, finished turn. Sleigh and moon
    // share their horizon so the reindeer pass in front of the disk.
    let height = bounds.size.height;
    let level = (height >= sky.size.height * 0.44).then_some(0.26);
    atmosphere(sky, level, frame, window, cx);
    if let Some(level) = level
        && sky.size.width >= px(660.)
    {
        super::sleigh::cross(sky, level, frame, window, cx);
    }
    if height < sky.size.height + px(21.) {
        let mut fade = bounds;
        fade.size.height = height.min(px(21.));
        fade.origin.y = bounds.bottom() - fade.size.height;
        let dark = rgb(crate::ui::theme::bg_app());
        window.paint_quad(gpui::fill(
            fade,
            linear_gradient(
                180.,
                linear_color_stop(dark.opacity(0.), 0.),
                linear_color_stop(dark, 1.),
            ),
        ));
    }
}

pub(super) fn paint(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    atmosphere(bounds, Some(0.59), frame, window, cx);
}

fn atmosphere(bounds: Rect, level: Option<f32>, frame: Frame, window: &mut Window, cx: &mut App) {
    let w = bounds.size.width.as_f32();
    let h = bounds.size.height.as_f32();
    let x = bounds.left().as_f32();
    let y = bounds.top().as_f32();
    let t = frame.seconds / motion::SCENE_DRIFT.as_secs_f32();
    // The upper and lower edges dissolve to the host palette. The extra
    // width lets the aurora move without an exposed edge.
    let drift = (t * TAU).sin() * w * 0.03;
    artwork(
        include_bytes!("aurora.svg"),
        rect(x - 0.04 * w + drift, y, 1.08 * w, h),
        window,
        cx,
    );
    let moon = level.map_or(0., |_| ((h - 34.) * 0.92).min(208.).min(0.28 * w));
    let moon_x = x + w * 0.795;
    let moon_y = y + h * level.unwrap_or_default();
    if moon >= 52. {
        artwork(
            include_bytes!("moon.svg"),
            rect(moon_x - 0.5 * moon, moon_y - 0.5 * moon, moon, moon),
            window,
            cx,
        );
    }
    let count = ((w * h / 3920.) as usize).clamp(8, 108);
    for i in 0..count {
        let sx = x + seed(i, 44) * w;
        let sy = y + seed(i, 57) * h;
        if (sx - moon_x).hypot(sy - moon_y) < moon * 0.21 {
            continue;
        }
        let light = (t * 31. + seed(i, 4) * 47.).cos() * 0.2 + 0.6;
        if i % 9 == 2 {
            let s = 6. + 10. * light;
            artwork(STAR, rect(sx - 0.5 * s, sy - 0.5 * s, s, s), window, cx);
        } else {
            dot(window, sx, sy, 0.82, 0xffedc3, light);
        }
    }
    // One brief arcing glint per weather cycle. The tail grows and fades
    // with the head, well clear of both the lights and the heading.
    let progress = ((t + 0.81).fract() * 14.).min(1.);
    if progress < 1. && frame.moving && h >= 120. {
        let bright = (progress * std::f32::consts::PI).sin();
        let sx = x + w * (0.56 - 0.26 * progress);
        let sy = y + h * (0.4 + 0.24 * progress);
        let length = bright * w.min(1280.) * 0.08;
        if length < 1. {
            return;
        }
        let rise = bright * h * 0.074;
        let mut tail = PathBuilder::fill();
        tail.move_to(point(px(sx), px(sy - 1.)));
        tail.curve_to(
            point(px(sx + length), px(sy - rise)),
            point(px(sx + 0.47 * length), px(sy - 0.62 * rise - 1.)),
        );
        tail.curve_to(
            point(px(sx), px(sy + 1.)),
            point(px(sx + 0.47 * length), px(sy - 0.62 * rise + 0.5)),
        );
        tail.close();
        if let Ok(path) = tail.build() {
            window.paint_path(
                path,
                linear_gradient(
                    90.,
                    linear_color_stop(rgb(0xffedbe).opacity(0.9 * bright), 0.),
                    linear_color_stop(rgb(0xcaece5).opacity(0.), 1.),
                ),
            );
        }
        glow(window, sx, sy, 14., 0xffda77, bright);
        let s = 20. * bright;
        artwork(STAR, rect(sx - s * 0.5, sy - s * 0.5, s, s), window, cx);
    }
}
