//! Rain at three depths. Distant streaks share a path. The slower drops on
//! the window leave short glinting trails. On the road a few drops ripple
//! through the reflections of signs and shop windows.
use gpui::{App, FillOptions, FillRule, PathBuilder, PathStyle, Window, point, px, rgb};

use super::{Frame, Rect, dot, motion, seed};

const TILE: f32 = 192.;
const LIMIT: usize = 320;

#[derive(Clone, Copy)]
pub(super) enum Plane {
    Distant = 188,
    Road = 391,
    Left = 691,
    Right = 841,
    Panel = 1071,
}

/// Position drops in fixed-height lanes. A growing reply changes which
/// lanes are visible, never the speed or phase of an existing drop.
fn lanes(bounds: Rect, frame: Frame, plane: Plane, mut draw: impl FnMut(f32, f32, f32, f32)) {
    let near = !matches!(plane, Plane::Distant);
    let (w, h) = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
    let (x, y) = (bounds.left().as_f32(), bounds.top().as_f32());
    let clock = frame.seconds / motion::SCENE_DRIFT.as_secs_f32();
    // Budget whole columns, so a large screen still gets rain on both
    // edges. The longest lane can never use more than this many drops.
    let rows = ((h / TILE).ceil() as usize).max(1);
    let lanes = ((w / if near { 12. } else { 6. }) as usize)
        .clamp(4, 194)
        .min((LIMIT / rows).max(1));
    let stream = plane as u32;
    for i in 0..lanes {
        let k = seed(i, stream);
        let angle = 0.16 + 0.075 * k;
        // At normal playback each streak overlaps its previous position.
        // Vary the spacing independently of the falling speed.
        let length = if near { 11. + 9. * k } else { 5. + 5. * k };
        let speed = if near { 19. + 14. * k } else { 8. + 8. * k };
        let tile = TILE * (1. + 0.42 * seed(i, stream + 9));
        let origin = (i as f32 + seed(i, stream + 4)) * w / lanes as f32;
        let first = (tile * seed(i, stream + 8) + clock * speed * TILE).rem_euclid(tile);
        for row in 0..rows.min(LIMIT) {
            let dy = first + row as f32 * tile;
            if dy >= h {
                break;
            }
            let dx = (origin - dy * angle).rem_euclid(w);
            draw(x + dx, y + dy, angle * length, length);
        }
    }
}

fn streaks(bounds: Rect, frame: Frame, window: &mut Window, plane: Plane) {
    let near = !matches!(plane, Plane::Distant);
    // Each streak is a straight line with flat ends. Build the four corners
    // directly to skip the general-purpose stroker for hundreds of tiny paths.
    // Nonzero winding keeps crossing drops lit just like the original strokes.
    let half_width = if near { 0.88 } else { 0.67 } * 0.5;
    let mut path = PathBuilder::default().with_style(PathStyle::Fill(FillOptions {
        fill_rule: FillRule::NonZero,
    }));
    lanes(bounds, frame, plane, |x, y, drift, length| {
        let start = point(px(x), px(y));
        let end = point(px(x + drift), px(y - length));
        let normal =
            point(px(length), px(drift)) * (half_width / (length * length + drift * drift).sqrt());
        path.move_to(start - normal);
        path.line_to(start + normal);
        path.line_to(end + normal);
        path.line_to(end - normal);
        path.close();
    });
    if let Ok(path) = path.build() {
        window.paint_path(path, rgb(0x98dfff).opacity(if near { 0.27 } else { 0.22 }));
    }
}

pub(super) fn distant(bounds: Rect, frame: Frame, window: &mut Window, _: &mut App) {
    streaks(bounds, frame, window, Plane::Distant);
}

pub(super) fn left(bounds: Rect, frame: Frame, window: &mut Window, _: &mut App) {
    glass(bounds, frame, window, Plane::Left);
}

