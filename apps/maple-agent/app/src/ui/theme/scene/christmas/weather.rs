//! A fine background snowfall, a slower crosswind and occasional close,
//! six-pointed crystals. All positions are deterministic in scene time.
use super::{Frame, Rect, artwork, dot, motion, rect, seed};
use gpui::{App, Window, fill, linear_color_stop, linear_gradient, rgb};
use std::f32::consts::TAU;

pub(super) fn panel(b: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    window.paint_quad(fill(
        b,
        linear_gradient(
            180.,
            linear_color_stop(rgb(0x144542).opacity(0.36), 0.),
            linear_color_stop(rgb(0x0e2537).opacity(0.72), 1.),
        ),
    ));
    let top = b.top().as_f32();
    let w = b.size.width.as_f32();
    let x = b.left().as_f32();
    let h = b.size.height.as_f32();
    let wave = frame.seconds / motion::SCENE_DRIFT.as_secs_f32() * TAU;
    artwork(
        include_bytes!("aurora.svg"),
        rect(
            x - 0.32 * w + 0.12 * w * wave.sin(),
            top + h * 0.36,
            w * 1.9,
            h * 0.49,
        ),
        window,
        cx,
    );
    // The host tones down the background beneath measured list rows.
    flurry(b, frame, Field::Panel, window, cx);
}

pub(super) fn sky(b: Rect, f: Frame, w: &mut Window, cx: &mut App) {
    flurry(b, f, Field::Sky, w, cx);
}
pub(super) fn shore(b: Rect, f: Frame, w: &mut Window, cx: &mut App) {
    flurry(b, f, Field::Shore, w, cx);
}
pub(super) fn left(b: Rect, f: Frame, w: &mut Window, cx: &mut App) {
    flurry(b, f, Field::Left, w, cx);
}
pub(super) fn right(b: Rect, f: Frame, w: &mut Window, cx: &mut App) {
    flurry(b, f, Field::Right, w, cx);
}
pub(super) fn park(b: Rect, f: Frame, w: &mut Window, cx: &mut App) {
    flurry(b, f, Field::Park, w, cx);
}

#[derive(Clone, Copy)]
enum Field {
    Sky,
    Shore,
    Left,
    Right,
    Park,
    Panel,
}
impl Field {
    fn budget(self, area: f32) -> usize {
        let (spacing, max) = match self {
            Self::Sky => (910., 460),
            Self::Shore => (1080., 330),
            Self::Panel => (875., 215),
            Self::Left | Self::Right => (660., 240),
            Self::Park => (1410., 105),
        };
        ((area / spacing) as usize).clamp(8, max)
    }
}

/// Give each lane its own speed. Flakes cross successive 192pt tiles,
/// advancing their tile index instead of taking elapsed time modulo the
/// current height. A growing reply simply uncovers or hides the weather.
const TILE: f32 = 192.;

fn snowflakes(field: Field, w: f32, h: f32, t: f32, mut draw: impl FnMut(usize, f32, f32, f32)) {
    if w <= 0. || h <= 0. {
        return;
    }
    let wind = 17. * (t * TAU).sin() + 4. * (t * TAU * 2.).cos();
    let mut remaining = field.budget(f32::MAX);
    let lanes = field
        .budget(w * TILE)
        .min(((remaining as f32 * TILE / h).ceil() as usize).max(1));
    let origin = if matches!(field, Field::Shore) {
        -h
    } else {
        0.
    };
    let first = (origin / TILE).floor() as i32 - 1;
    let last = ((origin + h) / TILE).ceil() as i32;
    for lane in 0..lanes {
        let key = lane + field as usize * 521;
        let depth = seed(key, 17);
        let steps = t * (260. + depth * depth * 770.) / TILE;
        for band in first..last {
            let index =
                key ^ ((band - steps.floor() as i32) as u32).wrapping_mul(0x9e37_79b9) as usize;
            let dy = (band as f32 + seed(index, 54) + steps.fract()) * TILE - origin;
            if !(0.0..h).contains(&dy) {
                continue;
            }
            let dx = (seed(index, 92) * w
                + (t * 11. + seed(index, 33) * 53.).sin() * (2. + 11. * depth)
                + wind * depth)
                .rem_euclid(w);
            draw(index, depth, dx, dy);
            remaining -= 1;
            if remaining == 0 {
                return;
            }
        }
    }
}

