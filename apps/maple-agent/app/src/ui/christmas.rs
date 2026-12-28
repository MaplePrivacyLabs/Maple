//! A Maple Christmas. The sky, tree and hills are static exports from the
//! maple-christmas prototype. Only the falling squares need to repaint.
use std::time::Duration;

use gpui::{
    App, Bounds, Context, Div, IntoElement, ObjectFit, Pixels, Render, Window, canvas, div, fill,
    img, point, prelude::*, px, rgb, size,
};

use super::{
    i18n::tr,
    icons, motion,
    theme::{self, PaletteId},
    widgets,
};

pub fn active() -> bool {
    matches!(
        theme::active_palette_id(),
        PaletteId::Christmas | PaletteId::ChristmasLight
    )
}

pub fn tree(window: &Window) -> Option<Div> {
    let room = f32::from(window.viewport_size().height);
    let height = (room - 500.).min(room * 0.24).min(222.);
    (active() && height >= 64.).then(|| {
        div()
            .flex_none()
            .mb_3()
            .h(px(height))
            .w(px(height * 39. / 38.))
            .child(
                img(if theme::is_light() {
                    "materials/christmas-light-tree.png"
                } else {
                    "materials/christmas-tree.png"
                })
                .size_full()
                .object_fit(ObjectFit::Contain),
            )
    })
}

pub fn wordmark(height: Pixels, color: u32) -> Div {
    let width = icons::wordmark_width(height);
    div()
        .relative()
        .flex_none()
        .w(width)
        .h(height)
        .child(icons::wordmark(height, color))
        .when(active(), |mark| {
            mark.child(
                img("materials/snowcap.png")
                    .absolute()
                    .left_0()
                    .top(height * -0.22)
                    .w(width)
                    // The 400 × 60 overlay extends into the center of the M.
                    .h(width * 0.15),
            )
        })
}