pub(super) fn right(bounds: Rect, frame: Frame, window: &mut Window, _: &mut App) {
    glass(bounds, frame, window, Plane::Right);
}

pub(super) fn glass(bounds: Rect, frame: Frame, window: &mut Window, plane: Plane) {
    streaks(bounds, frame, window, plane);
    let stream = plane as u32;
    let (w, h) = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
    let t = frame.seconds / motion::SCENE_DRIFT.as_secs_f32();
    let count = ((w * h / 4600.) as usize).clamp(3, 36);
    for i in 0..count {
        let x = bounds.left().as_f32() + w * seed(i, stream + 75);
        let speed = 0.8 + seed(i, stream + 99) * 1.7;
        let phase = (seed(i, stream + 32) + t * speed).fract();
        let travel = motion::smoothstep(((phase - 0.44) * 2.6).clamp(0., 1.));
        let y = bounds.top().as_f32() + seed(i, stream + 157) * h + travel * 32.;
        let size = (1.1 + seed(i, stream + 53) * 1.2) * (phase.min(1. - phase) * 5.).min(1.);
        if size > 0.4 {
            dot(window, x, y, size, 0x5493bc, 0.42);
            dot(
                window,
                x + size * 0.36,
                y - size * 0.43,
                size * 0.39,
                0xbaffff,
                0.87,
            );
        }
    }
}

pub(super) fn street(bounds: Rect, frame: Frame, window: &mut Window, _: &mut App) {
    streaks(bounds, frame, window, Plane::Road);
    let (w, h) = (bounds.size.width.as_f32(), bounds.size.height.as_f32());
    if h < 70. {
        return;
    }
    let t = frame.seconds / motion::RUNNING_BREATH.as_secs_f32();
    for i in 0..((w / 40.) as usize).clamp(3, 26) {
        let x = bounds.left().as_f32() + w * seed(i, 142);
        let depth = seed(i, 122);
        let y = bounds.bottom().as_f32() - (depth * 0.17 + 0.006) * h;
        let age = (seed(i, 334) + t * (1.4 + seed(i, 335))).fract();
        if age > 0.67 {
            continue;
        }
        let radius = (2. + 21. * motion::smoothstep(age * 1.5)) * (1. - depth * 0.5);
        let alpha = (0.67 - age) * 0.86;
        let color = if seed(i, 101) < 0.5 {
            0x75edff
        } else {
            0xffacca
        };
        let mut path = PathBuilder::stroke(px(0.9));
        let left = point(px(x - radius), px(y));
        let right = point(px(x + radius), px(y));
        path.move_to(left);
        path.curve_to(right, point(px(x), px(y - radius * 0.33)));
        path.curve_to(left, point(px(x), px(y + radius * 0.33)));
        if let Ok(path) = path.build() {
            window.paint_path(path, rgb(color).opacity(alpha));
        }
        if age < 0.18 {
            dot(window, x, y - 2.5, 1.1, 0xe2f7ff, alpha);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::rect;
    use super::*;

    #[test]
    fn panes_have_independent_rain_that_remains_stable_when_chat_grows() {
        let sample = |plane, width, height| {
            let mut drops = vec![];
            lanes(
                rect(0., 0., width, height),
                Frame::default(),
                plane,
                |x, y, dx, length| {
                    drops.push((x, y, dx, length));
                },
            );
            drops
        };
        let left = sample(Plane::Left, 96., 230.);
        assert!(!left.is_empty());
        assert_ne!(left, sample(Plane::Right, 96., 230.));
        let tall = sample(Plane::Left, 96., 1120.);
        assert!(left.iter().all(|drop| tall.contains(drop)));
        let large = sample(Plane::Distant, 4096., 2048.);
        assert!(large.len() <= LIMIT);
        assert!(large.iter().any(|drop| drop.0 < 300.));
        assert!(large.iter().any(|drop| drop.0 > 3800.));
    }
}
