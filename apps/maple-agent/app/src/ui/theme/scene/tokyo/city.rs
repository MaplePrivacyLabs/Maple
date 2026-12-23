//! The skyline is a stack of planes. The tower and moon retain their aspect
//! ratios, while towers on the horizon and the bridge span the available sky.
//! The same commuter line passes through the platform beside a conversation.
use gpui::{App, PathBuilder, Window, fill, linear_color_stop, linear_gradient, point, px, rgb};
use std::f32::consts::TAU;

use super::{Frame, Rect, artwork, dot, glow, motion, rain, rect};

const SKY: &[u8] = include_bytes!("skyline.svg");
const TOWER: &[u8] = include_bytes!("tower.svg");
const MOON: &[u8] = include_bytes!("moon.svg");
const EXPRESS: &[u8] = include_bytes!("express.svg");
const BRIDGE: &[u8] = include_bytes!("viaduct.svg");
const STREET: &[u8] = include_bytes!("alley.svg");
const STAND: &[u8] = include_bytes!("ramen.svg");
const MACHINES: &[u8] = include_bytes!("machines.svg");
const BIKE: &[u8] = include_bytes!("bicycle.svg");
const STORE: &[u8] = include_bytes!("records.svg");
const STATION: &[u8] = include_bytes!("platform.svg");
const GATES: &[u8] = include_bytes!("gates.svg");
const COFFEE: &[u8] = include_bytes!("kissaten.svg");
const LANTERN: &[u8] = include_bytes!("lantern.svg");

/// One rail in design coordinates. The lights ride with the cab, even
/// during a resize. At rest the train waits in the middle of the span.
fn train(b: Rect, f: Frame, u: f32, track: f32, window: &mut Window, cx: &mut App) -> f32 {
    let length = u * 438.;
    let phase = (f.seconds / motion::SCENE_DRIFT.as_secs_f32() * 1.5 + 0.46).fract();
    let left = b.left().as_f32() - length + (length + b.size.width.as_f32()) * phase;
    // GPUI rounds both edges to device pixels. Start on a whole pixel so
    // the carriage windows can't stretch and shrink by a pixel in transit.
    let scale = window.scale_factor();
    let left = (left * scale).round() / scale;
    let top = track - 38. * u;
    if artwork(EXPRESS, rect(left, top, length, 40. * u), window, cx) {
        glow(
            window,
            left + 411. * u,
            top + 29.5 * u,
            27. * u,
            0x7ce7ff,
            0.91,
        );
        glow(
            window,
            left + 4. * u,
            top + 29.5 * u,
            12. * u,
            0xff3a6f,
            0.66,
        );
    }
    left
}

/// Keep the train and moon at a readable scale even when a streaming
/// response uses up the last few inches of sky.
pub(super) fn conversation(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let mut city = b;
    let minimum = (b.size.width * 0.117).clamp(px(112.), px(152.));
    city.size.height = b.size.height.max(minimum);
    skyline(city, f, window, cx);
    if b.size.height < minimum + px(16.) {
        super::super::fade_horizon(b, px(16.), window);
    }
}

pub(super) fn skyline(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let w = b.size.width.as_f32();
    let h = b.size.height.as_f32().min(w * 0.37).min(352.);
    let x = b.left().as_f32();
    let y = b.top().as_f32();
    let scale = h / 216.;
    let area = rect(x, y, w, h);
    artwork(SKY, area, window, cx);
    let u = scale.min(w / 744.);
    let moon = rect(x + w * 0.715 - 86. * u, y + 3. * u, 172. * u, 118. * u);
    artwork(MOON, moon, window, cx);
    let tower = rect(
        x + w * 0.27 - 60. * u,
        y + h * 0.80 - 174. * u,
        120. * u,
        174. * u,
    );
    if artwork(TOWER, tower, window, cx) {
        let beacon = (TAU * f.seconds / motion::RUNNING_BREATH.as_secs_f32())
            .cos()
            .max(0.);
        glow(
            window,
            tower.center().x.as_f32(),
            tower.top().as_f32() + 8. * u,
            16. * u,
            0xfd2a55,
            0.9 * beacon,
        );
    }
    train(area, f, u, y + 169. * scale, window, cx);
    artwork(BRIDGE, area, window, cx);
}

fn kitchen(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    if !artwork(STAND, b, window, cx) {
        return;
    }
    let u = b.size.width.as_f32() / 300.;
    let left = b.left().as_f32();
    let top = b.top().as_f32();
    let pulse = (TAU * f.seconds / motion::RUNNING_SHINE.as_secs_f32()).sin();
    glow(
        window,
        left + 32. * u,
        top + 109. * u,
        35. * u,
        0xff5734,
        0.35 + 0.12 * pulse,
    );
    if u < 0.37 {
        return;
    }

    // Curl a little steam above the two pots, in counter coordinates.
    let clock = f.seconds / motion::RUNNING_BREATH.as_secs_f32();
    for (pan, offset) in [(83., 0.), (142., 0.42)] {
        for i in 0..3 {
            let age = (clock + offset + i as f32 / 3.).fract();
            let x = left + (pan + 4. * (TAU * (clock + age)).sin()) * u;
            let y = top + (124. - age * 31.) * u;
            let mut ribbon = PathBuilder::stroke(px(u * (1.1 + age * 2.4)));
            ribbon.move_to(point(px(x), px(y)));
            ribbon.curve_to(
                point(px(x), px(y - 7. * u)),
                point(px(x + 5. * u), px(y - 3. * u)),
            );
            ribbon.curve_to(
                point(px(x), px(y - 14. * u)),
                point(px(x - 5. * u), px(y - 10. * u)),
            );
            if let Ok(path) = ribbon.build() {
                window.paint_path(
                    path,
                    rgb(0xfff6dc).opacity((age * std::f32::consts::PI).sin() * 0.63),
                );
            }
        }
    }
}

