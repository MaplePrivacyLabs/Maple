//! Chrome follows the two lines of the city railway.

use gpui::{App, PathBuilder, Window, fill, point, px, rgb};

use super::super::controls::{Button, Controls, Corner, Finish, Rim, gradient};
use super::{Frame, Rect, artwork, city, dot, glow, motion, rect};

pub(super) const CONTROLS: Controls = Controls {
    new_task: Some(Button {
        base: 0x333574,
        hover: 0x494597,
        border: 0x8b8aff,
        paint: bullet,
    }),
    selected_task: Some(lantern),
    composer: Some(Rim {
        height: 5.,
        welcome: true,
        paint: line,
    }),
    message: Some((
        Finish {
            stops: [0x10213f, 0x331b49],
            angle: 112.,
            border: 0x946acc,
        },
        Corner {
            sheet: include_bytes!("ticket.svg"),
            tile: [0., 0., 130., 26.],
        },
    )),
    code_header: Some((
        Finish {
            stops: [0x0f2a41, 0x251c44],
            angle: 112.,
            border: 0x4b4b8b,
        },
        route,
    )),
};

fn bullet(b: Rect, window: &mut Window, cx: &mut App) {
    let u = (b.size.height / px(40.))
        .min(b.size.width / px(152.))
        .min(0.90);
    if u < 0.48 {
        return;
    }
    let train = rect(
        b.right().as_f32() - 148. * u,
        b.center().y.as_f32() - 16. * u,
        148. * u,
        32. * u,
    );
    artwork(include_bytes!("bullet.svg"), train, window, cx);
}

fn lantern(b: Rect, window: &mut Window, cx: &mut App) {
    let d = 16.0_f32.min(b.size.height.as_f32() * 0.52);
    let center = b.center();
    let x = center.x.as_f32();
    let y = center.y.as_f32();
    glow(window, x, y, d * 0.8, 0xff4a94, 0.57);
    artwork(
        include_bytes!("lantern.svg"),
        rect(x - d * 0.5, y - d * 0.73, d, d * 1.46),
        window,
        cx,
    );
}

fn line(b: Rect, window: &mut Window, _: &mut App) {
    let w = b.size.width.as_f32();
    if w < 190. {
        return;
    }
    let y = b.top().as_f32() + 1.;
    let left = b.left().as_f32() + 32.;
    window.paint_quad(fill(
        rect(left, y - 0.7, w - 64., 1.4),
        gradient(112., [0x62e5f9, 0xff58ae]),
    ));
    for (offset, color) in [
        (48., 0x70f7ff),
        (88., 0x76d7fc),
        (w * 0.5, 0xd698ff),
        (w - 48., 0xff66a2),
    ] {
        let x = b.left().as_f32() + offset;
        dot(window, x, y, 3.4, color, 1.);
        dot(window, x, y, 1.7, 0x171634, 1.);
    }
}
fn route(b: Rect, window: &mut Window, cx: &mut App) {
    let u = (b.size.height / px(28.))
        .min(b.size.width / px(196.))
        .min(1.);
    if u < 0.48 {
        return;
    }
    let center = b.center();
    let rail = rect(
        center.x.as_f32() - 149. * u,
        center.y.as_f32() - 14. * u,
        298. * u,
        28. * u,
    );
    artwork(include_bytes!("route.svg"), rail, window, cx);
}

pub(super) fn trim(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let (w, h) = (b.size.width.as_f32(), b.size.height.as_f32());
    let (x, y) = (b.left().as_f32(), b.top().as_f32());
    let spans = (w / 224.).round().clamp(1., 10.) as usize;
    let width = w / spans as f32;
    let mut wire = PathBuilder::stroke(px(1.3));
    wire.move_to(point(px(x), px(y)));
    for i in 0..spans {
        let start = x + i as f32 * width;
        wire.curve_to(
            point(px(start + width), px(y)),
            point(px(start + width * 0.5), px(y + h * 0.45)),
        );
    }
    if let Ok(path) = wire.build() {
        window.paint_path(path, rgb(0x925ca0).opacity(0.81));
    }
    let phase = f.seconds / motion::SCENE_DRIFT.as_secs_f32();
    let d = (h * 0.45).min(19.);
    for i in 0..spans {
        let start = x + i as f32 * width;
        let arc = |t: f32| y + h * 0.9 * t * (1. - t);
        // The pulse of light rides the same quadratic curve as the lamps.
        for (t, color) in [(0.15, 0x66dfff), (0.62, 0xff7aba), (0.83, 0x96faff)] {
            let brightness = (phase * 20. + i as f32 + t * 13.).sin();
            let x = start + width * t;
            let y = arc(t);
            glow(window, x, y, 5., color, 0.32 + 0.11 * brightness);
            dot(window, x, y, 1.65, color, 0.76 + 0.2 * brightness);
        }
        for (t, size) in [(0.31, d), (0.43, d * 0.72)] {
            city::lantern(start + t * width, arc(t), size, f, window, cx);
        }
    }
}

#[cfg(test)]
#[gpui::test]
fn ticket_and_rail_rasterize(cx: &mut gpui::TestAppContext) {
    use super::super::assert_artwork;
    let renderer = cx.update(|cx| cx.svg_renderer());
    let ticket = include_bytes!("ticket.svg");
    assert_artwork(&renderer, ticket, 130, 26);
    assert_artwork(&renderer, include_bytes!("bullet.svg"), 148, 32);
    assert_artwork(&renderer, include_bytes!("route.svg"), 298, 28);
    // Leave another 6pt of room next to the last letter.
    let svg = renderer.parse_svg(ticket).unwrap();
    let image = renderer.render_parsed(&svg, 1.).unwrap();
    for row in image
        .as_bytes(0)
        .unwrap()
        .as_chunks::<{ 130 * 2 * 4 }>()
        .0
        .iter()
        .skip(12)
    {
        assert!(
            row[..124 * 2 * 4]
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| p[3] == 0)
        );
    }
}
