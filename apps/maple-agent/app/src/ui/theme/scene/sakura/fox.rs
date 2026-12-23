//! A small shrine fox swaps places with the dancer as you enter chat.
//! The same sprite can wave from the deck or look up from the flowers.
use super::super::sprites::{Atlas, Tile};
use super::{Frame, Rect, motion, rect};
use gpui::{App, Window, point};
use std::f32::consts::{PI, TAU};

const KITSUNE: &[u8] = include_bytes!("fox.svg");

#[derive(Default, Debug, PartialEq)]
struct Pose {
    head: f32,
    tail: f32,
    wave: f32,
    blink: bool,
    joy: f32,
    shine: f32,
}

fn pose(f: Frame) -> Pose {
    if !f.moving {
        return Pose::default();
    }
    let beat = f.seconds / motion::RUNNING_BREATH.as_secs_f32();
    let breath = beat * TAU;
    let love = f.celebration.max(f.greeting);
    let joy = (PI * love).sin().max(0.);
    let nod = (PI * ((beat * 0.25).fract() * 5. - 2.).clamp(0., 1.)).sin();
    Pose {
        head: -2.8 * breath.sin() + 5. * nod - 4. * joy,
        tail: (breath * 0.62).sin() * 7. + joy * 14. * (love * 5. * PI).sin(),
        wave: joy * (24. + 5. * (love * TAU * 2.).sin()),
        blink: ((beat * 0.5).fract() - 0.82).abs() < 0.019 || joy > 0.68 || nod > 0.75,
        joy,
        shine: (PI * ((beat * 0.33).fract() * 9. - 2.).clamp(0., 1.)).sin(),
    }
}

pub(super) fn deck(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let w = b.size.width.as_f32();
    let u = 0.88 * w / 180.;
    let x = b.center().x.as_f32() - 80. * u;
    let y = b.top().as_f32() + 0.9 * w - 145. * u;
    paint(rect(x, y, 180. * u, 156. * u), f, window, cx);
}

pub(super) fn paint(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let Some(mut fox) = Atlas::new(KITSUNE, b, 180., window, cx) else {
        return;
    };
    let pose = pose(f);
    fox.place(
        Tile(124., 0., 108., 104.),
        point(70., 44. - pose.tail),
        108.,
        104. + pose.tail,
    );
    fox.draw(Tile(0., 106., 124., 100.), point(8., 56.));
    if pose.wave < 7. {
        fox.draw(Tile(198., 106., 34., 50.), point(24., 104. - pose.wave));
    } else {
        fox.draw(Tile(130., 160., 38., 40.), point(16., 113. - pose.wave));
    }
    fox.draw(Tile(0., 0., 120., 100.), point(2., pose.head));
    if pose.blink {
        fox.draw(Tile(128., 142., 72., 12.), point(19., 51. + pose.head));
    } else {
        fox.draw(Tile(128., 112., 72., 28.), point(19., 43. + pose.head));
    }
    fox.token(
        Tile(201., 160., 30., 30.),
        point(144., 40. - 50. * f.celebration.max(f.greeting)),
        34. * pose.joy,
    );
    fox.token(
        Tile(170., 160., 30., 32.),
        point(54., 99.),
        25. * pose.shine,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paused_fox_keeps_its_rest_pose() {
        let mut frame = Frame {
            seconds: 1.6,
            greeting: 0.5,
            ..Default::default()
        };
        assert_eq!(pose(frame), Pose::default());
        frame.moving = true;
        assert!(pose(frame).wave > 20.);
    }
}