fn curb(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    if !artwork(MACHINES, b, window, cx) {
        return;
    }
    let u = b.size.width.as_f32() / 232.;
    let x = b.left().as_f32();
    let y = b.top().as_f32();
    let phase = f.seconds / motion::RUNNING_SHINE.as_secs_f32();
    let selected = (phase * 4.) as usize % 8;
    let button = x + u * (131. + selected as f32 * 7.8);
    glow(window, button, y + 70. * u, 8. * u, 0xff688c, 0.83);
    dot(window, button, y + 70. * u, 1.3 * u, 0xff6e8e, 0.94);
    artwork(
        BIKE,
        rect(x - 12. * u, y + 119. * u, 119. * u, 83.5 * u),
        window,
        cx,
    );
}

pub(super) fn alley(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    artwork(STREET, b, window, cx);
    let (w, h) = (b.size.width.as_f32(), b.size.height.as_f32());
    let u = (h / 224.).min(w / 888.);
    let top = b.top().as_f32() + 0.86 * (h - 224. * u);
    kitchen(
        rect(b.left().as_f32(), top, 300. * u, 224. * u),
        f,
        window,
        cx,
    );
    curb(
        rect(b.right().as_f32() - 232. * u, top, 232. * u, 224. * u),
        f,
        window,
        cx,
    );
}

pub(super) fn foyer(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let (w, h) = (b.size.width.as_f32(), b.size.height.as_f32());
    let u = (h / 190.).min(w / 336.);
    let left = b.center().x.as_f32() - 168. * u;
    let top = b.bottom().as_f32() - 190. * u;
    let shop = rect(left, top, 336. * u, 190. * u);
    if !artwork(STORE, shop, window, cx) {
        return;
    }

    // Spin the marker on the label and a few glints in the grooves.
    let phase = f.seconds * TAU / motion::RUNNING_SHINE.as_secs_f32();
    for (r, offset, color, size) in [
        (8., 0., 0x6e1b60, 1.9),
        (23., 1.5, 0xe197ff, 1.4),
        (29., 1.3, 0x87ecff, 1.6),
        (29., 1.2, 0x87ecff, 1.2),
        (27., 4.1, 0xffcda2, 1.4),
    ] {
        let x = left + (95. + r * (phase + offset).cos()) * u;
        let y = top + (83. + r * (phase + offset).sin()) * u;
        dot(window, x, y, size * u, color, 0.93);
    }
    // A miniature spectrum display in the window of the record store.
    for column in 0..8 {
        let x = left + (158. + 5. * column as f32) * u;
        let beat = phase * 4. + column as f32 * 0.94;
        let level = 11. + 6. * beat.sin() + 3. * (beat * 0.5).cos();
        let bar = rect(x, top + (80. - level) * u, 3. * u, level * u);
        window.paint_quad(fill(bar, rgb(if column < 4 { 0x74ffff } else { 0xffb087 })));
    }
}

pub(super) fn platform(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let (w, h) = (b.size.width.as_f32(), b.size.height.as_f32());
    let x = b.left().as_f32();
    let y = b.top().as_f32();
    let u = (h / 190.).min(w / 300.) * 1.25;
    artwork(SKY, rect(x, y, w, h * 0.83), window, cx);
    let left = train(b, f, u, y + h * 0.592, window, cx);
    artwork(STATION, b, window, cx);

    // The strips of reflected light don't overlap. Batch their draw order
    // so GPUI does one bounds lookup even when the whole train is in view.
    window.paint_layer(|window| {
        for car in [42., 166., 290.] {
            for window_x in [0., 17., 51., 68.] {
                let lit = left + (car + window_x) * u;
                if lit <= x - 20. * u || lit >= x + w {
                    continue;
                }
                for (depth, dx, length) in [(0.76, 0., 13.), (0.79, 3., 8.), (0.86, -5., 16.)] {
                    let strip = rect(lit + dx * u, y + h * depth, length * u, 1.6 * u);
                    window.paint_quad(fill(strip, rgb(0xffc798).opacity(0.56)));
                }
            }
        }
    });

    // Keep the gates wholly inside the first third of the platform. The
    // station cat can range out beside them without its paws clipping.
    let scale = (h / 300.).min(w / 620.);
    let top = y + h - 224. * scale;
    if artwork(GATES, rect(x, top, 202. * scale, 224. * scale), window, cx) {
        // The hands stay just shy of midnight. Only the second hand sweeps.
        let angle = TAU * f.seconds / (motion::SCENE_DRIFT.as_secs_f32() * 2.5);
        let (cx, cy) = (x + 41. * scale, top + 31. * scale);
        let mut needle = PathBuilder::stroke(px(2.1 * scale));
        needle.move_to(point(px(cx), px(cy)));
        needle.line_to(point(
            px(cx + angle.sin() * 20. * scale),
            px(cy - angle.cos() * 20. * scale),
        ));
        if let Ok(path) = needle.build() {
            window.paint_path(path, rgb(0xf04166));
        }
        dot(window, cx, cy, scale * 2.7, 0x551343, 1.);
    }
    window.paint_quad(fill(
        rect(x + w * 0.80, y, w * 0.2, h),
        linear_gradient(
            90.,
            linear_color_stop(rgb(0x0a1022).opacity(0.), 0.),
            linear_color_stop(rgb(0x0a1022), 1.),
        ),
    ));
}

