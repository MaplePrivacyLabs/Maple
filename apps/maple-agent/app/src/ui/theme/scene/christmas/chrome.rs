//! Enamel, gilt stars and a snowcap on the rim of each message.

use gpui::{App, Window, px, rgb};

use super::super::{
    Rect, artwork,
    controls::{Button, Controls, Corner, Finish, Rim},
    rect,
};

const SNOWCAP: &[u8] = include_bytes!("snowcap.svg");
const WINTER_STAR: &[u8] = include_bytes!("winter-star.svg");

pub(super) const CONTROLS: Controls = Controls {
    new_task: Some(Button {
        base: 0x762f40,
        hover: 0x934058,
        border: 0xbb8b59,
        paint: airmail,
    }),
    selected_task: Some(marker),
    composer: Some(Rim {
        height: 16.,
        welcome: false,
        paint: frost,
    }),
    message: Some((
        Finish {
            stops: [0x0d332c, 0x202438],
            angle: 108.,
            border: 0xa28b58,
        },
        Corner {
            sheet: SNOWCAP,
            tile: [0., 0., 132., 26.],
        },
    )),
    code_header: Some((
        Finish {
            stops: [0x123332, 0x16283a],
            angle: 108.,
            border: 0x546356,
        },
        winter_star,
    )),
};

fn airmail(bounds: Rect, window: &mut Window, cx: &mut App) {
    let scale = (bounds.size.height / px(34.)).min(1.);
    if scale < 0.45 || bounds.size.width < px(46.) * scale {
        return;
    }
    let x = bounds.right().as_f32() - 122. * scale;
    let y = bounds.center().y.as_f32() - 17. * scale;
    artwork(
        include_bytes!("airmail.svg"),
        rect(x, y, 122. * scale, 34. * scale),
        window,
        cx,
    );
    artwork(
        include_bytes!("envelope.svg"),
        rect(x + 80. * scale, y + 7. * scale, 28. * scale, 20. * scale),
        window,
        cx,
    );
}

fn marker(bounds: Rect, window: &mut Window, cx: &mut App) {
    let center = bounds.center();
    let x = center.x.as_f32();
    let y = center.y.as_f32();
    let height = bounds.size.height.as_f32();
    let d = 18.0_f32.min(height * 0.63);
    let stem = (height * 0.5 - d * 0.5).max(0.);
    if stem > 1. {
        window.paint_quad(gpui::fill(
            rect(x - 0.5, y - 0.5 * height, 1., stem + 1.),
            rgb(0xe4c271).opacity(0.8),
        ));
    }
    super::glow(window, x, y, 13., 0xffc24b, 0.38);
    artwork(
        include_bytes!("gold.svg"),
        rect(x - d * 0.5, y - d * 0.6, d, d * 1.2),
        window,
        cx,
    );
}
fn frost(bounds: Rect, window: &mut Window, cx: &mut App) {
    // Use the clear strip above the tray's controls. A narrower editor
    // shortens the two banks but keeps their curved ends on the rim.
    let width = bounds.size.width.as_f32();
    if width < 228. {
        return;
    }
    let Some(ice) = super::super::asset(include_bytes!("frost.svg"), window, cx) else {
        return;
    };
    let top = bounds.top().as_f32() - 6.;
    for (row, x, clip_x, w) in [
        (
            0.,
            bounds.left().as_f32(),
            bounds.left().as_f32(),
            (width * 0.4).min(132.),
        ),
        (
            24.,
            bounds.right().as_f32() - 264.,
            bounds.right().as_f32() - (width * 0.57).min(264.),
            (width * 0.57).min(264.),
        ),
    ] {
        let _ = window.paint_image(
            rect(clip_x, top, w, 22.),
            rect(x, top - row, 264., 46.),
            Default::default(),
            ice.clone(),
            0,
            false,
        );
    }
}

fn winter_star(bounds: Rect, window: &mut Window, cx: &mut App) {
    let scale = (bounds.size.height / px(26.)).min(1.);
    if scale < 0.5 || bounds.size.width < px(112.) * scale {
        return;
    }
    // A narrow code block crops the tapering threads, never the holly.
    let center = bounds.center();
    let ornament = rect(
        center.x.as_f32() - 148. * scale,
        center.y.as_f32() - 13. * scale,
        296. * scale,
        26. * scale,
    );
    artwork(WINTER_STAR, ornament, window, cx);
}

#[cfg(test)]
#[gpui::test]
fn ornaments_rasterize(cx: &mut gpui::TestAppContext) {
    use super::super::assert_artwork;
    let renderer = cx.update(|cx| cx.svg_renderer());
    assert_artwork(&renderer, WINTER_STAR, 296, 26);
    assert_artwork(&renderer, include_bytes!("airmail.svg"), 122, 34);
    assert_artwork(&renderer, include_bytes!("frost.svg"), 264, 46);
    assert_artwork(&renderer, SNOWCAP, 132, 26);
}