/// Consecutive dots share a tint and draw order. Give GPUI one bounds
/// lookup per batch, keeping the scratch space on the stack. A crystal
/// or halo ends the batch so it still blends over all earlier dots.
#[derive(Default)]
struct SnowDots {
    pending: [[f32; 4]; 32],
    len: usize,
}

impl SnowDots {
    fn push(&mut self, window: &mut Window, x: f32, y: f32, radius: f32, opacity: f32) {
        self.pending[self.len] = [x, y, radius, opacity];
        self.len += 1;
        if self.len == self.pending.len() {
            self.flush(window);
        }
    }

    fn flush(&mut self, window: &mut Window) {
        if self.len == 0 {
            return;
        }
        window.paint_layer(|window| {
            for &[x, y, radius, opacity] in &self.pending[..self.len] {
                dot(window, x, y, radius, 0xe5f7ff, opacity);
            }
        });
        self.len = 0;
    }
}

fn flurry(b: Rect, frame: Frame, field: Field, window: &mut Window, cx: &mut App) {
    let (w, h) = (b.size.width.as_f32(), b.size.height.as_f32());
    let t = frame.seconds / motion::SCENE_DRIFT.as_secs_f32();
    let mut dots = SnowDots::default();
    snowflakes(field, w, h, t, |i, depth, dx, dy| {
        let x = b.left().as_f32() + dx;
        let y = b.top().as_f32() + dy;
        let fade = (dy.min(h - dy) / 15.).min(1.);
        let amplitude = match field {
            Field::Panel => {
                (0.46 + 0.37 * motion::smoothstep((dy / h).clamp(0., 1.))) * (0.8 + 0.2 * dx / w)
            }
            Field::Left | Field::Right => (dx.min(w - dx) / 9.).min(1.),
            Field::Park => 0.74,
            Field::Sky => 0.95,
            Field::Shore => 0.87,
        };
        let intensity = amplitude * fade;
        let bright = (0.34 + 0.59 * depth) * intensity;
        if i % 24 == 7 && h > 72. && w > 44. && !matches!(field, Field::Panel) {
            let side = (7. + depth * 9.) * motion::smoothstep(intensity);
            if side >= 1. {
                dots.flush(window);
                artwork(
                    include_bytes!("crystal.svg"),
                    rect(x - side * 0.5, y - side * 0.5, side, side),
                    window,
                    cx,
                );
            }
        } else {
            let r = 0.55 + depth * depth * 1.58;
            if depth > 0.86 && !matches!(field, Field::Panel) {
                dots.flush(window);
                super::glow(window, x, y, 3.3 * r, 0xbbe5ff, bright * 0.44);
            }
            dots.push(window, x, y, r, bright);
        }
    });
    dots.flush(window);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_growing_reply_clips_flakes_without_moving_them() {
        let mut clouds = [Vec::new(), Vec::new()];
        for (cloud, h) in clouds.iter_mut().zip([282., 177.]) {
            snowflakes(Field::Sky, 900., h, 250.5, |id, _, x, y| {
                if y < 177. {
                    cloud.push((id, x, y));
                }
            });
        }
        assert!(clouds[1].len() > 95);
        assert!(clouds[1].iter().all(|flake| clouds[0].contains(flake)));
    }

    #[test]
    fn snow_is_dense_but_even_a_large_monitor_has_a_fixed_budget() {
        assert!(Field::Sky.budget(1060. * 240.) > 230);
        assert!(Field::Shore.budget(1060. * 220.) > 180);
        let max = [
            Field::Sky,
            Field::Shore,
            Field::Panel,
            Field::Left,
            Field::Right,
            Field::Park,
        ]
        .into_iter()
        .map(|f| f.budget(16384. * 8192.))
        .sum::<usize>();
        assert!(max <= 1600);
    }
}
