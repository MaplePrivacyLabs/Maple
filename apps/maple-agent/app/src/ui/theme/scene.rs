//! Decorative layers for a resolved theme. The host grants specific pieces of
//! empty space. A recipe chooses what to paint there, in order. No layer owns
//! layout, input, user data, a timer, or a way to fetch external assets.

mod christmas;
mod controls;
mod sakura;
mod snowman;
mod sprites;
mod tokyo;
mod village;

use std::{
    cell::Cell,
    hash::{Hash, Hasher},
    rc::Rc,
    sync::Arc,
    time::Instant,
};

use gpui::{
    App, Asset, Bounds, BoxShadow, ContentMask, Corners, IntoElement, Pixels, RenderImage, Styled,
    Window, canvas, fill, point, px, rgb, size,
};

use crate::ui::motion;

pub(super) use christmas::WINTER_VILLAGE;
pub(super) use sakura::SAKURA;
pub(super) use tokyo::TOKYO;

/// Use the owning GPUI app's resolved theme. A secondary app or an isolated
/// test window must never inherit a clock from another app's palette.
pub(crate) fn selected(cx: &App) -> Option<&'static Scene> {
    cx.try_global::<super::GlobalTheme>()?.active.scene()
}

/// Use the selected scene for geometry throughout a transition. Start drawing
/// only on the settled colors so that scene paint never overlaps outgoing metal.
pub(crate) fn active(cx: &App) -> Option<&'static Scene> {
    selected(cx).filter(|_| super::FADE.with_borrow(Option::is_none))
}

/// Even under System, the resolved palette identifies the current world.
/// A surface rendered outside an app theme has its own unthemed scope.
pub(crate) fn theme_id(cx: &App) -> &'static str {
    cx.try_global::<super::GlobalTheme>()
        .map_or("", |theme| theme.active.id)
}

/// Even white artwork beneath a muted task label must leave readable ink.
const TASK_SCRIM: f32 = 0.85;

type Rect = Bounds<Pixels>;
type Painter = fn(Rect, Frame, &mut Window, &mut App);
type Route = fn(Layout, Rect, f32) -> (gpui::Point<Pixels>, Glide);

/// A gait is sampled alongside its position. The actor can lean into a
/// turn or kick up powder without maintaining a separate animation timer.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct Glide {
    offset: f32,
    velocity: f32,
    phase: f32,
}

/// A theme can share, omit or replace any of these layer stacks. The compact
/// artwork doubles as the gallery preview, always at rest in the picker.
#[derive(Debug)]
pub(crate) struct Scene {
    welcome: &'static [Layer],
    conversation: &'static [Layer],
    panel: &'static [Layer],
    foyer: &'static [Layer],
    stage: &'static [Layer],
    compact: &'static [Layer],
    rail: &'static [Layer],
    trim: &'static [Layer],
    corner: &'static [Layer],
    controls: controls::Controls,
}

#[derive(Debug)]
struct Layer {
    region: Region,
    painter: Painter,
    route: Option<Route>,
    actor_limit: Option<Pixels>,
    minimum: gpui::Size<Pixels>,
}

impl Layer {
    const fn new(region: Region, painter: Painter) -> Self {
        Self {
            region,
            painter,
            route: None,
            actor_limit: None,
            minimum: size(px(1.), px(1.)),
        }
    }

    /// Declare the space a detail needs here, so a narrow sliver of sky
    /// cannot keep a clock awake when every painter would skip its work.
    const fn min_size(mut self, width: f32, height: f32) -> Self {
        self.minimum = size(px(width), px(height));
        self
    }

    const fn travel(mut self, route: Route) -> Self {
        self.route = Some(route);
        self
    }

    /// Keep the original silhouette in compact spaces, then stop growing
    /// at the size chosen for this particular character.
    const fn actor_limit(mut self, side: f32) -> Self {
        self.actor_limit = Some(px(side));
        self
    }

    fn place(&self, layout: Layout, mut bounds: Rect, seconds: f32) -> (Rect, Glide) {
        let Some(route) = self.route else {
            return (bounds, Glide::default());
        };
        let (delta, glide) = route(layout, bounds, seconds);
        // The route can roam within its own strip, even when the host
        // changes size halfway through a jump. It cannot enter the text.
        let stage = match self.region {
            Region::Companion { .. } => layout.area(Region::Landscape),
            Region::Stage | Region::Portrait => layout.bounds,
            _ => bounds,
        };
        bounds.origin.x += delta
            .x
            .max(stage.left() - bounds.left())
            .min(stage.right() - bounds.right());
        bounds.origin.y += delta
            .y
            .max(stage.top() - bounds.top())
            .min(stage.bottom() - bounds.bottom());
        (bounds, glide)
    }

