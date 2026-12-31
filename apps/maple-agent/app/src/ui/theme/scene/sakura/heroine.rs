//! The shrine dancer. The fan opens one rib at a time, the sleeves follow
//! the wrists, and the ornament swings from a pin in the turning head.
//! All parts share the same cached, hand-drawn sheet and scene clock.

use std::f32::consts::TAU;

use gpui::{App, Point, Window, point};

use super::super::{
    Activity, Frame, Glide, Rect,
    sprites::{Atlas, Tile},
};
use crate::ui::motion;

const SHEET: &[u8] = include_bytes!("heroine/dancer.svg");
const BLOSSOM: Tile = Tile(581., 175., 24., 24.);

/// Pause on the support foot before changing direction. A normalized
/// derivative drives the heel lift and the wind in the sleeves.
pub(super) fn step(seconds: f32) -> Glide {
    let phase = (seconds / motion::SCENE_DRIFT.as_secs_f32() * 1.5).fract();
    let beat = phase * TAU;
    let arc = beat + 0.16 * (2. * beat).sin();
    Glide {
        offset: arc.sin(),
        velocity: arc.cos() * (1. + 0.32 * (2. * beat).cos()) / 1.32,
        phase,
    }
}

fn cue(t: f32, start: f32, end: f32, ease: f32) -> f32 {
    motion::smoothstep(((t - start).min(end - t) / ease).clamp(0., 1.))
}

