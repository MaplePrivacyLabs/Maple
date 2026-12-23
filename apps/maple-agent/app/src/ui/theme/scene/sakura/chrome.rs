//! Lacquer and gold thread. A folded crane marks a new task and a fan
//! occupies the spare room between the language and Copy.

use gpui::{App, Window, px};

use super::super::controls::{Button, Controls, Corner, Finish, Rim};
use super::{Frame, Rect, Sheet, rect, sky};

const LACQUER: &[u8] = include_bytes!("lacquer.svg");

pub(super) const CONTROLS: Controls = Controls {
    new_task: Some(Button {
        base: 0xffd5d9,
        hover: 0xffc6cf,
        border: 0xbf6d72,
        paint: crane,
    }),
    selected_task: Some(lantern),
    composer: Some(Rim {
        height: 16.,
        welcome: true,
        paint: cords,
    }),
    message: Some((
        Finish {
            stops: [0xfff2ec, 0xf9e2e9],
            angle: 108.,
            border: 0xd78e96,
        },
        Corner {
            sheet: LACQUER,
            tile: [0., 112., 132., 26.],
        },
    )),
    code_header: Some((
        Finish {
            stops: [0xfcecee, 0xfff4ed],
            angle: 108.,
            border: 0xe5bdbe,
        },
        fan,
    )),
};

fn crane(b: Rect, window: &mut Window, cx: &mut App) {
    let u = (b.size.height / px(36.)).min(1.);
    if u >= 0.44
        && b.size.width >= px(50.) * u
        && let Some(s) = Sheet::load(LACQUER, window, cx)
    {
        let r = rect(
            b.right().as_f32() - 148. * u,
            b.center().y.as_f32() - 18. * u,
            148. * u,
            36. * u,
        );
        s.draw([0., 0., 148., 36.], r, window);
    }
}
fn lantern(b: Rect, window: &mut Window, cx: &mut App) {
    let h = b.size.height.as_f32();
    let w = (h * 0.47).min(22.);
    sky::pendant(
        [
            b.center().x.as_f32(),
            b.top().as_f32(),
            h * 0.5 - w * 0.68,
            w,
        ],
        false,
        0.,
        window,
        cx,
    );
}
fn cords(b: Rect, window: &mut Window, cx: &mut App) {
    let u = (b.size.width / px(700.)).min(1.);
    if u < 0.32 {
        return;
    }
    if let Some(sheet) = Sheet::load(LACQUER, window, cx) {
        // The knots sit over the border, with at most 10pt inside the tray.
        let y = b.top().as_f32() - 13. * u;
        for (row, x) in [
            (40., b.left().as_f32()),
            (76., b.right().as_f32() - 344. * u),
        ] {
            sheet.draw([0., row, 344., 32.], rect(x, y, 344. * u, 32. * u), window);
        }
    }
}

fn fan(b: Rect, window: &mut Window, cx: &mut App) {
    let u = (b.size.height / px(32.))
        .min(b.size.width / px(144.))
        .min(1.);
    if u >= 0.45
        && let Some(s) = Sheet::load(LACQUER, window, cx)
    {
        let c = b.center();
        s.draw(
            [0., 140., 320., 32.],
            rect(
                c.x.as_f32() - 160. * u,
                c.y.as_f32() - 16. * u,
                320. * u,
                32. * u,
            ),
            window,
        );
    }
}

pub(super) fn trim(b: Rect, _: Frame, window: &mut Window, cx: &mut App) {
    let width = b.size.width.as_f32();
    let u = (b.size.height / px(36.)).min((width / 350.).min(1.));
    if let Some(s) = Sheet::load(LACQUER, window, cx) {
        let center = b.center();
        s.draw(
            [0., 176., 344., 36.],
            rect(
                center.x.as_f32() - 172. * u,
                center.y.as_f32() - 18. * u,
                344. * u,
                36. * u,
            ),
            window,
        );
    }
}

#[cfg(test)]
#[gpui::test]
fn the_lacquer_sheet_rasterizes(cx: &mut gpui::TestAppContext) {
    let renderer = cx.update(|cx| cx.svg_renderer());
    super::super::assert_artwork(&renderer, LACQUER, 344, 212);
}