    fn visible(&self, layout: Layout, clip: Rect) -> Option<Rect> {
        let b = layout.area_with_limit(self.region, self.actor_limit);
        (b.size.height >= self.minimum.height
            && b.size.width >= self.minimum.width
            && !b.intersect(&clip).is_empty())
        .then_some(b)
    }
}

/// Regions are resolved *after* layout, before any art is drawn. Even the
/// largest scene cannot move the composer or paint over the privacy note.
#[derive(Clone, Copy, Debug)]
enum Region {
    Above,
    Below,
    Left,
    Right,
    Landscape,
    Companion { x: f32, baseline: f32, scale: f32 },
    Portrait,
    Stage,
    Full,
}

impl Region {
    fn companion(self) -> bool {
        matches!(self, Self::Companion { .. } | Self::Portrait | Self::Stage)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Activity {
    #[default]
    Idle,
    Working,
    Waiting,
    Celebrate,
}

/// Only the visible task's coarse status crosses into the renderer.
#[derive(Clone, Copy, Default)]
pub(crate) enum Signal {
    #[default]
    Idle,
    /// Another surface owns interaction, for example a confirmation dialog.
    Covered,
    Working,
    Waiting,
    Completed(Instant),
}

#[derive(Clone, Copy, Default)]
struct Frame {
    seconds: f32,
    moving: bool,
    pointer: Option<gpui::Point<f32>>,
    activity: Activity,
    greeting: f32,
    celebration: f32,
    engagement: f32,
    travel: Glide,
}

#[derive(Clone, Copy)]
struct Layout {
    bounds: Rect,
    content: Option<Rect>,
}

impl Layout {
    fn welcome(bounds: Rect, content: Rect) -> Self {
        let quiet = if content.is_empty() {
            content
        } else {
            content.dilate(px(14.))
        };
        Self {
            bounds,
            content: Some(quiet),
        }
    }

    fn area(self, region: Region) -> Rect {
        self.area_with_limit(region, None)
    }

    fn area_with_limit(self, region: Region, limit: Option<Pixels>) -> Rect {
        let b = self.bounds;
        // A surface shared with content never grants the whole viewport.
        // If the host hasn't measured it yet, keep the entire view clear.
        if b.is_empty()
            || self.content.is_some_and(|content| {
                content.is_empty()
                    || matches!(region, Region::Full | Region::Portrait | Region::Stage)
            })
        {
            return Rect::default();
        }
        let above = self.content.map_or(b.size.height, |quiet| {
            (quiet.top() - b.top()).clamp(px(0.), b.size.height)
        });
        let below = self.content.map_or(b.size.height, |quiet| {
            (b.bottom() - quiet.bottom()).clamp(px(0.), b.size.height)
        });
        let bottom_band = |height| {
            Rect::new(
                point(b.left(), b.bottom() - height),
                size(b.size.width, height),
            )
        };
        match region {
            Region::Above => Rect::new(b.origin, size(b.size.width, above)),
            Region::Below => bottom_band(below),
            Region::Left | Region::Right => {
                let Some(protected) = self.content else {
                    return Rect::default();
                };
                let (x, width) = if matches!(region, Region::Left) {
                    (b.left(), protected.left() - b.left())
                } else {
                    (
                        protected.right().clamp(b.left(), b.right()),
                        b.right() - protected.right(),
                    )
                };
                Rect::new(
                    point(x, b.top()),
                    size(width.clamp(px(0.), b.size.width), b.size.height),
                )
            }
            Region::Stage => {
                let side = (b.size.height * 0.85)
                    .min(limit.unwrap_or(px(164.)))
                    .min(b.size.width);
                let x = (b.size.width * 0.62 - side * 0.5).clamp(px(0.), b.size.width - side);
                let y = b.size.height * 0.91 - side * 0.90;
                Rect::new(point(b.left() + x, b.top() + y), size(side, side))
            }
            Region::Landscape => {
                let height = below.min(b.size.width / 2.6).min(px(260.));
                bottom_band(if height >= px(28.) { height } else { px(0.) })
            }
            Region::Portrait => {
                let side = b.size.height.min(b.size.width);
                Rect::new(
                    point(b.center().x - side * 0.5, b.bottom() - side),
                    size(side, side),
                )
            }
            Region::Companion { x, baseline, scale } => {
                let band = self.area(Region::Landscape);
                let side = (band.size.height * scale.clamp(0., 1.)).min(limit.unwrap_or(px(156.)));
                Rect::new(
                    point(
                        band.left()
                            + (band.size.width * x - side * 0.5)
                                .clamp(px(0.), band.size.width - side),
                        band.top()
                            + (band.size.height * baseline - side * 0.9)
                                .clamp(px(0.), band.size.height - side),
                    ),
                    size(side, side),
                )
            }
            Region::Full => b,
        }
    }
}

impl Scene {
    /// The center column records its bounds at prepaint. Read them at paint
    /// so resizing, localized text, attachments and notices all take effect
    /// in the very same frame, without a second layout pass.
    pub(crate) fn welcome(
        &'static self,
        signal: Signal,
        content: impl FnOnce() -> Rect + 'static,
    ) -> impl IntoElement {
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let layout = Layout::welcome(bounds, content());
                paint(
                    self.welcome,
                    layout,
                    Playback::Ambient("theme-welcome", signal),
                    window,
                    cx,
                );
            },
        )
        .absolute()
        .inset_0()
    }

