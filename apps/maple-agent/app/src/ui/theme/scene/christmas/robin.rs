//! A winter redbreast balancing on the bend of the candy cane. All poses
//! share a single sprite sheet and the conversation's existing scene clock.
use std::f32::consts::TAU;

use gpui::{App, Window};

use super::super::{Frame, Rect, asset, glow, rect};
use super::greenery;
use crate::ui::motion;

const SHEET: &[u8] = include_bytes!("robin.svg");

#[derive(Debug, Default, PartialEq)]
struct Pose {
    lift: f32,
    body: f32,
    head: f32,
    wing: usize,
    blink: bool,
    bill: f32,
    notes: [f32; 2],
}

fn arc(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    4. * t * (1. - t)
}

fn pose(frame: Frame) -> Pose {
    if !frame.moving {
        return Pose::default();
    }
    let breath = frame.seconds / motion::RUNNING_BREATH.as_secs_f32();
    let cycle = (frame.seconds / motion::SCENE_DRIFT.as_secs_f32()).fract();

    // Two calls. The bill opens first, then each note lifts off its tip.
    // Answer a successful toss as the star comes down. Use seconds so
    // neither the chirps nor the spacing of the two notes depend on FPS.
    let response = frame.celebration * motion::COMPANION_CELEBRATION.as_secs_f32();
    let song = if response > 0. {
        response - 1.10
    } else {
        ((cycle * 2.).fract() - 0.135) * motion::SCENE_DRIFT.as_secs_f32() * 0.5
    };
    let calls = [song, song - 0.36];
    let bill = arc(calls[0] / 0.23).max(arc(calls[1] / 0.25));
    let notes = calls.map(|age| ((age - 0.04) / 0.85).clamp(0., 1.));

    // Crouch, spring off the cane and soften the landing. Two wing beats
    // bracket the ballistic part so the bird is folded again at rest.
    let spring = if response > 0. {
        (response - 0.08) / motion::SCENE_DRIFT.as_secs_f32()
    } else {
        cycle - 0.368
    };
    let crouch = 4. * arc(spring / 0.009) + 3. * arc((spring - 0.035) / 0.01);
    let flight = arc((spring - 0.009) / 0.026);
    let flutter = ((spring / 0.044).clamp(0., 1.) * TAU).sin().abs();
    let bob = (breath * TAU).sin();
    let body = crouch + bob - bill;
    Pose {
        lift: flight * 23.,
        body,
        head: body + 0.85 * bob - 2.3 * bill,
        wing: (2. * flutter).round() as usize,
        blink: ((breath * 0.5).fract() - 0.55).abs() < 0.017 || arc(calls[1] / 0.25) > 0.4,
        bill,
        notes,
    }
}

fn perch(bounds: Rect) -> Option<(f32, f32, f32)> {
    let (spray, x, y) = greenery::perch(bounds);
    let width = spray.size.width.as_f32();
    let unit = (width * 0.86).min(86.) / 128.;
    // Leave room for the rising notes and the pendants above.
    if width < 56. || y - 164. * unit < bounds.top().as_f32() + 144. {
        return None;
    }
    Some((x - 54.5 * unit, y - 109. * unit, unit))
}

