//! A rare moon crossing on roomy skies. Reins join the
//! moving collars. Both pairs of hooves follow the same gallop half a beat apart.

use std::f32::consts::{PI, TAU};

use gpui::{App, LineCap, LineJoin, PathBuilder, PathStyle, StrokeOptions, Window, point, px, rgb};

use super::super::asset;
use super::{Frame, Rect, dot, glow, motion, rect, seed};

const DEER: &[u8] = include_bytes!("reindeer.svg");
const SLEIGH: &[u8] = include_bytes!("sleigh.svg");

fn crossing(seconds: f32) -> Option<f32> {
    // One trip every three weather cycles, after the first shooting star.
    let cycle = seconds / motion::SCENE_DRIFT.as_secs_f32();
    let t = (cycle.rem_euclid(3.) - 0.32) / 0.6;
    (0.0..1.0).contains(&t).then_some(t)
}

pub(super) fn paint(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    cross(bounds, 0.59, frame, window, cx);
}

pub(super) fn cross(bounds: Rect, level: f32, frame: Frame, window: &mut Window, cx: &mut App) {
    let Some(t) = crossing(frame.seconds) else {
        return;
    };
    let (Some(deer), Some(sleigh)) = (asset(DEER, window, cx), asset(SLEIGH, window, cx)) else {
        return;
    };
    let w = bounds.size.width.as_f32();
    let h = bounds.size.height.as_f32();
    let unit = (w / 2130.).min(h / 515.).min(0.48);
    let x = bounds.right().as_f32() - (w + 464. * unit) * t;
    let y = bounds.top().as_f32() + h * (level + 0.06 + 0.063 * (PI * (t * 2. - 1.)).sin())
        - 48. * unit;
    let at = |x0: f32, y0: f32| point(px(x + unit * x0), px(y + unit * y0));
    let phase = t * TAU * 13.;
    let positions = [
        (0., 6. * phase.sin(), phase),
        (126., 6. * (phase - 1.8).sin() + 7., phase - 1.8),
    ];
    let seat = 2.8 * (phase * 0.5).cos();
    let mut reins = PathBuilder::stroke(px(unit * 2.1));
    reins.move_to(at(39., positions[0].1 + 47.));
    reins.curve_to(at(165., positions[1].1 + 47.), at(101., 77.));
    reins.curve_to(at(273., seat + 45.), at(215., 78.));
    if let Ok(path) = reins.build() {
        window.paint_path(path, rgb(0xffcd81).opacity(0.9));
    }
    for (left, top, beat) in positions {
        let mut legs = PathBuilder::default().with_style(PathStyle::Stroke(StrokeOptions {
            line_width: 5.8 * unit,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        }));
        for (shoulder, direction) in [(39., -1.), (77., 1.)] {
            for offset in [0., PI] {
                let stride = (beat + offset + direction).cos();
                let knee = shoulder + direction * (10. + stride * 10.);
                let hoof = knee + direction * (6. + stride * 13.);
                legs.move_to(at(left + shoulder, top + 61.));
                legs.line_to(at(left + knee, top + 77.));
                legs.line_to(at(left + hoof, top + 87. - 9. * stride));
            }
        }
        if let Ok(path) = legs.build() {
            window.paint_path(path, rgb(0x8a5343));
        }
        let b = rect(x + left * unit, y + top * unit, unit * 104., unit * 80.);
        let _ = window.paint_image(b, b, Default::default(), deer.clone(), 0, false);
    }
    glow(
        window,
        x + 5. * unit,
        y + (positions[0].1 + 36.) * unit,
        unit * 22.,
        0xff6438,
        0.95,
    );
    let b = rect(x + 248. * unit, y + seat * unit, unit * 144., unit * 100.);
    let _ = window.paint_image(b, b, Default::default(), sleigh, 0, false);
    for i in 0..10 {
        let age = (seed(i, 115) + phase / TAU).fract();
        let sparkle = (age * PI).sin();
        let p = at(375. + age * 85., 85. + (seed(i, 423) - 0.5) * 46. * age);
        dot(
            window,
            p.x.as_f32(),
            p.y.as_f32(),
            unit * 3. * sparkle,
            0xffda79,
            sparkle,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sleigh_is_an_occasion_not_a_continuous_loop() {
        let cycle = motion::SCENE_DRIFT.as_secs_f32();
        assert!(crossing(0.).is_none());
        assert!(crossing(cycle * 0.6).is_some());
        assert!(crossing(cycle * 1.6).is_none());
        assert!(crossing(cycle * 2.6).is_none());
        assert!(crossing(cycle * 3.6).is_some());
    }
}
