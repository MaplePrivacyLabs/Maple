//! The lantern keeper. The rink is a 100 × 100 square, with ice at y=90.
//! The host moves the rink along a clear lane using the same sample that
//! drives the skates, gaze, scarf, and snow kicked up by the blades.

use std::f32::consts::TAU;

use gpui::{
    App, Bounds, LineCap, LineJoin, PathBuilder, PathStyle, Pixels, Point, StrokeOptions, Window,
    fill, linear_color_stop, linear_gradient, point, rgb, size,
};

use super::{Activity, Frame, Glide as Skate, asset, dot};
use crate::ui::motion;

const LAYERS: [&[u8]; 6] = [
    include_bytes!("snowman/body.svg"),
    include_bytes!("snowman/head.svg"),
    include_bytes!("snowman/star.svg"),
    include_bytes!("snowman/ice.svg"),
    include_bytes!("snowman/skates.svg"),
    include_bytes!("snowman/heart.svg"),
];

const LAPS_PER_DRIFT: f32 = 1.5;
const ICE_LEVEL: f32 = 90.5;

/// Linger at the turns. Velocity is the normalized derivative of the path,
/// so the skates and the spray ease to a stop at precisely the same moment.
pub(super) fn skating(seconds: f32) -> Skate {
    let phase = (seconds / motion::SCENE_DRIFT.as_secs_f32() * LAPS_PER_DRIFT).fract();
    let angle = phase * TAU;
    let swing = angle + 0.12 * (2. * angle).sin();
    Skate {
        phase,
        offset: -swing.sin(),
        velocity: -swing.cos() * (1. + 0.24 * (2. * angle).cos()) / 1.24,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Twig {
    shoulder: Point<f32>,
    elbow: Point<f32>,
    hand: Point<f32>,
    tips: [Point<f32>; 3],
}

impl Twig {
    fn new(shoulder: Point<f32>, side: f32, lift: f32, angle: f32) -> Self {
        // Rotate the fork with the arm. The lantern hangs from its junction.
        let branch = |theta: f32, length| point(side * theta.cos(), -theta.sin()) * length;
        let elbow = shoulder + branch(lift, 10.);
        let hand = elbow + branch(angle, 11.);
        Self {
            shoulder,
            elbow,
            hand,
            tips: [-0.78, 0., 0.78].map(|offset| hand + branch(angle + offset, 5.9)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pose {
    feet: [Point<f32>; 2],
    body: Point<f32>,
    head: Point<f32>,
    roll: f32,
    gaze: Point<f32>,
    lids: [f32; 2],
    left: Twig,
    right: Twig,
    star: Point<f32>,
    sparkle: f32,
    hearts: [Option<Bounds<f32>>; 2],
    hop: f32,
    breeze: f32,
    flutter: f32,
}

/// Ease into and out of a short gesture during a scene cue.
fn gesture(t: f32, start: f32, end: f32, ramp: f32) -> f32 {
    motion::smoothstep(((t - start).min(end - t) / ramp).clamp(0., 1.))
}

/// A short ballistic arc with both endpoints on the ice.
fn arc(t: f32) -> f32 {
    (4. * t * (1. - t)).max(0.)
}

/// Two hearts rise in succession above the waving hand. Shrink them as
/// the hand goes down or another gesture takes over.
fn hearts(t: f32, strength: f32) -> [Option<Bounds<f32>>; 2] {
    [(t / 0.9, 84., 22.), ((t - 0.31) / 0.69, 93., 11.)].map(|(age, x, extent)| {
        let width = strength * extent * gesture(age, 0.1, 1., 0.26);
        (width > 0.).then(|| {
            let center = point(x + 0.95 * (age * TAU).sin(), 45. - 33. * age);
            Bounds::new(center - point(0.5, 0.5) * width, size(width, width))
        })
    })
}

fn pose(frame: Frame) -> Pose {
    let (seconds, hello, cheer, skate) = if frame.moving {
        (
            frame.seconds,
            frame.greeting,
            frame.celebration,
            frame.travel,
        )
    } else {
        (0., 0., 0., Skate::default())
    };
    let working = frame.engagement;
    let waiting = f32::from(frame.activity == Activity::Waiting);
    let turn = seconds / motion::RUNNING_SHINE.as_secs_f32();
    let breath = (turn * TAU).sin();
    let reach = gesture(cheer, 0., 1., 0.2);
    let v = skate.velocity;
    let phase = skate.phase;

    // Shift weight to one blade, push away on the other. Once per circuit
    // bend before a hop, then lean into the landing. A star toss wins.
    let play = (1. - reach) * (1. - waiting) * (1. - working);
    let hop = arc((phase - 0.435) / 0.058) * play;
    let bend = (gesture(phase, 0.413, 0.435, 0.011) + gesture(phase, 0.493, 0.521, 0.014)) * play;
    let stride = phase * TAU * 6.;
    let edge = stride.sin() * v.abs() * (1. - hop);
    let feet = [-1., 1.].map(|side| {
        let kick = (side * edge).max(0.);
        point(
            51. + side * (10.5 + 4.5 * kick + 5. * hop) - 2. * v,
            ICE_LEVEL - 3.4 * kick - 7. * hop,
        )
    });
    let body = point(
        1.1 * v - 1.6 * edge,
        1.1 * edge * edge + 1.55 * bend - 7. * hop,
    );
    let lean = 2.9 * v - 1.25 * edge;
    let flutter = (2. * stride - 0.86).sin() * v.abs();
    let breeze = v + 0.12 * skate.offset;

    // Blow a kiss at one end of the pond and whenever someone says hello.
    let kiss = ((phase - 0.186) / 0.128).clamp(0., 1.);
    let hearts = if hello > 0. {
        hearts(hello, 1. - reach)
    } else {
        hearts(kiss, play)
    };
    let wave = gesture(hello, 0., 1., 0.22) * (1. - reach);
    let salute = gesture(kiss, 0., 1., 0.23) * play;
    let lift = (0.83 * working).max(reach).max(hop);
    let glide = v * (1. - lift);
    let left = Twig::new(
        point(33., 66.),
        -1.,
        0.4 + 0.36 * lift - 0.15 * glide,
        0.73 + 0.41 * lift - 0.13 * glide + 0.08 * edge,
    );
    let right = Twig::new(
        point(71., 66.),
        1.,
        0.4 + 0.3 * wave.max(reach).max(hop).max(salute) + 0.17 * glide,
        0.73 + 0.035 * breath + 0.18 * glide - 0.08 * edge
            + (wave * (0.56 + 0.28 * (TAU * 2.5 * hello).sin()))
                .max(0.5 * reach)
                .max(0.61 * hop)
                .max(0.53 * salute),
    );

    let height = arc((cheer - 0.18) / 0.62);
    let swing = (turn * TAU * 2.).sin() * (0.95 + 0.4 * working) - 1.25 * glide;
    let star = left.hand + point(swing - 4. * height, 14. - 46. * height);
    let blink = gesture(turn.fract(), 0.67, 0.72, 0.022);
    let smile = blink
        .max(gesture(cheer, 0.37, 0.67, 0.09))
        .max(gesture(kiss, 0.31, 0.73, 0.1) * play)
        .max(motion::smoothstep(hop));
    let wink = gesture(hello, 0.49, 0.72, 0.07) * (1. - reach);
    let mut gaze = point(
        1.52 * glide - 1.14 * working,
        0.85 * working - 0.9 * waiting - height,
    );
    if let Some(pointer) = frame.pointer {
        let glance = point(1.65 * pointer.x, 0.88 * pointer.y - 0.2);
        gaze += (glance - gaze) * wave;
    }
    Pose {
        feet,
        body,
        head: point(
            lean + 1.1 * waiting - 1.25 * working + 0.74 * wave,
            0.68 * breath * (1. - reach) + 0.65 * working - 1.6 * height - wave,
        ),
        roll: 0.18 * lean,
        gaze,
        lids: [smile, smile.max(wink)],
        left,
        right,
        star,
        sparkle: gesture(cheer, 0.25, 0.81, 0.24),
        hearts,
        hop,
        breeze,
        flutter,
    }
}

#[derive(Clone, Copy)]
struct Space {
    origin: Point<Pixels>,
    unit: Pixels,
    scale: f32,
}

impl Space {
    /// Leave headroom for the hop and space for both boots below the belly.
    fn torso(self, pose: &Pose) -> Self {
        Self {
            origin: self.at(point(6.75, 3.85) + pose.body),
            unit: self.unit * 0.865,
            ..self
        }
    }

    fn at(self, p: Point<f32>) -> Point<Pixels> {
        self.origin + p.map(|v| self.unit * v)
    }

    // GPUI rounds the two edges of a sprite separately. Snap its size first
    // so a subpixel movement can't stretch the knit pattern by a whole pixel.
    fn rect(self, p: Point<f32>, width: f32, height: f32) -> Bounds<Pixels> {
        let snap = |v: Pixels| (v * self.scale).round() / self.scale;
        Bounds::new(
            self.at(p).map(snap),
            size(snap(self.unit * width), snap(self.unit * height)),
        )
    }

    fn stroke(self, width: f32) -> PathBuilder {
        PathBuilder::default().with_style(PathStyle::Stroke(StrokeOptions {
            line_width: (self.unit * width).as_f32(),
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Default::default()
        }))
    }
}

/// The blades push bright chips out behind them. The clock gives each
/// chip an age and a different arc, with no particle state or allocations.
fn spray(rink: Space, skate: Skate, hop: f32, window: &mut Window) {
    let speed = skate.velocity.abs() * (1. - hop);
    if speed < 0.06 {
        return;
    }
    let trailing = -skate.velocity.signum();
    // Short ripples slide back into the ice as the trailing blade lifts.
    let mut traces = rink.stroke(0.77);
    let trail = |x, y| rink.at(point(51. + trailing * x, ICE_LEVEL + y));
    for (x, y) in [(18., 0.6), (26., 2.7), (35., -0.6)] {
        traces.move_to(trail(x, y));
        traces.curve_to(trail(x + speed * 12., y - 0.7), trail(x + 4., y + 0.6));
    }
    if let Ok(path) = traces.build() {
        window.paint_path(path, rgb(0xd1f7ff).opacity(0.73 * speed));
    }
    for i in 0..15 {
        let age = (skate.phase * 23. + i as f32 * 0.618).fract();
        let height = ((i * 7) % 15) as f32 / 15.;
        let lift = arc(age);
        let p = rink.at(point(
            51. + trailing * (15. + age * (20. + 11. * height)),
            89.7 - lift * (2. + 11. * height) * speed,
        ));
        dot(
            window,
            p.x.as_f32(),
            p.y.as_f32(),
            (rink.unit * (0.55 + 0.71 * height)).as_f32(),
            if i % 3 == 0 { 0xadf4ff } else { 0xfffdf5 },
            lift * speed,
        );
    }
}

/// Bend a ribbon from the collar to a moving hem. The gold piping and
/// four tassels share the hem's tangent as the wind changes direction.
fn scarf(space: Space, pose: &Pose, window: &mut Window) {
    let wind = pose.breeze;
    let knot = point(61.6, 58.) + pose.head;
    let hem = point(
        59. - 18. * wind + 1.8 * pose.flutter,
        77.9 - 3.1 * wind.abs() + 1.5 * pose.flutter - 1.8 * pose.hop,
    );
    let (dx, dy) = (-0.47 - wind + 0.18 * pose.flutter).sin_cos();
    let tangent = point(dx, dy);
    let across = point(dy, -dx);
    let at = |x, y| space.at(hem + across * x + tangent * y);
    let mut fabric = PathBuilder::fill();
    let left = knot - point(4., 0.);
    let right = knot + point(4., 0.);
    fabric.move_to(space.at(left));
    fabric.cubic_bezier_to(at(-5.3, 0.), space.at(left + point(3.8, 9.)), at(-5.3, -8.));
    fabric.curve_to(at(5.3, 0.), at(0., 1.7));
    fabric.cubic_bezier_to(
        space.at(right),
        at(5.3, -6.),
        space.at(right + point(5., 11.)),
    );
    fabric.close();
    if let Ok(path) = fabric.build() {
        window.paint_path(
            path,
            linear_gradient(
                164.,
                linear_color_stop(rgb(0x981637), 0.),
                linear_color_stop(rgb(0xff5148), 1.),
            ),
        );
    }
    let mut seam = space.stroke(1.12);
    seam.move_to(space.at(left + point(1.4, 1.)));
    seam.curve_to(at(-3.8, -7.), space.at(left + point(5.6, 8.5)));
    if let Ok(path) = seam.build() {
        window.paint_path(path, rgb(0xff9771).opacity(0.76));
    }
    let mut fringe = space.stroke(1.65);
    for (i, strand) in [-4.4, -1.45, 1.45, 4.4].into_iter().enumerate() {
        fringe.move_to(at(strand, 0.));
        fringe.line_to(at(strand + 0.72 * pose.flutter, 3.4 + (i % 2) as f32));
    }
    if let Ok(path) = fringe.build() {
        window.paint_path(path, rgb(0xaa203d));
    }
    let mut piping = space.stroke(1.6);
    for y in [-2., -5.4] {
        piping.move_to(at(-4.25, y));
        piping.curve_to(at(4.25, y), at(0., y + 1.6));
    }
    if let Ok(path) = piping.build() {
        window.paint_path(path, rgb(0xffdfa0));
    }
}

pub(super) fn paint(bounds: Bounds<Pixels>, frame: Frame, window: &mut Window, cx: &mut App) {
    // Request everything together. A partial load mustn't show a disembodied face.
    let [
        Some(body),
        Some(head),
        Some(lantern),
        Some(ice),
        Some(skates),
        Some(heart),
    ] = LAYERS.map(|bytes| asset(bytes, window, cx))
    else {
        return;
    };
    let pose = pose(frame);
    let rink = Space {
        origin: bounds.origin,
        unit: bounds.size.width / 100.,
        scale: window.scale_factor(),
    };
    let ground = rink.rect(point(16. + 7. * pose.hop, 84.), 70. - 14. * pose.hop, 14.);
    let _ = window.paint_image(ground, ground, Default::default(), ice, 0, false);
    if frame.moving {
        spray(rink, frame.travel, pose.hop, window);
    }
    // The two boots share a texture, but alternate between gliding and lifting.
    for (index, foot) in pose.feet.into_iter().enumerate() {
        let clip = rink.rect(foot - point(12., 14.4), 24., 16.);
        let atlas = Bounds::new(
            clip.origin - point(clip.size.width * index as f32, Pixels::ZERO),
            size(clip.size.width * 2., clip.size.height),
        );
        let _ = window.paint_image(clip, atlas, Default::default(), skates.clone(), 0, false);
    }

    let space = rink.torso(&pose);
    let at = |p| space.at(p);
    let rect = |p, w, h| space.rect(p, w, h);
    let stroke = |width| space.stroke(width);
    let torso = rect(point(16., 49.), 70., 48.);
    let head_bounds = rect(pose.head + point(24., 2.), 60., 64.);
    let _ = window.paint_image(torso, torso, Default::default(), body, 0, false);
    scarf(space, &pose, window);
    let _ = window.paint_image(head_bounds, head_bounds, Default::default(), head, 0, false);

    let face = (head_bounds.center() - at(point(54., 34.))).map(|v| v / space.unit);
    for (index, center) in [point(39.9, 41.8), point(56.5, 42.6)]
        .into_iter()
        .enumerate()
    {
        // One round-ended stroke closes from a vertical bead to a delighted crescent.
        let tilt = if index == 0 { -pose.roll } else { pose.roll };
        let eye = center + face + pose.gaze + point(0., tilt);
        let lid = pose.lids[index];
        let mut bead = stroke(4.85 - 3.1 * lid);
        bead.move_to(at(eye + point(-2. * lid, -0.72 + 1.44 * lid)));
        bead.curve_to(
            at(eye + point(2. * lid, 0.72)),
            at(eye + point(0., -3. * lid)),
        );
        if let Ok(path) = bead.build() {
            window.paint_path(path, rgb(0x1c2c40));
        }
        if lid < 0.5 {
            let glint = rect(eye + point(-1.6, -2.1), 1.72, 1.72);
            window.paint_quad(
                fill(glint, rgb(0xfffdf1).opacity(1. - 2. * lid)).corner_radii(space.unit),
            );
        }
    }
    if frame.activity == Activity::Waiting {
        let mut brow = stroke(1.2);
        brow.move_to(at(face + point(54., 37.2)));
        brow.curve_to(at(face + point(59., 37.9)), at(face + point(57., 35.8)));
        if let Ok(path) = brow.build() {
            window.paint_path(path, rgb(0x38415a));
        }
    }

    let mut arms = stroke(2.65);
    let mut fingers = stroke(2.);
    for twig in [pose.left, pose.right] {
        arms.move_to(at(twig.shoulder));
        arms.line_to(at(twig.elbow));
        arms.line_to(at(twig.hand));
        for tip in twig.tips {
            fingers.move_to(at(twig.hand));
            fingers.line_to(at(tip));
        }
    }
    for (brush, top, bottom) in [(arms, 0xd99354, 0x84412e), (fingers, 0xffca85, 0xca8548)] {
        if let Ok(path) = brush.build() {
            window.paint_path(
                path,
                linear_gradient(
                    180.,
                    linear_color_stop(rgb(top), 0.),
                    linear_color_stop(rgb(bottom), 1.),
                ),
            );
        }
    }

    if pose.star.y > pose.left.hand.y + 6.5 {
        let mut cord = stroke(1.04);
        cord.move_to(at(pose.left.hand));
        cord.line_to(at(pose.star - point(0., 6.5)));
        if let Ok(path) = cord.build() {
            window.paint_path(path, rgb(0xffdc88));
        }
    }
    let lantern_bounds = rect(pose.star - point(14., 14.), 28., 28.);
    let _ = window.paint_image(
        lantern_bounds,
        lantern_bounds,
        Default::default(),
        lantern,
        0,
        false,
    );
    if pose.sparkle > 0. {
        let mut sparks = PathBuilder::fill();
        for (x, y, radius) in [
            (7., 9., 2.),
            (24., 6., 2.9),
            (28., 20., 1.9),
            (8., 25., 2.4),
        ] {
            let center = point(x, y);
            let r = radius * pose.sparkle;
            let mut axis = point(0., r);
            sparks.move_to(at(center + axis));
            for _ in 0..4 {
                axis = point(-axis.y, axis.x);
                sparks.curve_to(at(center + axis), at(center));
            }
            sparks.close();
        }
        if let Ok(path) = sparks.build() {
            window.paint_path(path, rgb(0xffe595).opacity(pose.sparkle));
        }
    }
    for rect in pose.hearts.into_iter().flatten() {
        let bounds = rink.rect(rect.origin, rect.size.width, rect.size.height);
        let _ = window.paint_image(bounds, bounds, Default::default(), heart.clone(), 0, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn the_lantern_keeper_layers_rasterize(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for (bytes, (width, height)) in LAYERS.into_iter().zip([
            (140, 96),
            (150, 160),
            (84, 84),
            (140, 28),
            (144, 48),
            (64, 64),
        ]) {
            super::super::assert_artwork(&renderer, bytes, width, height);
        }
    }

    #[test]
    fn paused_companion_keeps_its_expression_and_freezes_even_during_a_gesture() {
        for activity in [
            Activity::Idle,
            Activity::Working,
            Activity::Waiting,
            Activity::Celebrate,
        ] {
            let rest = Frame {
                activity,
                engagement: f32::from(activity == Activity::Working),
                ..Frame::default()
            };
            let frozen = pose(Frame {
                seconds: 3.3,
                travel: skating(3.3),
                pointer: Some(point(1., 1.)),
                greeting: 0.6,
                celebration: 0.5,
                ..rest
            });
            assert_eq!(frozen, pose(rest));
            assert_eq!(frozen.lids, [0., 0.]);
        }
    }

    #[test]
    fn the_eyes_follow_the_pointer_only_during_the_wave() {
        let greet = |greeting, side| {
            pose(Frame {
                moving: true,
                greeting,
                pointer: Some(point(side, side)),
                ..Frame::default()
            })
        };
        let rest = greet(0., -1.);
        let upper_left = greet(0.4, -1.);
        let lower_right = greet(0.4, 1.);
        assert!(upper_left.gaze.x < 0. && upper_left.gaze.y < 0.);
        assert!(lower_right.gaze.x > 0. && lower_right.gaze.y > 0.);
        assert!(upper_left.right.hand.y < rest.right.hand.y);
        assert_eq!(rest, greet(1., 1.));
    }

    #[test]
    fn both_blades_touch_down_at_the_turns_and_the_loop_closes() {
        let lap = motion::SCENE_DRIFT.as_secs_f32() / LAPS_PER_DRIFT;
        for (t, x, v) in [
            (0., 0., -1.),
            (0.25, -1., 0.),
            (0.5, 0., 1.),
            (0.75, 1., 0.),
            (1., 0., -1.),
        ] {
            let skate = skating(t * lap);
            assert!((skate.offset - x).abs() < 1e-5);
            assert!((skate.velocity - v).abs() < 1e-5);
            if v == 0. {
                let p = pose(Frame {
                    moving: true,
                    travel: skate,
                    ..Frame::default()
                });
                assert!(p.feet.iter().all(|foot| (ICE_LEVEL - foot.y).abs() < 1e-5));
            }
        }
    }

    #[test]
    fn a_lap_stays_inside_the_rink_even_when_a_wave_or_toss_interrupts_the_hop() {
        let lap = motion::SCENE_DRIFT.as_secs_f32() / LAPS_PER_DRIFT;
        let rink = Space {
            origin: Point::default(),
            unit: gpui::px(1.),
            scale: 2.,
        };
        let mut lifted = [false; 2];
        let mut hopped = false;
        let mut greeted = false;
        for i in 0..=480 {
            let seconds = lap * i as f32 / 480.;
            let skate = skating(seconds);
            assert!(skate.offset.abs() <= 1. && skate.velocity.abs() <= 1.);
            for (greeting, celebration) in [(0., 0.), (0.6, 0.), (0.6, 0.49)] {
                let p = pose(Frame {
                    seconds,
                    travel: skate,
                    moving: true,
                    greeting,
                    celebration,
                    ..Frame::default()
                });
                let body = rink.torso(&p);
                let star = body.at(p.star);
                let margin = body.unit * 14.;
                for pos in [star.x, star.y] {
                    assert!(pos >= margin && pos <= gpui::px(100.) - margin);
                }
                // The first opaque row of the cap starts at y=6.
                assert!(body.at(p.head + point(0., 6.)).y >= Pixels::ZERO);
                for heart in p.hearts.into_iter().flatten() {
                    assert!(heart.left() >= 0. && heart.right() <= 100.);
                    assert!(heart.top() >= 0. && heart.bottom() <= 100.);
                }
                if celebration > 0. {
                    assert_eq!(p.hop, 0.);
                    assert_eq!(p.hearts, [None; 2]);
                }
                if greeting == 0. {
                    greeted |= p.hearts.iter().all(Option::is_some);
                    hopped |= p.feet.iter().all(|foot| foot.y < ICE_LEVEL - 6.);
                    for (index, foot) in p.feet.iter().enumerate() {
                        assert!(foot.y <= ICE_LEVEL);
                        lifted[index] |=
                            foot.y < ICE_LEVEL - 2. && p.feet[1 - index].y == ICE_LEVEL;
                    }
                }
            }
        }
        assert!(hopped && greeted && lifted == [true; 2]);
    }

    #[test]
    fn toss_returns_to_the_hand_without_leaving_the_slot() {
        let frame = Frame {
            moving: true,
            ..Frame::default()
        };
        let rest = pose(frame);
        assert_eq!(
            pose(Frame {
                celebration: 1.,
                ..frame
            }),
            rest
        );
        let apex = pose(Frame {
            celebration: 0.49,
            ..frame
        });
        assert!(apex.star.y < apex.left.tips[1].y);
        assert!(apex.sparkle > 0.9);
        // Entering the scene, finishing a turn and winding down the working
        // pose can overlap. Exercise both extremes of the pendulum's swing.
        for seconds in [0., 0.6, 1.8, 3., 4.2] {
            for i in 0..=100 {
                for engagement in [0., 0.5, 1.] {
                    let p = pose(Frame {
                        seconds,
                        engagement,
                        greeting: i as f32 / 100.,
                        celebration: i as f32 / 100.,
                        ..frame
                    });
                    assert!((14.0..=86.).contains(&p.star.x));
                    assert!((14.0..=86.).contains(&p.star.y));
                    assert!(p.head.y >= -2.);
                    for tip in p.left.tips.into_iter().chain(p.right.tips) {
                        assert!((1.25..=98.75).contains(&tip.x));
                        assert!((1.25..=98.75).contains(&tip.y));
                    }
                }
            }
        }
    }
}
