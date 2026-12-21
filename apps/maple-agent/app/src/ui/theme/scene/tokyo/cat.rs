//! The last train's station cat. One reusable atlas holds an articulated
//! lucky cat, its headphones, a luminous fish and the little stage effects.

use std::f32::consts::TAU;

use gpui::{App, Pixels, Point, Window, point, px};

use super::super::{
    Activity, Frame, Glide, Layout, Rect,
    sprites::{Atlas, Tile},
};
use crate::ui::motion;

const NEKO: &[u8] = include_bytes!("cat/neko.svg");
const SIDE: f32 = 240.;

/// Keep the wave and the music at the turns without parking the cat there.
/// Match the gait to actual distance to keep the paws still in the gallery.
pub(super) fn prowl(layout: Layout, actor: Rect, seconds: f32) -> (Point<Pixels>, Glide) {
    let stage = layout.bounds;
    let width = stage.size.width;
    let side = actor.size.width;
    let (left, right) = if layout.content.is_some() {
        (0.31, 0.738)
    } else {
        (0.3, 0.96)
    };
    let reach = (width * 0.122)
        .min(side * 0.9)
        .min(actor.center().x - stage.left() - width * left - side * 0.45)
        .min(stage.right() - actor.center().x - width * (1. - right) - side * 0.45)
        .max(Pixels::ZERO);
    let phase = (seconds * 1.5 / motion::SCENE_DRIFT.as_secs_f32()).fract();
    let angle = phase * TAU;
    const EASE: f32 = 0.16;
    let turn = angle + EASE * (angle * 2.).sin();
    let offset = -turn.sin();
    let stride = (reach / px(52.)).min(1.);
    // Derivative of the same route, normalized to its peak speed.
    let velocity = -turn.cos() * (1. + 2. * EASE * (angle * 2.).cos()) / (1. + 2. * EASE) * stride;
    (
        point(reach * offset, side * (-0.057 * offset * offset * stride)),
        Glide {
            offset,
            velocity,
            phase,
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Eyes {
    Open,
    Wink,
    Blink,
    Happy,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Pose {
    head: Point<f32>,
    body: Point<f32>,
    eyes: Eyes,
    gaze: Point<f32>,
    paws: [Point<f32>; 2],
    feet: [Point<f32>; 2],
    tail: f32,
    ears: f32,
    bell: f32,
    hop: f32,
    note: f32,
    wave: f32,
    cheer: f32,
    fish: f32,
}

fn arc(t: f32) -> f32 {
    (4. * t * (1. - t)).max(0.)
}

fn pulse(t: f32) -> f32 {
    motion::smoothstep((t.min(1. - t) * 4.).clamp(0., 1.))
}

fn pose(frame: Frame) -> Pose {
    let (t, glide, greeting, cheer) = if frame.moving {
        (
            frame.seconds,
            frame.travel,
            frame.greeting,
            frame.celebration,
        )
    } else {
        (0., Glide::default(), 0., 0.)
    };
    let waiting = frame.activity == Activity::Waiting;
    let fish = frame.engagement;
    let pace = t / motion::RUNNING_BREATH.as_secs_f32();
    let beat = TAU * pace;
    let breath = beat.sin();
    let velocity = glide.velocity;
    let step = (TAU * 2.5 * glide.offset).sin() * velocity.abs().sqrt();

    // Alternate a beckoning gesture and a beat of music during the two
    // pauses in the walk. A greeting or a finished run takes precedence.
    let music = (glide.phase - 0.67) / 0.16;
    let salute = (glide.phase - 0.17) / 0.16;
    let idle = (1. - fish) * (1. - f32::from(waiting)) * (1. - pulse(cheer));
    let note = arc(music) * idle * (1. - pulse(greeting));
    let wave = pulse(greeting).max(pulse(salute) * idle) * (1. - pulse(cheer));
    let beckon = (TAU * 2. * if greeting > 0. { greeting } else { salute }).sin() * wave;
    let hop = arc((cheer - 0.18) / 0.48);
    let lift = pulse(cheer);
    let jump = -14. * hop + 6. * (arc(cheer / 0.18) + arc((cheer - 0.66) / 0.18));
    let body = point(
        velocity * 4. - step * 2.,
        jump - 4. - 5. * step.abs() + 2.2 * breath + 2.7 * note * (beat * 2.).cos(),
    );
    let head = body
        + point(
            velocity * 2. + 3. * note * breath - 2. * wave,
            1.5 * (beat + 0.35).sin() + 2.6 * wave * beckon - 2.5 * f32::from(waiting),
        );
    let feet = [-1., 1.].map(|side| {
        point(
            112. + side * (22. + 5. * hop) + 5.5 * side * step,
            206. - 12. * (side * step).max(0.) - 18. * hop,
        )
    });
    let paws = [-1., 1.].map(|side| {
        let hello = if side < 0. { wave } else { 0. };
        let reaching = if side > 0. {
            fish.max(f32::from(waiting))
        } else {
            0.
        };
        let raise = hello.max(lift).max(reaching * 0.92);
        body + point(
            112. + side * (39. + 28. * raise + 3. * breath + 6. * note + 5. * beckon * hello),
            181. - 39. * raise - 12. * lift - 11. * beckon * hello + 6. * reaching * breath
                - 9. * note
                + side * step * 5.,
        )
    });
    let eyes = if hop > 0.12 || note > 0.7 {
        Eyes::Happy
    } else if wave > 0.95 && (greeting > 0.44 || salute > 0.55 && salute < 0.8) {
        Eyes::Wink
    } else if (0.7..0.752).contains(&pace.fract()) {
        Eyes::Blink
    } else {
        Eyes::Open
    };
    let gaze = match frame.pointer.filter(|_| frame.moving) {
        Some(p) => point(p.x.clamp(-1., 1.) * 3.6, p.y.clamp(-1., 1.) * 2.6),
        None => point(
            2.4 * velocity + 2.9 * fish + 2.8 * f32::from(waiting),
            -1.8 * fish * (0.5 * breath + 0.5) - 1.8 * f32::from(waiting),
        ),
    };
    Pose {
        head,
        body,
        eyes,
        gaze,
        paws,
        feet,
        tail: (beat * 0.5).sin() * 0.65 + 0.32 * velocity,
        ears: 5. * arc((pace.fract() - 0.18) * 8.) + 2. * wave,
        bell: -3. * velocity - 3. * step + note * 4. * breath,
        hop,
        note,
        wave,
        cheer,
        fish,
    }
}

// Tile origins match the character drawing in neko.svg. Move the headphones
// as one piece with the face, leaving the two ears free to flick separately.
fn face(rig: &mut Atlas<'_>, pose: &Pose) {
    let head = pose.head;
    rig.draw(Tile(204., 0., 176., 100.), head + point(24., 16.));
    for (x, y, col) in [(35., pose.ears, 384.), (121., pose.ears * 0.35, 456.)] {
        rig.place(
            Tile(col, 0., 68., 80.),
            head + point(x, 12. + y),
            68.,
            80. - y,
        );
    }
    rig.draw(Tile(0., 0., 200., 124.), head + point(12., 38.));
    for (x, col) in [(80., 0.), (144., 52.)] {
        let p = head + point(x, 104.);
        match pose.eyes {
            Eyes::Blink => rig.draw(Tile(140., 224., 36., 22.), p - point(18., 11.)),
            Eyes::Happy => rig.draw(Tile(140., 250., 36., 22.), p - point(18., 11.)),
            Eyes::Wink if col == 0. => rig.draw(Tile(140., 250., 36., 22.), p - point(18., 11.)),
            _ => {
                rig.draw(Tile(col, 224., 48., 48.), p - point(24., 24.));
                rig.draw(Tile(104., 224., 32., 38.), p + pose.gaze - point(16., 19.));
            }
        }
    }
    if pose.wave > 0.35 || pose.hop > 0.1 || pose.note > 0.35 {
        rig.draw(Tile(180., 250., 32., 22.), head + point(96., 120.));
    } else {
        rig.draw(Tile(180., 224., 32., 22.), head + point(96., 119.));
    }
}

fn costume(rig: &mut Atlas<'_>, p: &Pose) {
    rig.place(
        Tile(268., 128., 204., 36.),
        point(10. + 22. * p.hop, 196.),
        204. - 44. * p.hop,
        36.,
    );
    rig.place(
        Tile(152., 128., 112., 92.),
        p.body + point(126., 121. + 15. * p.tail),
        109. + 8. * p.tail,
        92. - 15. * p.tail,
    );
    rig.draw(Tile(268., 168., 52., 38.), p.feet[0] - point(28., 24.));
    rig.draw(Tile(324., 168., 52., 38.), p.feet[1] - point(24., 24.));
    rig.draw(Tile(0., 128., 148., 88.), p.body + point(20., 126.));
    rig.draw(
        Tile(216., 224., 36., 42.),
        p.body + point(94. + p.bell, 157.),
    );
    face(rig, p);
    for (side, paw) in [-1., 1.].into_iter().zip(p.paws) {
        let shoulder = p.body + point(112. + 31. * side, 166.);
        rig.draw(
            Tile(472., 168., 36., 36.),
            (shoulder + paw) * 0.5 - point(18., 18.),
        );
        if paw.y < shoulder.y || p.wave > 0.32 && side < 0. {
            rig.draw(Tile(424., 168., 44., 44.), paw - point(22., 22.));
        } else {
            rig.draw(Tile(380., 168., 40., 44.), paw - point(20., 22.));
        }
    }
}

fn catch(pose: &Pose) -> (Point<f32>, f32) {
    let t = (pose.cheer / 0.5).min(1.);
    let fall = motion::smoothstep(t * t);
    let fade = motion::smoothstep(((t - 0.58) / 0.42).clamp(0., 1.));
    let width = 47. * (1. - fade) * (pose.fish + 5. * t).min(1.);
    let p = pose.paws[1] + point(30. - 24. * fall, -66. - 34. * arc(t) + 57. * fall);
    (point(p.x.min(219.), p.y), width)
}

fn performance(rig: &mut Atlas<'_>, pose: &Pose, frame: Frame) {
    const FISH: Tile = Tile(256., 224., 56., 36.);
    const NOTE: Tile = Tile(316., 224., 38., 34.);
    const QUESTION: Tile = Tile(358., 224., 34., 42.);
    const HEART: Tile = Tile(396., 224., 34., 32.);
    const STAR: Tile = Tile(434., 224., 24., 24.);
    let phase = if frame.moving {
        TAU * frame.seconds / motion::RUNNING_BREATH.as_secs_f32()
    } else {
        0.
    };
    let hand = pose.paws[1];
    if frame.activity == Activity::Waiting {
        rig.token(QUESTION, hand + point(28., -58. + 4. * phase.sin()), 36.);
    } else if pose.cheer > 0. {
        // The fish jumps out of the hologram and lands on the paw.
        // Keep its arc outside the ears and dissolve into a spray of hearts.
        let (fish, width) = catch(pose);
        rig.token(FISH, fish, width);
        for side in [-1., 1.] {
            for (delay, spread) in [(0.1, 0.25), (0.2, 0.75), (0.35, 1.)] {
                let age = (pose.cheer - delay) / 0.54;
                let jump = arc(age);
                let p = point(
                    112. + side * (69. + 28. * spread + 5. * age),
                    142. - jump * (68. + 42. * spread) + 36. * age,
                );
                rig.token(if spread == 0.75 { HEART } else { STAR }, p, 26. * jump);
            }
        }
    } else if pose.fish > 0. {
        let center = point(
            (hand.x + 31. + 5. * phase.cos()).min(219.),
            hand.y - 67. + 18. * phase.sin(),
        );
        rig.token(FISH, center, 47. * pose.fish);
        for offset in [0., 0.5] {
            let age = (phase / TAU + offset).fract();
            let p = center + point(-13. + 6. * (phase + age).sin(), -13. - 26. * age);
            rig.token(STAR, p, 12. * arc(age) * pose.fish);
        }
    } else if pose.wave > 0. {
        rig.token(
            HEART,
            pose.head + point(26., 52. - 12. * pose.wave),
            30. * pose.wave,
        );
    } else if pose.note > 0. {
        rig.token(
            NOTE,
            pose.head + point(211., 67. - pose.note * 18.),
            37. * pose.note,
        );
        rig.token(STAR, pose.head + point(20., 58.), 20. * pose.note);
    }
}

pub(super) fn paint(mut bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    // Leave headroom for a leap and keep the sole at 90% of the slot.
    let design_width = SIDE + 16.;
    let unit = bounds.size.width / design_width;
    bounds.origin += point(unit * 9., unit * 14.4);
    let Some(mut rig) = Atlas::new(NEKO, bounds, design_width, window, cx) else {
        return;
    };
    let pose = pose(frame);
    costume(&mut rig, &pose);
    performance(&mut rig, &pose, frame);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn the_station_cat_has_one_transparent_sheet(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        super::super::super::assert_artwork(&renderer, NEKO, 528, 276);
    }

    #[test]
    fn the_cat_follows_the_pointer_beckons_and_celebrates() {
        let wave = pose(Frame {
            moving: true,
            greeting: 0.6,
            pointer: Some(point(-1., 1.)),
            ..Frame::default()
        });
        assert_eq!(wave.eyes, Eyes::Wink);
        assert!(wave.gaze.x < 0. && wave.gaze.y > 0.);
        assert!(wave.paws[0].y < wave.paws[1].y);
        let leap = pose(Frame {
            moving: true,
            celebration: 0.42,
            ..Frame::default()
        });
        assert!(leap.hop > 0.99);
        assert!(leap.feet.iter().all(|p| p.y < 190.));
        assert_eq!(leap.eyes, Eyes::Happy);
        assert!(leap.paws.iter().all(|p| p.y < 135.));
    }

    #[test]
    fn the_cat_turns_smoothly_without_parking_during_either_gesture() {
        let layout = Layout {
            bounds: super::super::super::rect(0., 0., 456., 216.),
            content: None,
        };
        let actor = layout.area(super::super::super::Region::Stage);
        let at = |seconds| prowl(layout, actor, seconds).1;
        for (time, side) in [(4., -1.), (12., 1.)] {
            let turn = at(time);
            assert!((turn.offset - side).abs() < 0.001);
            assert!(turn.velocity.abs() < 0.001);
            let before = at(time - 0.6);
            let after = at(time + 0.6);
            assert!(before.velocity * side > 0. && after.velocity * side < 0.);
            assert!(before.offset.abs() < 0.99 && after.offset.abs() < 0.99);
        }
    }

    #[test]
    fn the_fish_lands_in_the_paw_even_when_the_train_is_moving() {
        let stage = super::super::super::rect(40., 80., 392., 185.);
        let layout = Layout {
            bounds: stage,
            content: None,
        };
        let actor = layout.area(super::super::super::Region::Stage);
        for i in 0..320 {
            let now = 16. * i as f32 / 320.;
            let (position, travel) = prowl(layout, actor, now);
            assert!(travel.velocity.abs() <= 1. && travel.offset.abs() <= 1.);
            assert!(position.y <= Pixels::ZERO);
            for j in 0..=30 {
                let p = pose(Frame {
                    moving: true,
                    seconds: now,
                    travel,
                    celebration: j as f32 / 60.,
                    ..Frame::default()
                });
                let (fish, width) = catch(&p);
                assert!(fish.x + width * 0.5 < SIDE + 7.);
                assert!(fish.y - width * 0.33 > -14.);
                assert!(p.head.y + 16. > -14.);
                if j == 30 {
                    assert_eq!(width, 0.);
                    assert!((fish.x - p.paws[1].x).abs() < 10.);
                }
            }
        }
    }

    #[test]
    fn a_resting_cat_keeps_the_status_pose_and_stops_following_the_pointer() {
        for activity in [Activity::Idle, Activity::Waiting, Activity::Working] {
            let still = Frame {
                activity,
                engagement: f32::from(activity == Activity::Working),
                ..Frame::default()
            };
            let pose_at_pause = pose(Frame {
                seconds: 8.2,
                pointer: Some(point(1., -1.)),
                celebration: 0.6,
                greeting: 0.4,
                travel: Glide {
                    offset: 1.,
                    velocity: 0.7,
                    phase: 0.71,
                },
                ..still
            });
            assert_eq!(pose_at_pause, pose(still));
            if activity != Activity::Idle {
                assert!(pose_at_pause.paws[1].y < pose_at_pause.paws[0].y);
            }
        }
    }
}