pub(super) fn panel(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let (w, h) = (b.size.width.as_f32(), b.size.height.as_f32());
    let x = b.left().as_f32();
    let y = b.top().as_f32();
    let skyline = rect(x - w * 0.59, y + h * 0.47, w * 2.85, h * 0.28);
    artwork(SKY, skyline, window, cx);
    artwork(
        TOWER,
        rect(x + w * 0.56, y + h * 0.65 - 183., 126., 183.),
        window,
        cx,
    );
    window.paint_quad(fill(
        b,
        linear_gradient(
            176.,
            linear_color_stop(rgb(0x11132b).opacity(0.7), 0.),
            linear_color_stop(rgb(0x240a36).opacity(0.32), 1.),
        ),
    ));
    rain::glass(b, f, window, rain::Plane::Panel);
    // The traffic-light cluster and header shortcuts end before x=145.
    if w >= 265. {
        lantern(x + w - 35., y - 3., 44., f, window, cx);
        lantern(x + w - 77., y - 9., 35., f, window, cx);
        lantern(x + w - 111., y - 9., 24., f, window, cx);
    }
}

pub(super) fn lantern(x: f32, y: f32, width: f32, f: Frame, window: &mut Window, cx: &mut App) {
    let phase = f.seconds / motion::RUNNING_SHINE.as_secs_f32() * TAU + x * 0.07;
    let dx = phase.sin() * width * 0.04;
    let d = width * 82. / 56.;
    let length = width * 0.26;
    let mut string = PathBuilder::stroke(px(1.2));
    string.move_to(point(px(x), px(y)));
    string.line_to(point(px(x + dx), px(y + length + d * 0.1)));
    if let Ok(path) = string.build() {
        window.paint_path(path, rgb(0xc85879));
    }
    glow(
        window,
        x + dx,
        y + length + d * 0.5,
        width * 0.91,
        0xff3162,
        0.5 + phase.cos() * 0.1,
    );
    artwork(
        LANTERN,
        rect(x + dx - width * 0.5, y + length, width, d),
        window,
        cx,
    );
}

pub(super) fn left_margin(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let w = b.size.width.as_f32();
    if w > 35. {
        let size = (w * 0.64).min(66.);
        lantern(
            b.left().as_f32() + w * 0.47,
            b.top().as_f32(),
            size,
            f,
            window,
            cx,
        );
    }
    rain::left(b, f, window, cx);
}

pub(super) fn right_margin(b: Rect, f: Frame, window: &mut Window, cx: &mut App) {
    let w = b.size.width.as_f32();
    if w >= 33. {
        let size = (w - 6.).min(108.);
        let sign = rect(
            b.right().as_f32() - size,
            b.top().as_f32(),
            size,
            size * 242. / 102.,
        );
        artwork(COFFEE, sign, window, cx);
        let shop = (w / 252.).min(0.88);
        if b.size.height.as_f32() > sign.size.height.as_f32() + shop * 244. {
            curb(
                rect(
                    b.right().as_f32() - 232. * shop,
                    b.bottom().as_f32() - 224. * shop,
                    232. * shop,
                    224. * shop,
                ),
                f,
                window,
                cx,
            );
        }
    }
    rain::right(b, f, window, cx);
}

#[cfg(test)]
mod tests {
    use super::super::super::assert_artwork;
    use super::*;

    #[gpui::test]
    fn city_layers_are_transparent_at_their_design_size(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for (image, w, h) in [
            (SKY, 960, 216),
            (MOON, 172, 118),
            (TOWER, 120, 174),
            (BRIDGE, 960, 216),
            (EXPRESS, 438, 40),
            (STREET, 900, 224),
            (STAND, 300, 224),
            (MACHINES, 232, 224),
            (BIKE, 134, 94),
            (STATION, 420, 190),
            (GATES, 202, 224),
            (COFFEE, 102, 242),
            (LANTERN, 56, 82),
            (STORE, 336, 190),
        ] {
            assert_artwork(&renderer, image, w, h);
        }
    }
}