    /// Reserve a little of the available width on medium-sized panes.
    /// A compact editor gets all of its horizontal space back.
    pub(crate) fn conversation_inset(&self, pane: Pixels) -> Pixels {
        if self.conversation.is_empty() {
            return px(0.);
        }
        ((pane - px(565.)) * 0.205).clamp(px(0.), px(52.))
    }

    /// The transcript and editor share a reading column. A short transcript
    /// grants the empty space above the first painted row as well.
    pub(crate) fn conversation(
        &'static self,
        signal: Signal,
        occupied: impl FnOnce(Rect) -> Rect + 'static,
    ) -> impl IntoElement {
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let layout = Layout {
                    bounds,
                    content: Some(occupied(bounds)),
                };
                paint(
                    self.conversation,
                    layout,
                    Playback::Ambient("theme-conversation", signal),
                    window,
                    cx,
                );
            },
        )
        .absolute()
        .inset_0()
    }

    /// Paint behind the cached task list. Only the actual rows need a
    /// scrim. Read their bounds after prepaint so short lists still leave
    /// a bright open space, even when the user scrolls or applies a filter.
    pub(crate) fn panel(
        &'static self,
        signal: Signal,
        rows: impl FnOnce() -> Rect + 'static,
    ) -> impl IntoElement {
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let layout = Layout {
                    bounds,
                    content: None,
                };
                paint(
                    self.panel,
                    layout,
                    Playback::Ambient("theme-panel", signal),
                    window,
                    cx,
                );
                let occupied = rows().intersect(&bounds);
                if occupied.is_empty() {
                    return;
                }
                let bg = rgb(super::bg_sidebar());
                let tint = bg.opacity(TASK_SCRIM);
                let clear = bg.opacity(0.);
                let fade = |start, end| {
                    gpui::linear_gradient(
                        180.,
                        gpui::linear_color_stop(start, 0.),
                        gpui::linear_color_stop(end, 1.),
                    )
                };
                window.paint_quad(fill(occupied, tint));
                let band = |y, height| {
                    Rect::new(point(occupied.left(), y), size(occupied.size.width, height))
                };
                window.paint_quad(fill(
                    band(occupied.top() - px(12.), px(12.)),
                    fade(clear, tint),
                ));
                window.paint_quad(fill(band(occupied.bottom(), px(56.)), fade(tint, clear)));
            },
        )
        .absolute()
        .inset_0()
    }

    /// Keep the task list stable when opening a conversation. On very short
    /// windows give the space back to the task list.
    pub(crate) fn sidebar_height(&self, viewport: Pixels, reserved: Pixels, empty: bool) -> Pixels {
        let layers = if empty { self.foyer } else { self.stage };
        // Protect navigation and task rows after accounting for the actual
        // footer and any invitation. Below 54pt the art no longer fits.
        let available = viewport - reserved - px(364.);
        if layers.is_empty() || available < px(54.) {
            return px(0.);
        }
        (viewport * 0.215).min(px(208.)).min(available)
    }

    /// A single strip may cross from the sidebar into the unused margin
    /// beside an editor. The host locates its right edge after prepaint.
    pub(crate) fn sidebar(
        &'static self,
        empty: bool,
        signal: Signal,
        width: impl FnOnce(Rect) -> Pixels + 'static,
    ) -> impl IntoElement {
        canvas(
            |_, _, _| {},
            move |mut bounds, _, window, cx| {
                let span = bounds.size.width.min(bounds.size.height * 3.2);
                bounds.size.width = width(bounds).clamp(px(0.), span);
                let portrait = !empty && bounds.size.width < px(100.);
                let height = bounds.size.height.min(if portrait {
                    bounds.size.width
                } else {
                    bounds.size.width / 1.46
                });
                bounds.origin.y = bounds.bottom() - height;
                bounds.size.height = height;
                let (layers, mode) = if empty {
                    (self.foyer, Playback::Ambient("theme-foyer", signal))
                } else if portrait {
                    (self.rail, Playback::Reactive(signal))
                } else {
                    (self.stage, Playback::Ambient("theme-stage", signal))
                };
                paint(
                    layers,
                    Layout {
                        bounds,
                        content: None,
                    },
                    mode,
                    window,
                    cx,
                );
            },
        )
        .absolute()
        .inset_0()
    }

    pub(crate) fn trim(&'static self, signal: Signal) -> impl IntoElement {
        surface(self.trim, Playback::Ambient("theme-trim", signal))
    }

    pub(crate) fn portrait(&'static self) -> impl IntoElement {
        surface(self.rail, Playback::Still)
    }

    pub(crate) fn corner(&'static self) -> impl IntoElement {
        surface(self.corner, Playback::Still)
    }
}