fn jump(t: f32) -> f32 {
    (4. * t * (1. - t)).max(0.)
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Eyes {
    #[default]
    Open,
    Blink,
    Smile,
    Wink,
    Stars,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
enum Mouth {
    #[default]
    Smile,
    Singing,
    Wonder,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
struct Pose {
    feet: [Point<f32>; 2],
    waist: Point<f32>,
    head: Point<f32>,
    look: Point<f32>,
    roll: f32,
    left: f32,
    right: f32,
    wave: bool,
    lift: f32,
    airborne: f32,
    gust: f32,
    hem: f32,
    fan: usize,
    eyes: Eyes,
    mouth: Mouth,
}

impl Pose {
    fn palm(self) -> Point<f32> {
        self.waist + point(199., 100. - 18. * self.right)
    }

    fn grip(self) -> Point<f32> {
        self.waist + point(46., 106. - 18. * self.left)
    }
}

fn pose(frame: Frame) -> Pose {
    let (t, gait, hello, cheer) = if frame.moving {
        (
            frame.seconds,
            frame.travel,
            frame.greeting,
            frame.celebration,
        )
    } else {
        (0., Glide::default(), 0., 0.)
    };
    let working = frame.engagement;
    let waiting = f32::from(frame.activity == Activity::Waiting);
    let beat = t / motion::RUNNING_SHINE.as_secs_f32();
    let turn = beat * TAU;
    let sway = turn.sin();
    let breath = (turn * 2.).sin();
    let wave = cue(hello, 0., 1., 0.25) * (1. - waiting);
    let flourish = cue(cheer, 0., 0.98, 0.18);
    let swish = (TAU * hello * 2.).sin() * wave;
    let wrist = (turn * 2.5).sin();
    let gesture = wave.max(flourish);

    // At the turn a gust lifts her just above the promenade. A successful
    // task gets a faster curtsy, takeoff and toe-first landing.
    let airborne = jump((gait.phase - 0.676) / 0.138) * (1. - working.max(waiting).max(gesture));
    let lift = jump((cheer - 0.19) / 0.44).max(0.84 * airborne);
    let bend = jump(cheer / 0.19) + jump((cheer - 0.63) / 0.19);
    let stride = (gait.phase * TAU * 7.).sin() * gait.velocity.abs();
    let waist = point(
        2.3 * sway + 1.9 * gait.velocity,
        1.4 * breath - 2.3 * stride.abs() + 5.4 * bend - 7.5 * lift,
    );
    let feet = [-1., 1.].map(|side| {
        let rise = (side * stride).max(0.);
        point(
            3. * rise * gait.velocity + side * (4. * lift - 2. * bend) + 4. * airborne,
            -7. * rise - (12. + 4. * side) * lift - 3. * airborne,
        )
    });
    let gust = (0.45 * sway + 0.3 * wrist - 0.35 * gait.velocity + 0.68 * airborne).clamp(-1., 1.);
    let head = waist
        + point(
            2. * sway + 2.5 * wave - 1.7 * waiting - 1.5 * working,
            1.4 * breath + working * (1.8 + 1.4 * wrist) - wave + 2. * bend,
        );
    let tilt = (1.25 * sway + 2. * wave - 2. * waiting - working + flourish)
        .round()
        .clamp(-2., 2.);
    let roll = (tilt * (1. - lift)).round();
    let look = frame.pointer.filter(|_| frame.moving).unwrap_or_default() * wave * 1.8
        + point(
            0.86 * gait.velocity - 1.1 * working + 1.35 * waiting,
            working + 0.6 * waiting,
        );
    let eyes = if (0.24..0.59).contains(&cheer) {
        Eyes::Stars
    } else if (0.57..0.87).contains(&cheer) || airborne > 0.8 {
        Eyes::Smile
    } else if (0.29..0.66).contains(&hello) && wave > 0. {
        Eyes::Wink
    } else if (0.37..0.399).contains(&beat.fract()) {
        Eyes::Blink
    } else {
        Eyes::Open
    };
    let mouth = if wave > 0.35 || flourish > 0.3 || eyes == Eyes::Smile {
        Mouth::Singing
    } else if waiting > 0. {
        Mouth::Wonder
    } else {
        Mouth::Smile
    };

    // Pull the fan closed to listen, then unfurl and present it on a beat.
    // Match its angle to the folded poses as the first ribs close.
    let fold = waiting
        .max(working * (0.7 + 0.26 * wrist))
        .max(cue(gait.phase, 0.285, 0.415, 0.053))
        * (1. - gesture);
    let sweep = 1.8 * sway + 1.15 * wrist + swish - 2.7 * flourish + 2.2 * airborne;
    let fan = if fold >= 0.24 {
        12 - (fold * 3.).round() as usize
    } else {
        (4. + sweep * (1. - 4. * fold)).round().clamp(0., 8.) as usize
    };
    Pose {
        feet,
        waist,
        head,
        look,
        roll,
        left: (0.68 * sway + 0.26 * wrist + 0.68 * flourish - 0.52 * fold + 0.82 * airborne)
            .clamp(-1., 1.),
        right: (-0.7 * sway + 0.28 * breath + gesture + 0.22 * swish + 0.5 * waiting)
            .clamp(-1., 1.),
        wave: gesture > 0.25,
        lift,
        airborne,
        gust,
        hem: 0.4 * (turn * 2. - 0.7).sin() + 0.7 * gust,
        fan,
        eyes,
        mouth,
    }
}

struct Rig<'a>(Atlas<'a>);

impl Rig<'_> {
    fn face(&mut self, pose: Pose) {
        let angle = (pose.roll * 4.).to_radians();
        let (sin, cos) = angle.sin_cos();
        let at = |x: f32, y: f32| {
            let (x, y) = (x - 120., y - 56.);
            pose.head + point(120. + cos * x - sin * y, 56. + sin * x + cos * y)
        };
        self.0.draw(
            Tile(144. * (2. + pose.roll), 0., 144., 108.),
            pose.head + point(48., 0.),
        );
        for (i, x) in [102., 132.].into_iter().enumerate() {
            let eye = match pose.eyes {
                Eyes::Blink => Tile(550., 148., 28., 24.),
                Eyes::Wink | Eyes::Smile if i == 1 => Tile(508., 219., 28., 24.),
                Eyes::Smile => Tile(522., 148., 28., 24.),
                _ => Tile(466. + 28. * i as f32, 148., 28., 24.),
            };
            let p = at(x, 62.) + pose.look - point(14., 12.);
            self.0.draw(eye, p);
            if pose.eyes == Eyes::Stars {
                self.0.draw(Tile(578., 148., 28., 24.), p);
            }
        }
        let x = match pose.mouth {
            Mouth::Smile => 466.,
            Mouth::Singing => 488.,
            Mouth::Wonder => 510.,
        };
        self.0
            .draw(Tile(x, 172., 22., 16.), at(117., 79.) - point(11., 8.));
        self.0.draw(
            Tile(555., 178., 18., 40.),
            at(160., 56.) + point(3. * pose.gust, 0.),
        );
    }

    /// The same updraft that catches the skirt sends five petals around
    /// the dancer, passing behind her feet on the far half of the orbit.
    fn orbit(&mut self, lift: f32, phase: f32, front: bool) {
        if lift <= 0. {
            return;
        }
        for i in 0..5 {
            let theta = TAU * (i as f32 / 5. + 8. * phase);
            let (depth, side) = theta.sin_cos();
            if (depth >= 0.) == front {
                let at = point(120. + 78. * side, 215. - 26. * lift + 17. * depth);
                self.0.token(BLOSSOM, at, lift * (14. + 4. * depth));
            }
        }
    }

    fn costume(&mut self, pose: Pose, phase: f32) {
        let Pose {
            waist, gust, lift, ..
        } = pose;
        self.0.place(
            Tile(550., 219., 140., 22.),
            point(50. + 12. * lift, 205.),
            140. - 24. * lift,
            22.,
        );
        self.orbit(pose.airborne, phase, false);
        self.0.place(
            Tile(0., 108., 216., 144.),
            pose.head + point(12. + 6. * gust, 14. - 3. * gust),
            216. - 9. * gust,
            144. + 6. * gust,
        );
        self.0.place(
            Tile(610., 112., 96., 60.),
            waist + point(136., 111. + 9. * gust),
            93. + 9. * gust,
            60. + 12. * gust,
        );
        for (i, p) in pose.feet.into_iter().enumerate() {
            self.0.draw(
                Tile(466. + 40. * i as f32, 108., 40., 38.),
                p + point(84. + 32. * i as f32, 182.),
            );
        }
        let flare = 6. * pose.hem.abs() + 12. * lift;
        self.0.place(
            Tile(320., 108., 146., 108.),
            waist + point(47. + 5. * pose.hem - flare * 0.5, 107.),
            146. + flare,
            108. - 3. * lift,
        );

        // Move the cuff continuously between adjacent drawn sleeve shapes.
        for (i, raise) in [pose.left, pose.right].into_iter().enumerate() {
            let cell = (2. * raise).round();
            self.0.draw(
                Tile(80. * (cell + 2.), 252. + i as f32 * 144., 80., 144.),
                waist + point(32. + 96. * i as f32, 64. - 9. * (2. * raise - cell)),
            );
        }
        self.0
            .draw(Tile(216., 108., 104., 88.), waist + point(68., 72.));

        let pivot = pose.grip();
        let col = (pose.fan % 3) as f32;
        let row = (pose.fan / 3) as f32;
        self.0.draw(
            Tile(400. + col * 96., 252. + row * 68., 96., 68.),
            pivot - point(48., 46.),
        );
        self.0
            .draw(Tile(466., 192., 24., 24.), pivot - point(12., 12.));
        self.0.draw(
            Tile(if pose.wave { 522. } else { 490. }, 188., 32., 28.),
            pose.palm() - point(17., 13.),
        );
        self.face(pose);
        self.orbit(pose.airborne, phase, true);
    }

    fn gestures(&mut self, pose: Pose, frame: Frame) {
        const CRANE: Tile = Tile(610., 176., 50., 40.);
        const STAR: Tile = Tile(586., 198., 18., 18.);
        const HEART: Tile = Tile(468., 219., 28., 28.);
        let hand = pose.palm();
        let beat = if frame.moving {
            frame.seconds * TAU / motion::RUNNING_BREATH.as_secs_f32()
        } else {
            0.
        };
        if frame.activity == Activity::Waiting {
            // Her open hand holds a folded wish. The bird stays in place
            // when motion stops so the request still has a distinct pose.
            self.0
                .token(CRANE, hand - point(0., 16. + 4. * beat.sin().max(0.)), 41.);
        } else if frame.moving && frame.celebration > 0. {
            // Two sprays bloom in sequence along the outside of her arms.
            for side in [-1., 1.] {
                for i in 0..5 {
                    let k = i as f32;
                    let t = (frame.celebration - 0.12 - 0.047 * k) / 0.67;
                    let height = jump(t);
                    let x = 120. + side * (78. + 10. * t + (11. * k - 13.) * height);
                    let y = 93. + 10. * t - (85. - 8. * k) * height;
                    let tile = if i % 2 == 0 { BLOSSOM } else { STAR };
                    self.0.token(tile, point(x, y), (20. - 1.5 * k) * height);
                }
            }
        } else if frame.moving && frame.greeting > 0. {
            let age = frame.greeting;
            let at = hand + point(6. + 7. * (age * TAU).sin(), -13. - 42. * age);
            self.0.token(HEART, at, 24. * cue(age, 0.1, 0.95, 0.27));
        } else if frame.engagement > 0. {
            let at = hand + point(4. * beat.sin(), -26. + 4. * (2. * beat).sin());
            self.0.token(BLOSSOM, at, 27. * frame.engagement);
            self.0.token(
                STAR,
                at + point(15., -10.),
                (9. + 4. * beat.sin()) * frame.engagement,
            );
        }
    }
}

pub(super) fn paint(mut bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    // Leave room for the fan and jump around the 240-unit drawing,
    // with the boards on the scene's baseline at (216 + 9) / 250.
    let unit = bounds.size.width / 250.;
    bounds.origin += point(unit * 5., unit * 9.);
    if let Some(atlas) = Atlas::new(SHEET, bounds, 250., window, cx) {
        let mut rig = Rig(atlas);
        let pose = pose(frame);
        rig.costume(pose, frame.travel.phase);
        rig.gestures(pose, frame);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn the_atlas_rasterizes_at_retina_scale(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        super::super::super::assert_artwork(&renderer, SHEET, 720, 540);
    }

    #[test]
    fn reduced_motion_holds_a_pose_and_preserves_the_request() {
        let waiting = Frame {
            activity: Activity::Waiting,
            ..Default::default()
        };
        let still = pose(waiting);
        assert_eq!(still.mouth, Mouth::Wonder);
        assert_eq!(still.fan, 9);
        assert_eq!(
            pose(Frame {
                seconds: 47.,
                travel: step(47.),
                greeting: 0.4,
                pointer: Some(point(1., -1.)),
                celebration: 0.42,
                ..waiting
            }),
            still
        );
        assert_ne!(pose(Frame::default()), still);
    }

    #[test]
    fn a_wave_and_a_jump_read_differently_from_a_working_step() {
        let moving = Frame {
            moving: true,
            ..Default::default()
        };
        let wave = pose(Frame {
            greeting: 0.44,
            ..moving
        });
        let leap = pose(Frame {
            celebration: 0.4,
            ..moving
        });
        let work = pose(Frame {
            engagement: 1.,
            activity: Activity::Working,
            ..moving
        });
        assert!(wave.wave && wave.eyes == Eyes::Wink);
        assert!(leap.eyes == Eyes::Stars && leap.feet.iter().all(|foot| foot.y < 0.));
        assert!(!work.wave && work.fan >= 9 && work.eyes == Eyes::Open);
    }

    #[test]
    fn the_return_turn_lifts_the_hem_then_settles_before_the_next_step() {
        let at = |phase: f32| {
            pose(Frame {
                moving: true,
                travel: Glide {
                    phase,
                    ..Default::default()
                },
                ..Default::default()
            })
        };
        assert_eq!(at(0.65).lift, 0.);
        let turn = at(0.745);
        assert!(turn.airborne > 0.99 && turn.eyes == Eyes::Smile);
        assert_eq!(at(0.82).lift, 0.);
    }

    #[test]
    fn footfall_and_fan_sweep_stay_in_bounds_even_when_gestures_coincide() {
        for tick in 0..720 {
            let seconds = tick as f32 / 15.;
            let travel = step(seconds);
            assert!(travel.offset.abs() <= 1. && travel.velocity.abs() <= 1.);
            for accent in 0..=24 {
                let pose = pose(Frame {
                    seconds,
                    travel,
                    moving: true,
                    greeting: 0.4,
                    celebration: accent as f32 / 24.,
                    ..Default::default()
                });
                assert!(pose.fan < 12 && pose.roll.abs() <= 2.);
                assert!(pose.left.abs() <= 1. && pose.right.abs() <= 1.);
                assert!(pose.grip().x + 5. >= 45.);
                // Hairpins occupy the uppermost five units at full tilt.
                assert!(pose.head.y + 9. + 5. >= 0.);
                assert!(pose.feet.iter().all(|foot| foot.y <= 0.));
            }
        }
    }
}