pub(super) fn paint(bounds: Rect, frame: Frame, window: &mut Window, cx: &mut App) {
    let Some((x, y, unit)) = perch(bounds) else {
        return;
    };
    let flight = rect(x - 14. * unit, y - 50. * unit, 142. * unit, 168. * unit);
    if flight.intersect(&window.content_mask().bounds).is_empty() {
        return;
    }
    let Some(sheet) = asset(SHEET, window, cx) else {
        return;
    };
    let pose = pose(frame);
    let scale = window.scale_factor();
    let snap = |v: f32| (v * scale).round() / scale;
    let y = snap(y - pose.lift * unit);
    let body = y + snap(pose.body * unit);
    let head = y + snap(pose.head * unit);
    // Snap each moving group together. The eye and bill stay locked to
    // the head even when the bob crosses a device pixel boundary.
    let draw = |window: &mut Window,
                [u, v, w, h]: [f32; 4],
                base: f32,
                [left, top]: [f32; 2],
                sx: f32,
                sy: f32| {
        let left = snap(x + unit * left);
        let top = base + snap(unit * top);
        let width = snap(unit * w * sx);
        let height = snap(unit * h * sy);
        let crop = rect(left, top, width, height);
        let sx = width / w;
        let sy = height / h;
        let full = rect(left - u * sx, top - v * sy, 252. * sx, 156. * sy);
        let _ = window.paint_image(crop, full, Default::default(), sheet.clone(), 0, false);
    };

    draw(window, [196., 68., 48., 28.], y, [32., 90.], 1., 1.); // Feet
    draw(window, [0., 0., 128., 66.], body, [0., 38.], 1., 1.);
    let (wing, origin) = [
        ([132., 0., 63., 52.], [54., 43.]),
        ([132., 56., 64., 52.], [56., 33.]),
        ([196., 0., 56., 64.], [64., 12.]),
    ][pose.wing];
    draw(window, wing, body, origin, 1., 1.);
    let gape = 0.24 + 0.76 * pose.bill;
    draw(
        window,
        [196., 128., 24., 16.],
        head,
        [0., 41.5 - 2. * gape],
        1.,
        gape,
    );
    draw(window, [0., 68., 116., 80.], head, [0., 0.], 1., 1.);
    let eye = if pose.blink { 222. } else { 196. };
    draw(window, [eye, 100., 24., 24.], head, [22., 20.], 1., 1.);

    for t in pose.notes {
        let shine = arc(t);
        if shine < 0.08 {
            continue;
        }
        let size = 0.84 * shine.sqrt();
        let left = 4. - 7. * (t * TAU).sin();
        let top = 32. - 65. * t;
        glow(
            window,
            x + unit * left,
            y + unit * top,
            unit * 17.,
            0xffda7a,
            shine * 0.48,
        );
        draw(
            window,
            [224., 126., 24., 28.],
            y,
            [left - 12. * size, top - 14. * size],
            size,
            size,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn the_robin_and_all_its_poses_share_one_raster(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        super::super::super::assert_artwork(&renderer, SHEET, 252, 156);
    }

    #[test]
    fn the_bird_fits_beside_the_composer_or_stays_home() {
        assert!(perch(rect(0., 0., 55., 800.)).is_none());
        assert!(perch(rect(0., 0., 120., 200.)).is_none());
        for w in [56., 74., 80., 96., 160., 300.] {
            let (x, y, unit) = perch(rect(22., 54., w, 620.)).unwrap();
            assert!(x > 22. && x + 128. * unit <= 22. + w);
            assert!(y > 54. && y + 116. * unit < 674.);
        }
    }

    #[test]
    fn the_bird_hops_then_answers_a_successful_toss() {
        let at = |p| {
            pose(Frame {
                moving: true,
                celebration: p,
                ..Frame::default()
            })
        };
        assert!(at(0.27).lift > 0.);
        let song = at(0.70);
        assert_eq!(song.lift, 0.);
        assert!(song.notes.iter().all(|&n| (0.01..1.).contains(&n)));
        assert_eq!(at(1.).notes, [1., 1.]);
    }

    #[test]
    fn the_bird_rests_when_paused_and_lands_between_songs() {
        let mut sings = false;
        let mut hops = false;
        for tick in 0..=600 {
            let seconds = motion::SCENE_DRIFT.as_secs_f32() * tick as f32 / 600.;
            let frame = Frame {
                seconds,
                ..Frame::default()
            };
            assert_eq!(pose(frame), Pose::default());
            let p = pose(Frame {
                moving: true,
                ..frame
            });
            assert!(p.wing <= 2);
            if p.bill > 0. {
                sings = true;
                assert_eq!(p.lift, 0.);
            }
            hops |= p.lift > 0.;
        }
        assert!(sings && hops);
    }
}