/// A preview is the same scene at rest, independent of the active theme.
pub(crate) fn preview(scene: &'static Scene) -> impl IntoElement {
    surface(scene.compact, Playback::Still)
}

#[derive(Clone, Copy)]
enum Playback {
    Still,
    Ambient(&'static str, Signal),
    Reactive(Signal),
}

fn surface(layers: &'static [Layer], mode: Playback) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, _, window, cx| {
            paint(
                layers,
                Layout {
                    bounds,
                    content: None,
                },
                mode,
                window,
                cx,
            );
        },
    )
    .absolute()
    .inset_0()
}

fn paint(layers: &[Layer], layout: Layout, mode: Playback, window: &mut Window, cx: &mut App) {
    let clip = window.content_mask().bounds;
    let visible = || {
        layers
            .iter()
            .filter_map(|layer| layer.visible(layout, clip).map(|bounds| (layer, bounds)))
    };
    if visible().next().is_none() {
        return;
    }
    let frame = match mode {
        Playback::Still => Frame::default(),
        _ => {
            let actor = visible().find(|(layer, _)| layer.region.companion());
            frame(mode, actor, layout, window, cx)
        }
    };
    for (layer, bounds) in visible() {
        let (bounds, travel) = layer.place(layout, bounds, frame.seconds);
        let frame = Frame { travel, ..frame };
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            (layer.painter)(bounds, frame, window, cx);
        });
    }
}

struct SurfaceState {
    clock: motion::SceneClock,
    suspended: Rc<Cell<bool>>,
    _visibility: gpui::Subscription,
}

impl SurfaceState {
    fn new(window: &Window) -> Self {
        // GPUI reports occlusion separately from activation and doesn't
        // redraw just because a covered window becomes visible again.
        // This observer goes away with the painted surface and its clock.
        let view = window.current_view();
        let suspended = Rc::new(Cell::new(false));
        Self {
            clock: motion::SceneClock::new(),
            suspended: suspended.clone(),
            _visibility: window.observe_window_visibility(move |visibility, _, cx| {
                if !visibility.is_visible() {
                    suspended.set(true);
                }
                cx.notify(view);
            }),
        }
    }
}

