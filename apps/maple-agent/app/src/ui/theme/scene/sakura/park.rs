//! A fan of gold paper above a pond in the task list. The cedar deck
//! extends just far enough for the dancer when a chat is open.
use super::{Frame, Rect, Sheet, artwork, fox, motion, petals, rect, shore, sky};
use gpui::{App, Window};
use std::f32::consts::TAU;

const POND: &[u8] = include_bytes!("pond.svg");
const PARASOL: &[u8] = include_bytes!("parasol.svg");

pub(super) fn pond(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    artwork(POND, b, window, cx);
    let w = b.size.width.as_f32();
    let h = b.size.height.as_f32();
    if w >= 202. && h >= 110. {
        let pool = rect(
            b.left().as_f32() + w * 0.195,
            b.top().as_f32() + h * 0.64,
            w * 0.217,
            h * 0.125,
        );
        shore::koi(pool, f, window, cx);
    }
    let u = (w / 462.).min(h / 214.);
    let sunshade = rect(
        b.left().as_f32() + 0.21 * w - 144. * u,
        b.top().as_f32() + h * 0.9 - 204. * u,
        220. * u,
        204. * u,
    );
    artwork(PARASOL, sunshade, window, cx);
}

pub(super) fn drift(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    petals::drift::<452>(b, f, 48., window, cx);
}

pub(super) fn panel(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let w = b.size.width.as_f32();
    let h = b.size.height.as_f32();
    let mut air = b;
    air.origin.y += gpui::px(75.);
    air.size.height = gpui::px((h - 131.).max(0.));
    if h >= 164. {
        let silk = (h * 0.29).min(w * 0.76).min(249.);
        artwork(
            include_bytes!("brocade.svg"),
            rect(
                b.left().as_f32(),
                b.top().as_f32() + 0.69 * h - 0.55 * silk,
                w,
                silk,
            ),
            window,
            cx,
        );
        petals::drift::<610>(air, f, 53., window, cx);
    }
    // Only use the corner to the right of the window controls and wordmark.
    let span = (w - 148.).min(176.);
    if span < 38. {
        return;
    }
    let u = span / 152.;
    let x = b.right().as_f32() - span;
    let top = b.top().as_f32();
    if span >= 82. {
        let wind = f.seconds / motion::SCENE_DRIFT.as_secs_f32() * TAU + 0.41;
        sky::pendant(
            [x + 45. * u, top, 19. * u, 24. * u],
            false,
            wind,
            window,
            cx,
        );
        sky::pendant([x + 87. * u, top, 28. * u, 18. * u], true, wind, window, cx);
    }
    if let Some(branch) = Sheet::load(sky::BRANCHES, window, cx) {
        branch.draw(
            [0., 232., 464., 188.],
            rect(x, top - 2., span + 2., 61. * u),
            window,
        );
    }
}

pub(super) fn edge<const RIGHT: bool>(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let w = b.size.width.as_f32();
    let h = b.size.height.as_f32();
    let right = b.right().as_f32();
    let left = b.left().as_f32();
    let top = b.top().as_f32();
    let phase = if RIGHT { 0.67 } else { 0.1 };
    let wind = f.seconds / motion::SCENE_DRIFT.as_secs_f32() * TAU + phase;
    let u = (w / 102.).min(h / 415.).min(1.4);
    if u > 0.25
        && let Some(branch) = Sheet::load(sky::BRANCHES, window, cx)
    {
        let x = if RIGHT {
            right - 39. * u
        } else {
            left + 39. * u
        };
        let d = if RIGHT { -1. } else { 1. };
        let drop = if RIGHT { 119. } else { 85. };
        sky::pendant([x, top, drop * u, 50. * u], false, wind, window, cx);
        sky::pendant(
            [x + d * 42. * u, top, (drop - 36.) * u, 25. * u],
            true,
            wind,
            window,
            cx,
        );
        let reach = w.min(168.);
        let sway = (wind * 2.).sin() * 1.5;
        let bottom = b.bottom().as_f32();
        if RIGHT {
            branch.draw(
                [232., 424., 232., 112.],
                rect(right - reach, top - 2., reach + 3., (56. - sway) * u),
                window,
            );
            let cushion = (w / 270.).min(0.64).min(h / 640.);
            branch.draw(
                [194., 540., 270., 116.],
                rect(
                    right - 270. * cushion,
                    bottom - 116. * cushion,
                    270. * cushion,
                    116. * cushion,
                ),
                window,
            );
            if cushion >= 0.19 {
                let unit = cushion * 1.23;
                let feet = bottom - 76. * cushion;
                fox::paint(
                    rect(
                        right - 228. * cushion,
                        feet - 145. * unit,
                        180. * unit,
                        156. * unit,
                    ),
                    f,
                    window,
                    cx,
                );
            }
        } else {
            branch.draw(
                [0., 424., 224., 112.],
                rect(left - 3., top - 2., reach + 3., (56. + sway) * u),
                window,
            );
            // The deck extends into the left margin and ends above Settings.
            let foot = (w / 190.).min(52. / 116.);
            branch.draw(
                [0., 540., 190., 116.],
                rect(left, bottom - 116. * foot, 190. * foot, 116. * foot),
                window,
            );
        }
    }
    petals::side::<RIGHT>(b, f, window, cx);
}

pub(super) fn corner(b: Rect, _: Frame, window: &mut Window, cx: &mut App) {
    let w = b.size.width.as_f32();
    let h = b.size.height.as_f32();
    let u = (w / 324.).min(h / 248.);
    if let Some(garden) = Sheet::load(include_bytes!("garden.svg"), window, cx) {
        garden.draw(
            [0., 0., 324., 248.],
            rect(
                b.right().as_f32() - 324. * u,
                b.bottom().as_f32() - 248. * u,
                324. * u,
                248. * u,
            ),
            window,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::assert_artwork;
    use super::*;

    #[gpui::test]
    fn deck_and_fox_render_with_transparent_edges(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for (bytes, width, height) in [
            (POND, 420, 208),
            (PARASOL, 220, 204),
            (include_bytes!("fox.svg"), 232, 206),
            (include_bytes!("brocade.svg"), 300, 228),
        ] {
            assert_artwork(&renderer, bytes, width, height);
        }
        let image = renderer
            .render_parsed(&renderer.parse_svg(POND).unwrap(), 1.)
            .unwrap();
        let pixels = image.as_bytes(0).unwrap().as_chunks::<4>().0;
        assert!(
            pixels
                .as_chunks::<840>()
                .0
                .iter()
                .all(|row| row[839][3] == 0)
        );
    }
}