/// A still, sparse dusting keeps the task list quiet during conversations.
pub fn sidebar_snow() -> impl IntoElement {
    let mut color = rgb(if theme::is_light() {
        0x72a4c3
    } else {
        0xe6f5ff
    });
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let width = f32::from(bounds.size.width);
            let height = f32::from(bounds.size.height);
            for i in 0..(width * height / 2850.) as usize {
                let x = ((i as f32 * 0.618_034).fract() * width / 5.).floor() * 5.;
                let y = ((i as f32 * 0.371_49).fract() * height / 5.).floor() * 5.;
                let side = px(1.5 + (i * 7 % 11) as f32 * 0.17);
                color.a = 0.08 + (i % 7) as f32 * 0.03;
                let origin = bounds.origin + point(px(x), px(y));
                window.paint_quad(fill(Bounds::new(origin, size(side, side)), color));
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

pub struct Scene {
    pub backdrop: Div,
    pub control: Option<motion::HoverBackground>,
}

// Scale both axes by the layer height. Start at the right so narrow panes
// keep the cabin, and repeat whole pixel grids to the left on wider screens.
fn tiles(bounds: Bounds<Pixels>, aspect: f32) -> impl Iterator<Item = Bounds<Pixels>> {
    let width = bounds.size.height * aspect;
    let count = if bounds.is_empty() {
        0
    } else {
        (bounds.size.width / width).ceil() as usize
    };
    (1..=count).map(move |i| {
        Bounds::new(
            point(bounds.right() - width * i as f32, bounds.top()),
            size(width, bounds.size.height),
        )
    })
}

fn tiled_layer(path: &'static str) -> impl IntoElement + Styled {
    canvas(
        move |_, window, cx| {
            window.use_asset::<gpui::ImgResourceLoader>(&gpui::Resource::Embedded(path.into()), cx)
        },
        move |bounds, image, window, _| {
            let Some(Ok(image)) = image else { return };
            let pixels = image.size(0);
            let aspect = u32::from(pixels.width) as f32 / u32::from(pixels.height) as f32;
            for tile in tiles(bounds, aspect) {
                if let Err(error) =
                    window.paint_image(bounds, tile, Default::default(), image.clone(), 0, false)
                {
                    log::warn!("Cannot paint {path}: {error}");
                    break;
                }
            }
        },
    )
    .absolute()
    .w_full()
}

pub fn scene(login: bool, window: &mut Window, cx: &mut App) -> Option<Scene> {
    if !active() {
        return None;
    }
    let light = theme::is_light();
    let (sky, hills) = if light {
        (
            "materials/christmas-light-sky.png",
            "materials/christmas-light-hills.png",
        )
    } else {
        (
            "materials/christmas-sky.png",
            "materials/christmas-hills.png",
        )
    };
    // Keep the snow's timer on its own view, so the composer and sidebar
    // do not subscribe to a stream of frame notifications.
    let paused = window.use_state(cx, |_, _| false);
    let still = *paused.read(cx);
    let snow = window.use_keyed_state(
        ("snowfall", usize::from(light) * 2 + usize::from(still)),
        cx,
        |_, cx| {
            cx.new(|_| Snow {
                light,
                login,
                still,
            })
        },
    );
    let backdrop = div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .child(tiled_layer(sky).inset_0().h_full())
        .child(
            snow.read(cx).clone().cached(
                gpui::StyleRefinement::default()
                    .absolute()
                    .inset_0()
                    .size_full(),
            ),
        )
        .child(
            tiled_layer(hills)
                .bottom_0()
                .left_0()
                .h(gpui::relative(if login { 0.34 } else { 0.25 }))
                .max_h(px(if login { 290. } else { 200. })),
        );
    let control = (!cx.reduce_motion()).then(|| {
        let (icon, label) = if still {
            ("snow-paused", tr("christmas-resume"))
        } else {
            ("snow", tr("christmas-pause"))
        };
        widgets::icon_button("toggle-snow", icon, label, px(17.), theme::text_muted())
            .debug_selector(|| if still { "resume-snow" } else { "pause-snow" }.to_string())
            // On login this sits over the drag strip. In chat the title bar
            // itself is the parent. Neither should see this press.
            .occlude()
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_key_down(|event, window, cx| {
                if event.keystroke.key == "space" {
                    cx.stop_propagation();
                } else if event.keystroke.key == "tab"
                    && event
                        .keystroke
                        .modifiers
                        .is_subset_of(&gpui::Modifiers::shift())
                {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev(cx);
                    } else {
                        window.focus_next(cx);
                    }
                    cx.stop_propagation();
                }
            })
            .on_click(move |_, _, cx| {
                paused.update(cx, |paused, cx| {
                    *paused = !*paused;
                    cx.notify();
                })
            })
    });
    Some(Scene { backdrop, control })
}

struct Snow {
    light: bool,
    login: bool,
    still: bool,
}

impl Render for Snow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Self {
            light,
            login,
            still,
        } = *self;
        let seconds = if still || motion::loops_paused(window, cx) {
            0.
        } else {
            motion::schedule_loop_frame(window, cx);
            motion::phase(Duration::from_secs(3600)) * 3600.
        };
        canvas(
            |_, _, _| (),
            move |bounds, _, window, _| {
                let width = f32::from(bounds.size.width);
                let height = f32::from(bounds.size.height);
                if width <= 0. || height <= 0. {
                    return;
                }
                let area = if login { 2000. } else { 4100. };
                let count = ((width * height / area).ceil() as usize).min(400);
                for index in 0..count {
                    let i = index as f32;
                    let phase = i * 13.17;
                    let x = (i * 0.618_034).fract() * width;
                    let y = (i * 0.371_49).fract() * height;
                    let speed = 12. + (index * 19 % 26) as f32;
                    let side = 1.5 + (index * 7 % 11) as f32 * 0.29;
                    let col = (x / 8.).floor() + ((seconds * 0.55 + phase).sin() * 1.8).round();
                    let row = (y + seconds * speed) % (height + 8.) / 8.;
                    let left = col * 8. + 4.;
                    // Leave a quiet area for the heading and composer.
                    let fade = if login {
                        0.9
                    } else {
                        let radius = (left / width - 0.5).hypot(row * 8. / height - 0.54);
                        0.68 * ((radius - 0.15) / 0.28).clamp(0., 1.)
                    };
                    let alpha = fade * (0.75 + 0.25 * (phase + seconds).cos());
                    let mut color = rgb(if light { 0x72a4c3 } else { 0xe6f5ff });
                    // Transfer light between adjacent grid squares.
                    for (offset, weight) in [(0., 1. - row.fract()), (8., row.fract())] {
                        color.a = alpha * weight;
                        if color.a < 0.01 {
                            continue;
                        }
                        let top = row.floor() * 8. + 4. + offset;
                        let origin =
                            bounds.origin + point(px(left - side / 2.), px(top - side / 2.));
                        window
                            .paint_quad(fill(Bounds::new(origin, size(px(side), px(side))), color));
                    }
                }
            },
        )
        .absolute()
        .inset_0()
        .size_full()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backdrop_crops_and_repeats_at_a_uniform_scale() {
        for (height, aspect) in [
            (200., 2048. / 400.),
            (290., 2048. / 400.),
            (820., 1024. / 820.),
        ] {
            for width in [380., 1024., 1615., 3840.] {
                let pane = Bounds::new(point(px(285.), px(73.)), size(px(width), px(height)));
                let mut edge = pane.right();
                for tile in tiles(pane, aspect) {
                    assert!((tile.right() - edge).abs() < px(0.001));
                    assert!(tile.right() > pane.left());
                    assert_eq!(tile.top(), pane.top());
                    assert_eq!(tile.size, size(px(height * aspect), px(height)));
                    edge = tile.left();
                }
                assert!(edge <= pane.left());
            }
        }
        assert_eq!(tiles(Bounds::default(), 1.).count(), 0);
    }
}