fn frame(
    mode: Playback,
    actor: Option<(&Layer, Rect)>,
    stage: Layout,
    window: &mut Window,
    cx: &mut App,
) -> Frame {
    let (id, signal, ambient) = match mode {
        Playback::Ambient(id, signal) => (id, signal, true),
        Playback::Reactive(signal) if actor.is_some() => ("theme-companion", signal, false),
        Playback::Reactive(_) => return Frame::default(),
        Playback::Still => return Frame::default(),
    };
    let paused = motion::loops_paused(window, cx)
        || matches!(signal, Signal::Covered)
        || crate::ui::popup::has_focused_popup(window, cx);
    let mouse = window.mouse_position();
    let now = motion::now();
    // Scope a surface to the actual palette, including direct OS changes
    // and reduced-motion switches where there is no intermediate paint.
    let (time, hit_area, hovered, pointer) =
        window.with_global_id(theme_id(cx).into(), |_, window| {
            window.with_global_id(id.into(), |id, window| {
                window.with_element_state_mut(id, |state, window| {
                    let surface = state.get_or_insert_with(|| SurfaceState::new(window));
                    let clock = &mut surface.clock;
                    if surface.suspended.replace(false) {
                        clock.suspend();
                    }
                    // Hit-test the pose that's about to be drawn. A moving companion
                    // should greet the pointer at its glove, not at its old anchor.
                    let actor = actor
                        .map(|(layer, b)| layer.place(stage, b, clock.seconds_at(now, paused)).0);
                    let hit_area =
                        actor.map(|bounds| bounds.intersect(&window.content_mask().bounds));
                    let hovered = !paused
                        && window.is_window_hovered()
                        && hit_area.is_some_and(|b| b.contains(&mouse));
                    let pointer = actor.filter(|_| hovered).map(|b| {
                        gpui::point(
                            2. * (mouse.x - b.center().x) / b.size.width,
                            2. * (mouse.y - b.center().y) / b.size.height,
                        )
                    });
                    let input = motion::SceneInput {
                        ambient,
                        hovered,
                        working: matches!(signal, Signal::Working),
                        completed: match signal {
                            Signal::Completed(at) => Some(at),
                            _ => None,
                        },
                    };
                    (clock.sample(now, input, paused), hit_area, hovered, pointer)
                })
            })
        });
    if time.moving {
        motion::schedule_scene_frame(window, cx);
    } else if !paused && let Some(actor) = hit_area {
        // Observe boundary crossings without creating a hitbox or taking a
        // click, drag, scroll, or focus away from the host.
        let view = window.current_view();
        window.on_mouse_event(move |e: &gpui::MouseMoveEvent, phase, _, cx| {
            if phase.bubble() && actor.contains(&e.position) != hovered {
                cx.notify(view);
            }
        });
    }
    Frame {
        seconds: time.seconds,
        moving: time.moving,
        pointer,
        activity: match signal {
            Signal::Waiting => Activity::Waiting,
            Signal::Working => Activity::Working,
            Signal::Completed(_) if time.celebration > 0. => Activity::Celebrate,
            _ => Activity::Idle,
        },
        greeting: time.greeting,
        celebration: time.celebration,
        engagement: time.engagement,
        travel: Glide::default(),
    }
}

/// GPUI caches an asset by the hash of its source. Embedded slices have a
/// stable address and length, so even a large panorama costs two words to key.
#[derive(Clone, Copy)]
struct Embedded(&'static [u8]);

impl Hash for Embedded {
    fn hash<H: Hasher>(&self, state: &mut H) {
        std::ptr::hash(self.0, state);
    }
}

impl Asset for Embedded {
    type Source = Self;
    type Output = Option<Arc<RenderImage>>;

    fn load(source: Self, cx: &mut App) -> impl Future<Output = Self::Output> + Send + 'static {
        let renderer = cx.svg_renderer();
        async move {
            // Rasterize once at 2× on GPUI's background executor. A fixed
            // sprite can move or resize without changing the atlas key.
            let svg = renderer.parse_svg(source.0).ok()?;
            renderer.render_parsed(&svg, 1.).ok()
        }
    }
}

fn asset(bytes: &'static [u8], window: &mut Window, cx: &mut App) -> Option<Arc<RenderImage>> {
    window.use_asset::<Embedded>(&Embedded(bytes), cx).flatten()
}

#[cfg(test)]
fn assert_artwork(renderer: &gpui::SvgRenderer, bytes: &[u8], width: i32, height: i32) {
    let svg = renderer.parse_svg(bytes).expect("embedded SVG");
    let image = renderer
        .render_parsed(&svg, 1.)
        .expect("rasterized artwork");
    let size = image.size(0);
    assert_eq!((size.width.0, size.height.0), (width * 2, height * 2));
    let (pixels, _) = image.as_bytes(0).unwrap().as_chunks::<4>();
    assert!(
        pixels.iter().any(|pixel| pixel[3] > 0),
        "empty illustration"
    );
    assert!(
        pixels.iter().any(|pixel| pixel[3] == 0),
        "missing transparency"
    );
}

fn artwork(bytes: &'static [u8], bounds: Rect, window: &mut Window, cx: &mut App) -> bool {
    asset(bytes, window, cx).is_some_and(|sprite| {
        window
            .paint_image(bounds, bounds, Corners::default(), sprite, 0, false)
            .is_ok()
    })
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> Rect {
    Rect::new(point(px(x), px(y)), size(px(width), px(height)))
}

// A particle's identity depends only on its index. Adding more particles as a
// window grows preserves the existing field and never restarts a trajectory.
fn seed(i: usize, stream: u32) -> f32 {
    let mut bits = (i as u32).wrapping_mul(0x9e37_79b9).wrapping_add(stream);
    bits ^= bits >> 16;
    bits = bits.wrapping_mul(0x7feb_352d);
    bits ^= bits >> 15;
    bits = bits.wrapping_mul(0x846c_a68b);
    ((bits ^ (bits >> 16)) >> 8) as f32 / 16_777_216.
}

/// Reveal a clipped skyline behind the transcript without leaving a hard
/// horizontal edge above the first visible line of text.
fn fade_horizon(mut bounds: Rect, height: Pixels, window: &mut Window) {
    let paper = rgb(super::bg_app());
    let bottom = bounds.bottom();
    bounds.size.height = bounds.size.height.min(height);
    bounds.origin.y = bottom - bounds.size.height;
    window.paint_quad(fill(
        bounds,
        gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(paper.opacity(0.), 0.),
            gpui::linear_color_stop(paper, 1.),
        ),
    ));
}

fn dot(window: &mut Window, x: f32, y: f32, radius: f32, color: u32, opacity: f32) {
    let bounds = rect(x - radius, y - radius, 2. * radius, 2. * radius);
    window.paint_quad(fill(bounds, rgb(color).opacity(opacity)).corner_radii(px(radius)));
}

fn glow(window: &mut Window, x: f32, y: f32, radius: f32, color: u32, opacity: f32) {
    let core = radius * 0.4;
    window.paint_drop_shadows(
        rect(x - core, y - core, 2. * core, 2. * core),
        Corners::all(px(core)),
        &[BoxShadow {
            color: rgb(color).opacity(opacity).into(),
            offset: Default::default(),
            blur_radius: px(radius * 0.7),
            spread_radius: px(0.),
            inset: false,
        }],
    );
}

#[cfg(test)]
pub(crate) fn scene_preferences() -> impl Iterator<Item = super::Preference> {
    super::Preference::ALL.into_iter().filter(|preference| {
        preference
            .fixed_palette()
            .is_some_and(|id| id.theme().scene().is_some())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scenes() -> impl Iterator<Item = &'static Scene> {
        super::super::PaletteId::ALL
            .into_iter()
            .filter_map(|id| id.theme().scene())
    }

    #[gpui::test]
    fn switching_scenes_in_system_mode_starts_a_new_clock(cx: &mut gpui::TestAppContext) {
        use crate::ui::theme::{self, Mode, Preference, Selection};
        use gpui::{Context, Render};
        use std::time::Duration;

        // Sample the same surface without an intervening blank paint. A key
        // based on the surface or the saved mode alone would keep the old time.
        struct Meter(Rc<Cell<(f32, f32)>>);
        impl Render for Meter {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let value = self.0.clone();
                canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let sample = frame(
                            Playback::Ambient("theme-welcome", Signal::Idle),
                            None,
                            Layout {
                                bounds,
                                content: None,
                            },
                            window,
                            cx,
                        );
                        value.set((sample.seconds, sample.greeting));
                    },
                )
                .size_full()
            }
        }

        let _theme = theme::TestThemeGuard::acquire();
        let start = Instant::now();
        motion::set_test_now(Some(start));
        let select = |choice: Preference, app: &mut App| {
            let mut selection = Selection::from(choice);
            selection.mode = Mode::System;
            theme::apply_preference(selection, app);
            theme::resolve(
                choice
                    .fixed_palette()
                    .unwrap()
                    .theme()
                    .appearance
                    .window_appearance(),
            );
            theme::publish(app);
            assert_eq!(theme::preference(), Preference::System);
            assert_eq!(theme_id(app), choice.as_str());
        };
        cx.update(|app| {
            app.set_reduce_motion(false);
            select(Preference::WinterVillage, app);
        });
        let value = Rc::new(Cell::new((-1., -1.)));
        let (_host, cx) = cx.add_window_view(|_, _| Meter(value.clone()));
        cx.simulate_resize(size(px(880.), px(650.)));
        cx.update(|window, _| window.activate_window());
        let draw = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, app| window.simulate_next_frame(app));
            cx.run_until_parked();
        };
        draw(cx);
        for (i, next) in [
            Preference::MidnightTokyo,
            Preference::Sakura,
            Preference::WinterVillage,
        ]
        .into_iter()
        .enumerate()
        {
            let change = start + Duration::from_secs(4 * (i as u64 + 1));
            motion::set_test_now(Some(change));
            draw(cx);
            assert!(value.get().0 >= 3.9);
            cx.update(|_, app| select(next, app));
            draw(cx);
            assert_eq!(value.get().0, 0., "{next:?} inherited the previous clock");
            motion::set_test_now(Some(change + Duration::from_millis(160)));
            draw(cx);
            assert!(value.get().1 > 0., "{next:?} skipped its greeting");
        }
        motion::set_test_now(None);
    }

    #[test]
    fn decorations_never_enter_the_measured_column() {
        for (width, height) in [(286., 240.), (600., 444.), (1060., 840.), (3000., 1800.)] {
            let bounds = rect(47., 36., width, height);
            for occupied in [76., 252., height - 12., height, height + 180.] {
                let column = rect(66., 36. + (height - occupied) / 2., width - 38., occupied);
                let layout = Layout::welcome(bounds, column);
                let quiet = layout.content.unwrap();
                for layer in scenes().flat_map(|scene| scene.welcome) {
                    if let Some(band) = layer.visible(layout, bounds) {
                        assert!(band.intersect(&quiet).is_empty());
                        assert!(band.left() >= bounds.left() && band.right() <= bounds.right());
                    }
                }
                for region in [Region::Full, Region::Portrait] {
                    assert!(layout.area(region).is_empty());
                }
                // Even a different recipe's outlying anchor and scale
                // cannot move its companion out of the landscape.
                let band = layout.area(Region::Landscape);
                for (x, baseline) in [(-1., -2.), (2., 3.)] {
                    let actor = layout.area(Region::Companion {
                        x,
                        baseline,
                        scale: 2.,
                    });
                    assert!(actor.top() >= band.top() && actor.bottom() <= band.bottom());
                    assert!(actor.left() >= band.left() && actor.right() <= band.right());
                }
            }
        }
    }

    #[test]
    fn no_clock_for_missing_measurement_clipping_or_unusable_slivers() {
        let bounds = rect(0., 0., 800., 500.);
        for scene in scenes() {
            for content in [Rect::default(), bounds, rect(24., 24., 752., 450.)] {
                let layout = Layout::welcome(bounds, content);
                assert!(
                    scene
                        .welcome
                        .iter()
                        .all(|layer| layer.visible(layout, bounds).is_none())
                );
            }
            let layout = Layout::welcome(bounds, rect(80., 185., 640., 215.));
            assert!(
                scene
                    .welcome
                    .iter()
                    .all(|layer| layer.visible(layout, layout.content.unwrap()).is_none())
            );
            assert!(
                scene
                    .welcome
                    .iter()
                    .any(|layer| layer.visible(layout, bounds).is_some())
            );
        }
    }

    #[test]
    fn a_task_stays_legible_over_the_worst_case_artwork() {
        use super::super::{PaletteId, contrast};
        for theme in PaletteId::ALL.map(PaletteId::theme) {
            if theme.scene().is_none() {
                continue;
            }
            let colors = &theme.colors;
            let worst_case = rgb(if theme.is_light() { 0 } else { 0xffffff });
            let fill = u32::from(worst_case.blend(rgb(colors.bg_sidebar).opacity(TASK_SCRIM))) >> 8;
            for ink in [
                colors.text_muted,
                colors.text_secondary,
                colors.text_sidebar,
            ] {
                let ratio = contrast(ink, fill);
                assert!(
                    ratio >= 4.5,
                    "{} task label {ink:06x} is {ratio:.2}:1",
                    theme.id
                );
            }
        }
    }

    #[test]
    fn a_diagonal_route_cannot_jump_out_of_its_layer() {
        let layer = Layer::new(
            Region::Companion {
                x: 0.5,
                baseline: 0.88,
                scale: 0.95,
            },
            |_, _, _, _| {},
        )
        .actor_limit(180.)
        .travel(|_, _, direction| {
            (
                point(px(5000. * direction), px(-5000. * direction)),
                Glide::default(),
            )
        });
        for (width, height) in [(360.5, 460.5), (1100., 950.)] {
            let bounds = rect(13.75, 42.25, width, height);
            let layout = Layout::welcome(bounds, rect(24., 60., width - 48., 208.));
            let band = layout.area(Region::Landscape);
            let initial = layer.visible(layout, bounds).unwrap();
            assert_eq!(initial.size.width, (band.size.height * 0.95).min(px(180.)));
            for direction in [-1., 1.] {
                let (actor, _) = layer.place(layout, initial, direction);
                assert!(actor.intersect(&layout.content.unwrap()).is_empty());
                assert!(actor.left() >= band.left() && actor.right() <= band.right());
                assert!(actor.top() >= band.top() && actor.bottom() <= band.bottom());
                assert_ne!(actor.center().y, initial.center().y);
            }
        }
    }

    #[test]
    fn the_skater_reaches_both_shores_without_leaving_the_available_ice() {
        for (layers, width, height) in [
            (WINTER_VILLAGE.stage, 164., 112.),
            (WINTER_VILLAGE.stage, 392., 189.),
            (WINTER_VILLAGE.stage, 480., 208.),
            (WINTER_VILLAGE.welcome, 490., 133.),
            (WINTER_VILLAGE.welcome, 1060., 260.),
            (WINTER_VILLAGE.welcome, 2200., 335.),
        ] {
            let stage = rect(35., 82., width, height);
            let layout = Layout {
                bounds: stage,
                content: None,
            };
            let layer = layers.iter().find(|layer| layer.route.is_some()).unwrap();
            let ice = if matches!(layer.region, Region::Stage) {
                stage
            } else {
                layout.area(Region::Landscape)
            };
            let slot = layout.area(layer.region);
            let mut min = stage.right();
            let mut max = stage.left();
            for step in 0..=360 {
                let t = motion::SCENE_DRIFT.as_secs_f32() * step as f32 / 360.;
                let (actor, glide) = layer.place(layout, slot, t);
                assert!(ice.contains(&actor.center()));
                assert!(actor.left() >= ice.left() && actor.right() <= ice.right());
                assert!(actor.top() >= ice.top() && actor.bottom() <= ice.bottom());
                assert!(glide.velocity.abs() <= 1.);
                min = min.min(actor.center().x);
                max = max.max(actor.center().x);
            }
            assert!(
                max - min >= px(8.),
                "no usable travel at {width} by {height}"
            );
            if width == 392. {
                assert!(
                    max > stage.left() + px(300.),
                    "actual crossing into the conversation"
                );
            }
        }
    }

    #[test]
    fn a_transcript_keeps_its_width_on_small_screens_and_its_text_clear_at_every_size() {
        for scene in scenes() {
            for width in [455., 565., 600., 785., 900., 1350., 1900.] {
                let bounds = rect(300., 36., width, 764.);
                let inset = scene.conversation_inset(px(width));
                if width <= 565. {
                    assert_eq!(inset, px(0.));
                }
                assert!(inset <= px(52.));
                let margin = inset.as_f32() + 12.;
                for y in [0., 2., 72., 118., 502.] {
                    let column = rect(300. + margin, 36. + y, width - 2. * margin, 764. - y);
                    let layout = Layout {
                        bounds,
                        content: Some(column),
                    };
                    for layer in scene.conversation {
                        if let Some(area) = layer.visible(layout, bounds) {
                            assert!(area.intersect(&column).is_empty());
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sidebar_art_keeps_a_stable_footer_and_gives_short_lists_room() {
        for scene in scenes() {
            for h in [340., 480., 780., 1200.] {
                let footer = scene.sidebar_height(px(h), px(54.), false);
                assert_eq!(footer, scene.sidebar_height(px(h), px(54.), true));
                assert!(footer <= px(208.) && footer <= px(h * 0.215));
            }
            assert_eq!(scene.sidebar_height(px(340.), px(54.), false), px(0.));
            assert_eq!(scene.sidebar_height(px(480.), px(54.), false), px(62.));
            assert_eq!(scene.sidebar_height(px(480.), px(94.), false), px(0.));
            assert_eq!(scene.sidebar_height(px(540.), px(134.), true), px(0.));
            assert_eq!(scene.sidebar_height(px(1200.), px(54.), false), px(208.));
        }
    }
}
